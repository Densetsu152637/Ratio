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
    beam_search, best_of, check, debate, mcts, refine, self_consistency, tree_search, uncertainty,
    until, vote,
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
/// The host's response carries no tool calls, so `tool_calls` is empty, and `finish` is `stop`,
/// or `length` at `max_tokens`.
///
/// # Errors
///
/// A value over the heap's limits, or a prelude type this program lacks.
pub(crate) fn chat_reply_value(
    p: &Prepared,
    r: &crate::host::ModelResponse,
    model: &str,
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
            ("tool_calls", Value::list(Vec::new())?),
            ("usage", usage),
            (
                "finish",
                util::unit(p, "Finish", crate::host::bridge::finish_name(r.finish))?,
            ),
        ],
    )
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
/// plain host call (`model.chat`, `model.embed`, the engine reads). `sampling` is the frame's
/// `Sampling` setting, which `think.needs_lookup` reads to tell whether its samples can differ.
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
    node: NodeId,
    site: u32,
    secrets: bool,
    sampling: Option<&Value>,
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
    if &**builtin == "model.stream" {
        return stream::start(c, heap).map(Some);
    }
    if &**builtin == "model.cascade" {
        return cascade::start(c, heap).map(Some);
    }
    if &**builtin == "model.example_pool" {
        return examples::start_pool(c, heap).map(Some);
    }
    if &**builtin == "model.examples" || &**builtin == "model.examples_framed" {
        return examples::start_select(c, heap, &**builtin == "model.examples_framed").map(Some);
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
