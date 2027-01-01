//! The `model` and `think` built-ins (chapter 06; stage 12): the machine's side.
//!
//! A built-in that asks a model something is a task ([`crate::builtins::Task`]) the machine
//! drives ([`ask::ModelTask`]): it renders its request (chapter 05), makes each model call as an
//! effect of its own (so every call is admitted, charged and taped like any other, with its own
//! key), decodes and validates a structured reply, repairs it within the bounds, and shapes the
//! result. The labels of every input and every reply are on the result (and on its errors), so
//! a model output derived from a secret is secret; a request holding a secret is refused in a
//! frame whose `sees` lacks `secrets` (`Denied { by: sees }`) before any call, and the guard
//! refuses it to a hosted model (`Denied { by: secrecy }`).
//!
//! Built-ins that call back into the program (`think.refine`, `think.debate`, …) are tasks
//! too ([`think`]), and those that fan out start the scheduler's constructs (`par`, `par_fold`)
//! with function values the interpreter makes itself ([`native`]).

mod agent;
pub(crate) mod agent_reports;
mod answer;
mod ask;
mod cascade;
mod examples;
mod fit;
mod jobs;
mod native;
mod quote;
mod spec;
mod stream;
mod think;
mod util;

use std::sync::Arc;

use ratio_ir::Loc;

pub(crate) use ask::{Ctx, MAX_TOKENS};
pub(crate) use cascade::CapNode;
pub(crate) use examples::verify_example;
pub(crate) use native::{NativeKind, native_task};
pub(crate) use quote::MAX_HAYSTACK_BYTES as QUOTE_MAX_HAYSTACK_BYTES;
pub(crate) use quote::{
    Found as QuoteFound, Miss as QuoteMiss, Opts as QuoteOpts, Source as QuoteSource,
    locate as quote_locate, quote_value, resolve as resolve_quotes, scratch as quote_scratch,
    slice_chars as quote_slice,
};
pub use spec::{CallKind, ModelSpec};
pub(crate) use think::{
    beam_search, best_of, check, debate, loop_guard, mcts, refine, self_consistency, tree_search,
    uncertainty, until, vote,
};
pub(crate) use util::{
    main_system, rec as util_rec, unit as util_unit, with_payload as util_payload,
};

use crate::builtins::Task;
use crate::error::RtError;
use crate::fork::ForkKind;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::prepare::{NodeId, Prepared};
use crate::value::Value;

/// The most repairs a structured call may make (`opts.repairs`; chapter 05's default is 2).
pub const MAX_REPAIRS: i64 = 8;

/// A model call a task makes.
#[derive(Debug)]
pub(crate) struct Effect {
    pub builtin: Arc<str>,
    pub args: Vec<Option<Value>>,
    pub site: u32,
    pub spec: Arc<ModelSpec>,
}

/// The `ModelReply` an unconstrained `model.chat` returns: `{ text, tool_calls, usage, finish }`,
/// built from the host's reply facts (live, or read back from the tape: both build it here).
/// `tool_calls` are the host's, in its order (`HOST_API_VERSION` 5), each `{ id, name,
/// arguments }` labelled with the reply's labels and its arguments' own; `finish` is `stop`,
/// `length` at `max_tokens`, `tool_calls` or `cancelled`.
///
/// # Errors
///
/// `ModelFailed` for tool calls a reply cannot carry (more than
/// [`MAX_TOOL_CALLS`](crate::host::MAX_TOOL_CALLS), an empty or repeated id, arguments that
/// are not JSON); `Invalid` for a value over the heap's limits, or a prelude type this program
/// lacks.
pub(crate) fn chat_reply_value(
    p: &Prepared,
    r: &crate::host::ModelResponse,
    model: &str,
) -> Result<Value, crate::host::HostError> {
    let invalid = |fault: crate::value::Fault| crate::host::HostError::Invalid {
        message: format!("`model.chat`'s reply could not be built: {fault:?}"),
    };
    let calls = tool_calls_value(r)?;
    chat_reply_record(p, r, model, calls).map_err(invalid)
}

/// A reply's tool calls as the program's `[ToolCall]`, checked.
fn tool_calls_value(r: &crate::host::ModelResponse) -> Result<Value, crate::host::HostError> {
    let failed = |why: String| crate::host::HostError::ModelFailed {
        message: crate::host::Labelled::plain(why),
    };
    if r.tool_calls.len() > crate::host::MAX_TOOL_CALLS {
        return Err(failed(format!(
            "a reply carries {} tool calls, over the limit of {}",
            r.tool_calls.len(),
            crate::host::MAX_TOOL_CALLS
        )));
    }
    let heap = Heap::unmetered();
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::with_capacity(r.tool_calls.len());
    for c in &r.tool_calls {
        if c.id.is_empty() {
            return Err(failed("a tool call has an empty id".to_owned()));
        }
        if !seen.insert(Arc::clone(&c.id)) {
            return Err(failed(format!("two tool calls have the id `{}`", c.id)));
        }
        let labels = r.text.labels | c.arguments.labels;
        let arguments = crate::json::parse(&heap, &c.arguments.value, labels).map_err(|_| {
            failed(format!(
                "the arguments of the tool call `{}` are not JSON",
                c.id
            ))
        })?;
        let call = util::rec(
            &heap,
            vec![
                ("arguments", arguments),
                ("id", Value::text(&c.id).with_labels(labels)),
                ("name", Value::text(&c.name).with_labels(labels)),
            ],
        )
        .map_err(|f| failed(format!("a tool call could not be built: {f:?}")))?;
        items.push(call);
    }
    Value::list(items).map_err(|f| failed(format!("the tool calls could not be built: {f:?}")))
}

fn chat_reply_record(
    p: &Prepared,
    r: &crate::host::ModelResponse,
    model: &str,
    calls: Value,
) -> Result<Value, crate::value::Fault> {
    let heap = Heap::unmetered();
    let int = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    let usage = util::rec(
        &heap,
        vec![
            ("prompt_tokens", int(r.usage.input_tokens)),
            ("completion_tokens", int(r.usage.output_tokens)),
            // Placeholder until the host reports cached tokens.
            ("cached_tokens", Value::int(0)),
            ("reasoning_tokens", Value::none()),
            (
                "cost",
                Value::money(i64::try_from(r.usage.cost).unwrap_or(i64::MAX)),
            ),
            ("model", Value::text(model)),
            // Placeholder until the host reports the call's duration.
            ("duration", Value::duration(0)),
        ],
    )?;
    util::rec(
        &heap,
        vec![
            (
                "text",
                Value::text(&r.text.value).with_labels(r.text.labels),
            ),
            ("tool_calls", calls),
            ("usage", usage),
            (
                "finish",
                util::unit(p, "Finish", crate::host::bridge::finish_name(r.finish))?,
            ),
        ],
    )
}

/// The program's `ToolResult` records for a typed tool answer (`HOST_API_VERSION` 5): each
/// result paired with the call it answers by id, in the calls' order. A call's `id` and `name`
/// are the program's own values (their labels kept); the outcome and text are the host's.
///
/// # Errors
///
/// `Invalid` for a result whose id no call has, two results for one call, or a call left
/// without one; or a value that cannot be built.
pub(crate) fn tool_results_value(
    p: &Prepared,
    calls: &[Value],
    results: Vec<crate::host::ToolResult>,
) -> Result<Vec<Value>, String> {
    use crate::host::CallOutcome;
    let id_of = |c: &Value| {
        c.field("id")
            .and_then(|i| i.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    let ids: Vec<String> = calls.iter().map(id_of).collect();
    let mut paired: Vec<Option<crate::host::ToolResult>> = vec![None; calls.len()];
    for r in results {
        let Some(i) = ids.iter().position(|id| **id == *r.call_id) else {
            return Err(format!(
                "a tool result answers the call id `{}`, which no call it was given has",
                r.call_id
            ));
        };
        if paired[i].is_some() {
            return Err(format!(
                "two tool results answer the call id `{}`",
                r.call_id
            ));
        }
        paired[i] = Some(r);
    }
    let heap = Heap::unmetered();
    let bad = |f: crate::value::Fault| format!("a tool result could not be built: {f:?}");
    let mut out = Vec::with_capacity(calls.len());
    for ((call, id), r) in calls.iter().zip(&ids).zip(paired) {
        let Some(r) = r else {
            return Err(format!("no tool result answers the call id `{id}`"));
        };
        let outcome = match &r.outcome {
            CallOutcome::Ok => util::unit(p, "Outcome", "ok"),
            CallOutcome::Failed => util::unit(p, "Outcome", "failed"),
            CallOutcome::Denied { by } => util::unit(p, "DeniedBy", by.name())
                .and_then(|b| util::with_payload(p, &heap, "Outcome", "Denied", vec![b])),
            CallOutcome::Blocked { hook } => {
                util::with_payload(p, &heap, "Outcome", "Blocked", vec![Value::text(hook)])
            }
            CallOutcome::Refused { reason } => {
                util::with_payload(p, &heap, "Outcome", "Refused", vec![Value::text(reason)])
            }
        }
        .map_err(bad)?;
        let rec = util::rec(
            &heap,
            vec![
                ("call_id", call.field("id").unwrap_or_default()),
                ("name", call.field("name").unwrap_or_default()),
                ("outcome", outcome),
                (
                    "text",
                    Value::text(&r.text.value).with_labels(r.text.labels),
                ),
            ],
        )
        .map_err(bad)?;
        out.push(rec);
    }
    Ok(out)
}

/// A construct a task starts: `thunks` called without arguments, as `kind` says.
#[derive(Debug)]
pub(crate) struct Fork {
    pub node: NodeId,
    pub kind: ForkKind,
    pub thunks: Vec<Value>,
    pub limit: Option<u32>,
    pub own: Labels,
    /// A `par_fold`'s step and initial accumulator.
    pub fold: Option<(Value, Value)>,
}

/// The task an effectful `model` or `think` built-in runs as, or `None` for one that is a
/// plain host call (`model.chat`, `model.embed`, the engine reads). Frame settings let
/// `think.needs_lookup` inspect sampling and portable delegation identify its extraction model;
/// its budget says whether something but a guard ends a `model.loop` with no step cap.
///
/// # Errors
///
/// A malformed call (`Invalid`), raised before any model call.
#[allow(clippy::too_many_arguments, reason = "a call's parts")]
pub(crate) fn effect_task(
    p: &Arc<Prepared>,
    heap: &Heap,
    builtin: &Arc<str>,
    args: &[Option<Value>],
    type_args: &[u32],
    trusted_prompt_result: bool,
    node: NodeId,
    site: u32,
    secrets: bool,
    settings: Option<&crate::frame::Settings>,
    budget: Option<&crate::frame::Caps>,
    loc: Loc,
) -> Result<Option<Box<dyn Task>>, RtError> {
    let c = Ctx {
        p: Arc::clone(p),
        builtin: Arc::clone(builtin),
        args: args.to_vec(),
        type_args: type_args.to_vec(),
        site,
        node,
        loc,
        secrets,
    };
    if agent_reports::uses_reports(builtin) || &**builtin == "agents.delegate_report" {
        let model = settings.and_then(|settings| settings.model.as_ref());
        return agent_reports::start(c, heap, model).map(Some);
    }
    if &**builtin == "model.stream" {
        return stream::start(c, heap).map(Some);
    }
    if &**builtin == "model.loop" {
        return agent::start(c, budget).map(Some);
    }
    if &**builtin == "model.cascade" {
        return cascade::start(c, heap).map(Some);
    }
    if &**builtin == "model.example_pool" {
        return examples::start_pool(c, heap).map(Some);
    }
    if &**builtin == "model.examples" || &**builtin == "model.examples_framed" {
        return examples::start_select(
            c,
            heap,
            &**builtin == "model.examples_framed",
            trusted_prompt_result,
        )
        .map(Some);
    }
    if &**builtin == "model.fit" {
        return fit::start(c, heap).map(Some);
    }
    if &**builtin == "think.formalise" {
        return Err(crate::error::raise(
            &c.p,
            crate::error::Kind::Unsupported,
            "`think.formalise` has no evaluator yet",
            Labels::NONE,
            c.loc,
        ));
    }
    if &**builtin == "think.answer_from" {
        return answer::start(c, heap).map(Some);
    }
    if &**builtin == "think.needs_lookup" {
        let sampling = settings.and_then(|settings| settings.sampling.as_ref());
        let job = think::NeedsLookup::new(&c, heap.clone(), sampling)?;
        return Ok(Some(Box::new(ask::ModelTask::new(c, Box::new(job)))));
    }
    // A prompt argument of a call that is not a model call is rendered here (slice D).
    if let Some(t) = ask::PromptedCall::of(&c)? {
        return Ok(Some(Box::new(t)));
    }
    match jobs::job_for(&c, heap)? {
        Some(job) => Ok(Some(Box::new(ask::ModelTask::new(c, job)))),
        None => Ok(None),
    }
}
