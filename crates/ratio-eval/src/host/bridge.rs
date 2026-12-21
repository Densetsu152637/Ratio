//! From the machine's effects to host calls, driven by the checker's table of built-ins: which
//! method a built-in reaches (every `@effect(model)` built-in is a model call, admitted by
//! reservation; every `tools.*` built-in a tool call, admitted one `tool_calls` per call it
//! makes), its arguments by name, its tool name and cancellation class, its sink rule, and
//! whether it is input-bearing (chapter 01: output-only effects get no tape entry and are
//! suppressed in replay). A built-in the table does not know reaches no host at all.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use super::{
    ApprovalKind, ApprovalRequest, Countable, Labelled, ModelRef, ModelRequest, OpFamily,
    Operation, RatioEvent, ToolClass, ToolInvocation,
};
use crate::frame::FrameCtx;
use crate::machine::EffectRequest;
use crate::value::Value;

/// What the checker's table says about a built-in.
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools, reason = "independent attributes")]
pub(crate) struct Traits {
    pub params: Vec<Arc<str>>,
    pub effects: Vec<String>,
    pub pure: bool,
    pub local: bool,
    pub secrecy_sink: bool,
    /// `@user`: its answer is the person's (trusted `UserText`, a decision), so it is never
    /// answered from a tape.
    pub user: bool,
}

/// The checker's table, by built-in name.
fn table() -> &'static HashMap<String, Traits> {
    static TABLE: OnceLock<HashMap<String, Traits>> = OnceLock::new();
    TABLE.get_or_init(|| {
        ratio_check::builtin_rules()
            .into_iter()
            .map(|r| {
                let t = Traits {
                    params: r.params.iter().map(|p| Arc::from(p.as_str())).collect(),
                    effects: r.effects,
                    pure: r.pure,
                    local: r.local,
                    secrecy_sink: r.secrecy_sink,
                    user: r.user,
                };
                (r.name, t)
            })
            .collect()
    })
}

/// The table's traits of `builtin`, if it has an entry.
pub(crate) fn traits(builtin: &str) -> Option<&'static Traits> {
    table().get(builtin)
}

/// Whether the table marks `builtin` `@user`: the person answers it.
pub(crate) fn from_user(builtin: &str) -> bool {
    traits(builtin).is_some_and(|t| t.user)
}

/// The name of an argument the engine adds to a request after the program's own: `meta.setting`
/// carries the call site's package as `package` (chapter 06; the host reads
/// `[harness.settings."<package>"]`).
fn injected(builtin: &str, index: usize) -> Option<Arc<str>> {
    if crate::ratio_tools::answered_index(builtin) == Some(index) {
        // A dispatch's routed calls' results (R-HL/S1, `HOST_API_VERSION` 7).
        return Some(Arc::from("answered"));
    }
    if let Some(name) = crate::commitments::injected(builtin, index) {
        // The keys, writable keys, taint and enum names the interpreter adds (R-HL/S8).
        return Some(Arc::from(name));
    }
    (builtin == "meta.setting" && index == 1).then(|| Arc::from("package"))
}

/// The arguments given (defaults left out), by parameter name.
pub(crate) fn named_args(req: &EffectRequest) -> Vec<(Arc<str>, Value)> {
    let names = traits(&req.builtin).map(|t| &t.params);
    req.args
        .iter()
        .enumerate()
        .filter_map(|(i, a)| {
            let v = a.clone()?;
            let name = names
                .and_then(|n| n.get(i).cloned())
                .or_else(|| injected(&req.builtin, i))
                .unwrap_or_else(|| Arc::from(format!("arg{i}")));
            Some((name, v))
        })
        .collect()
}

fn arg<'a>(args: &'a [(Arc<str>, Value)], name: &str) -> Option<&'a Value> {
    args.iter().find(|(n, _)| &**n == name).map(|(_, v)| v)
}

fn text_of(args: &[(Arc<str>, Value)], name: &str) -> String {
    arg(args, name)
        .and_then(Value::as_text)
        .unwrap_or_default()
        .to_owned()
}

/// The host call an effect makes.
#[derive(Debug)]
pub(crate) enum Call {
    /// A tool call, admitted as this many tool calls.
    Tool(ToolInvocation, u64),
    Model(ModelRequest),
    /// A streamed model call (`model.stream`).
    Stream(ModelRequest),
    /// The next item, or the cancellation, of the stream the branch has open.
    StreamNext,
    StreamCancel,
    /// `model.embed`.
    Embed(Vec<Labelled<String>>, Option<ModelRef>),
    /// `model.count_tokens`: a program's count, an effect of its own (slice D).
    Count(ModelRef, Countable),
    /// `model.chat` on a conversation.
    Chat(super::ConvId, super::ChatRequest),
    Approve(ApprovalRequest),
    /// Output-only: no result, no tape entry, suppressed in replay.
    Event(RatioEvent),
    Op(Operation),
    /// A built-in the table does not know: it reaches no host.
    Unknown(Arc<str>),
}

impl Call {
    /// Whether the program reads the effect's response (it gets a tape entry).
    pub(crate) fn input_bearing(&self) -> bool {
        !matches!(self, Call::Event(_) | Call::StreamNext | Call::StreamCancel)
    }
}

/// The argument of a built-in that is a prompt the interpreter renders before the host is asked
/// (`HOST_API_VERSION` 4: no host renders a `Prompt` value): sent as a
/// [`Rendered`](crate::prompt::Rendered), never as a value.
pub(crate) fn prompt_param(builtin: &str) -> Option<&'static str> {
    Some(match builtin {
        "context.new" => "system",
        "context.append_user" => "content",
        "context.fits" => "extra",
        "model.chat_as" => "instructions",
        "model.count_tokens" => "x",
        _ => return None,
    })
}

/// A rendered prompt as the text a request digest covers: its canonical text, with its labels
/// (so a secret prompt's digest is keyed).
fn rendered_text(r: &crate::prompt::Rendered) -> Value {
    Value::text(&r.canonical()).with_labels(r.labels())
}

/// The arguments an operation's tape digest covers: its arguments, and each rendered prompt
/// argument's canonical text under its name.
pub(crate) fn op_digest_args(o: &Operation) -> Vec<(Arc<str>, Value)> {
    let mut a = o.args.clone();
    if o.rendered.is_empty() {
        return a;
    }
    for (n, r) in &o.rendered {
        a.push((Arc::clone(n), rendered_text(r)));
    }
    a.sort_by(|x, y| x.0.cmp(&y.0));
    a
}

/// The arguments a program's count's tape digest covers: the model, and the text counted (`x`)
/// or the rendered prompt's canonical text (`p`).
pub(crate) fn count_digest_args(model: &ModelRef, what: &Countable) -> Vec<(Arc<str>, Value)> {
    let counted = match what {
        Countable::Text(t) => (Arc::from("x"), Value::text(&t.value).with_labels(t.labels)),
        Countable::Rendered(r) => (Arc::from("p"), rendered_text(r)),
    };
    vec![(Arc::from("model"), Value::text(&model.0)), counted]
}

/// The value a program's count is answered with (and taped as): `{ method, tokens }`, the
/// method by name.
pub(crate) fn count_value(c: super::TokenCount) -> Value {
    Value::record(vec![
        ("method", Value::text(c.method.name())),
        (
            "tokens",
            Value::int(i64::try_from(c.tokens).unwrap_or(i64::MAX)),
        ),
    ])
    .unwrap_or_default()
}

/// A taped count read back: `None` unless it is `{ method, tokens }` with a known method and
/// a non-negative count.
pub(crate) fn value_count(v: &Value) -> Option<super::TokenCount> {
    let method = super::CountMethod::named(v.field("method")?.as_text()?)?;
    let tokens = u64::try_from(v.field("tokens")?.as_int()?).ok()?;
    Some(super::TokenCount { tokens, method })
}

/// The record `v` without field `name` (`v` itself when it has none).
fn without_field(v: &Value, name: &str) -> Value {
    let crate::value::Repr::Record(r) = &v.repr else {
        return v.clone();
    };
    if r.layout.index(name).is_none() {
        return v.clone();
    }
    let (names, items): (Vec<Arc<str>>, Vec<Value>) = r
        .layout
        .names
        .iter()
        .zip(r.items.iter())
        .filter(|(n, _)| &***n != name)
        .map(|(n, x)| (Arc::clone(n), x.clone()))
        .unzip();
    let layout = Arc::new(crate::value::Layout {
        names: names.into(),
    });
    crate::value::Value::new_record(&crate::heap::Heap::unmetered(), layout, items)
        .map_or_else(|_| v.clone(), |r| r.with_labels(v.labels()))
}

/// The arguments a model request's tape digest covers: the program's options, the rendered
/// request's canonical text as `p` (with the request's labels, so a secret prompt's digest is
/// keyed), and the schema, attempt and switches (`require_schema` only when set, so a request
/// without `decoding` keeps its digest).
pub(crate) fn model_digest_args(m: &ModelRequest) -> Vec<(Arc<str>, Value)> {
    let mut a = m.options.clone();
    // `opts.quote` is the interpreter's own (it is never sent to a host), so it is not part of
    // the request: a call's digest is what it was before the option existed.
    for (name, v) in &mut a {
        if &**name == "opts" {
            *v = without_field(v, "quote");
        }
    }
    a.push((
        Arc::from("p"),
        Value::text(&m.rendered.canonical()).with_labels(m.rendered.labels()),
    ));
    if let Some(s) = &m.schema {
        a.push((Arc::from("~schema"), Value::text(s)));
    }
    let mut flags = format!("a{}", m.attempt);
    if let Some(t) = m.temperature {
        let _ = write!(flags, " t{t}");
    }
    if m.logprobs {
        flags.push_str(" logprobs");
    }
    if m.raw {
        flags.push_str(" raw");
    }
    if m.require_schema {
        flags.push_str(" require_schema");
    }
    // `thinking_cap` is deliberately not digested (R-TC): a cap on `opts` is digested with them
    // already, and a frame's `thinking` never was, so a tape recorded before keeps its digests.
    a.push((Arc::from("~call"), Value::text(&flags)));
    a.sort_by(|x, y| x.0.cmp(&y.0));
    a
}

/// Whether `server` may stand in an MCP tool name: non-empty, without `__` or `*`, and neither
/// starting nor ending with `_`. These keep `mcp__<server>__<tool>` unambiguous: the server is
/// everything up to the first `__` after the prefix, so no two (server, tool) pairs share a name.
fn mcp_server_ok(server: &str) -> bool {
    !server.is_empty()
        && !server.contains("__")
        && !server.contains('*')
        && !server.starts_with('_')
        && !server.ends_with('_')
}

/// The engine's name of `server`'s tool `tool` (`mcp__<server>__<tool>`), or `None` when the
/// pair has no unambiguous name ([`mcp_server_ok`]; an empty tool, or one with `*`).
pub(crate) fn mcp_name(server: &str, tool: &str) -> Option<String> {
    (mcp_server_ok(server) && !tool.is_empty() && !tool.contains('*'))
        .then(|| format!("mcp__{server}__{tool}"))
}

/// The (server, tool) an MCP tool name names, when it is one written by [`mcp_name`]: `None`
/// for a name without the prefix or one no pair encodes.
pub(crate) fn mcp_parts(name: &str) -> Option<(&str, &str)> {
    let rest = name.strip_prefix("mcp__")?;
    let at = rest.find("__")?;
    let (server, tool) = (&rest[..at], &rest[at + 2..]);
    (mcp_name(server, tool).as_deref() == Some(name)).then_some((server, tool))
}

/// The tool a `tools.*` built-in calls, or `None` for an engine read that calls none.
fn tool_name(builtin: &str, args: &[(Arc<str>, Value)]) -> Option<String> {
    let name = builtin.strip_prefix("tools.")?;
    let mcp = |what: &str| format!("mcp__{}__{what}", text_of(args, "server"));
    Some(match name {
        "call_tool" => text_of(args, "name"),
        "mcp_call" => format!(
            "mcp__{}__{}",
            text_of(args, "server"),
            text_of(args, "tool")
        ),
        "mcp_resources" => mcp("resources_list"),
        "mcp_read_resource" => mcp("resources_read"),
        "mcp_prompts" => mcp("prompts_list"),
        "mcp_get_prompt" => mcp("prompts_get"),
        "run_background" => "run_command".to_owned(),
        // A model's calls dispatched on a conversation: tool calls, of whatever they name.
        "dispatch" | "dispatch_all" => "dispatch".to_owned(),
        // Engine reads: operations, not tool calls.
        "mcp_servers" | "offered" | "spec" | "has" | "skills" | "plugins" | "refuse" => {
            return None;
        }
        other => other.to_owned(),
    })
}

/// A model's name: text, or a `ModelRef.Named { id }`.
pub(crate) fn model_name(v: &Value) -> Option<String> {
    if let Some(t) = v.as_text() {
        return Some(t.to_owned());
    }
    match &v.repr {
        crate::value::Repr::VariantP(vd) => vd
            .payload
            .field("id")
            .and_then(|id| id.as_text().map(str::to_owned)),
        _ => None,
    }
}

/// The model a request names: `opts.model`, else the frame's setting, else `default`.
fn model_of(frame: &FrameCtx, args: &[(Arc<str>, Value)]) -> ModelRef {
    let from_opts = arg(args, "opts")
        .and_then(|o| o.field("model"))
        .and_then(|m| model_name(&m));
    let from_frame = frame.settings.model.as_ref().and_then(model_name);
    ModelRef(Arc::from(
        from_opts
            .or(from_frame)
            .unwrap_or_else(|| "default".to_owned()),
    ))
}

/// The hard cap on a call's reasoning tokens (`thinking.budget_tokens`, R-TC): the call's
/// `opts.thinking` field, else the frame's `thinking` setting, else none. A negative or
/// absent value is no cap; `0` is a cap of zero.
pub(crate) fn thinking_cap_of(frame: &FrameCtx, args: &[(Arc<str>, Value)]) -> Option<u64> {
    arg(args, "opts")
        .and_then(opts_thinking_cap)
        .or_else(|| frame.settings.thinking.as_ref().and_then(budget_of))
}

/// The cap a `thinking` value sets: its `budget_tokens`, when not negative.
fn budget_of(t: &Value) -> Option<u64> {
    t.field("budget_tokens")
        .and_then(|b| b.as_int())
        .and_then(|b| u64::try_from(b).ok())
}

/// The cap a call's `opts` value sets (`opts.thinking.budget_tokens`).
fn opts_thinking_cap(opts: &Value) -> Option<u64> {
    opts.field("thinking").as_ref().and_then(budget_of)
}

/// The bound a `drain` operation is failed at.
pub(crate) const OPERATION_DRAIN: Duration = Duration::from_secs(600);

/// The engine operations that are `drain`-class when cancelled (they write); every other
/// operation is aborted.
fn operation_class(builtin: &str) -> ToolClass {
    match builtin {
        "memory.remember"
        | "memory.edit"
        | "memory.forget"
        | "memory.propose"
        | "commitments.propose"
        | "commitments.cas"
        | "commitments.supersede"
        | "agents.merge"
        | "agents.worktree"
        | "session.update_plan"
        | "session.update_state"
        | "session.checkpoint"
        | "session.rewind_files"
        | "session.branch"
        | "session.start"
        | "context.compact" => ToolClass::drain(OPERATION_DRAIN),
        _ => ToolClass::abort(false),
    }
}

/// The class an effect is cancelled by: its tool's for a tool call (from the host's table),
/// `abort` for model calls and approvals (an approval pending is withdrawn), and the
/// operation's own otherwise.
pub(crate) fn class_of(host: &dyn super::Host, frame: &FrameCtx, call: &Call) -> ToolClass {
    match call {
        Call::Tool(t, _) => host.tool_class(frame, &t.tool),
        Call::Op(o) => operation_class(&o.builtin),
        Call::Model(_)
        | Call::Stream(_)
        | Call::StreamNext
        | Call::StreamCancel
        | Call::Embed(..)
        | Call::Count(..)
        | Call::Chat(..)
        | Call::Approve(_)
        | Call::Event(_)
        | Call::Unknown(_) => ToolClass::abort(false),
    }
}

/// The output-only built-ins.
fn output_only(b: &str) -> bool {
    b.starts_with("log.")
        || matches!(
            b,
            "trace.event" | "session.emit" | "session.stream" | "session.notify"
        )
}

fn approval(b: &str, args: &[(Arc<str>, Value)]) -> ApprovalRequest {
    let labelled = |name: &str| {
        let v = arg(args, name);
        Labelled::new(
            v.and_then(Value::as_text).unwrap_or_default().to_owned(),
            v.map_or(crate::labels::Labels::NONE, Value::labels),
        )
    };
    if b == "declassify" {
        ApprovalRequest {
            kind: ApprovalKind::Declassify,
            summary: labelled("because"),
            detail: None,
        }
    } else {
        ApprovalRequest {
            kind: ApprovalKind::Request,
            summary: labelled("summary"),
            detail: arg(args, "detail").cloned(),
        }
    }
}

/// An output-only built-in's event.
fn event_call(req: &EffectRequest, builtin: Arc<str>, args: Vec<(Arc<str>, Value)>) -> Call {
    Call::Event(RatioEvent {
        builtin,
        key: req.key(),
        args,
        secret: false,
    })
}

/// A tool built-in's call, with the count of tool calls it runs.
fn tool_call(
    req: &EffectRequest,
    builtin: Arc<str>,
    tool: &str,
    args: Vec<(Arc<str>, Value)>,
) -> Call {
    // `dispatch_all` runs as many tool calls as it is given.
    let count = if &*builtin == "tools.dispatch_all" {
        arg(&args, "calls")
            .and_then(Value::elements)
            .map_or(1, |c| c.len() as u64)
            .max(1)
    } else {
        1
    };
    Call::Tool(
        ToolInvocation {
            tool: Arc::from(tool),
            builtin,
            args,
            secret: false,
            in_defer: req.in_defer,
        },
        count,
    )
}

/// An engine operation; a prompt argument is sent rendered (the interpreter rendered it into
/// the request's spec), never as a value.
fn op_call(req: &EffectRequest, builtin: Arc<str>, mut args: Vec<(Arc<str>, Value)>) -> Call {
    let b = &*builtin;
    let mut rendered = Vec::new();
    if let (Some(name), Some(spec)) = (prompt_param(b), &req.model)
        && let Some(i) = args.iter().position(|(n, _)| &**n == name)
    {
        args.remove(i);
        rendered.push((Arc::from(name), Arc::clone(&spec.rendered)));
    }
    Call::Op(Operation {
        family: OpFamily::of(b),
        builtin,
        args,
        rendered,
        secret: false,
    })
}

/// The host call `req` makes.
pub(crate) fn classify(req: &EffectRequest) -> Call {
    let builtin = Arc::clone(&req.builtin);
    let b = &*builtin;
    let Some(t) = traits(b) else {
        if output_only(b) {
            return event_call(req, builtin, named_args(req));
        }
        return Call::Unknown(builtin);
    };
    let args = named_args(req);
    if b == "model.count_tokens"
        && let Some(call) = count_call(req, &args)
    {
        return call;
    }
    if b == "declassify" || b == "session.request_approval" {
        return Call::Approve(approval(b, &args));
    }
    if output_only(b) {
        return event_call(req, builtin, args);
    }
    if t.effects.iter().any(|e| e == "model") {
        return model_call(req, builtin, args);
    }
    if let Some(tool) = tool_name(b, &args) {
        return tool_call(req, Arc::clone(&builtin), &tool, args);
    }
    op_call(req, builtin, args)
}

/// `model.count_tokens` of text, or of a prompt the interpreter rendered: the typed count of it
/// for its model (`model`, else the frame's, else `default`). A conversation's count is `None`
/// here: it stays the engine operation it was (as `context.tokens` is), since the conversation
/// is the host's own.
fn count_call(req: &EffectRequest, args: &[(Arc<str>, Value)]) -> Option<Call> {
    let model = arg(args, "model")
        .filter(|m| !m.is_none())
        .and_then(model_name)
        .or_else(|| req.frame.settings.model.as_ref().and_then(model_name))
        .unwrap_or_else(|| "default".to_owned());
    let model = ModelRef(Arc::from(model));
    let x = arg(args, "x")?;
    if let Some(t) = x.as_text() {
        return Some(Call::Count(
            model,
            Countable::Text(Labelled::new(t.to_owned(), x.quick())),
        ));
    }
    match &req.model {
        Some(spec) if super::guard::holds_prompt(x) => Some(Call::Count(
            model,
            Countable::Rendered(Arc::clone(&spec.rendered)),
        )),
        _ => None,
    }
}

/// The tools a `model.chat` offers: its `tools` argument, without the names offered as Ratio
/// tools (`ratio`, R-HL/S1), met with the frame's tool set, `None` when it passes none. An
/// argument that is not a set of names offers nothing.
fn offered_tools(
    frame: &FrameCtx,
    args: &[(Arc<str>, Value)],
    ratio: &[super::RatioTool],
) -> Option<crate::frame::ToolSet> {
    let v = arg(args, "tools").filter(|t| !t.is_none())?;
    let v = crate::ratio_tools::engine_names(v, ratio);
    let set = crate::frame::config::tool_set(&v, "tools")
        .unwrap_or_else(|_| crate::frame::ToolSet::none());
    Some(set.meet(&frame.scope.tools))
}

/// The `max_tokens` a call's options ask for (`opts.sampling.max_tokens`, or `opts.max_tokens`).
fn max_tokens_of(args: &[(Arc<str>, Value)]) -> Option<u64> {
    let opts = arg(args, "opts")?;
    opts.field("sampling")
        .and_then(|s| s.field("max_tokens"))
        .or_else(|| opts.field("max_tokens"))
        .and_then(|m| m.as_int())
        .and_then(|m| u64::try_from(m).ok())
}

/// The inputs a model built-in frames: they are in the rendered request, the rest are options.
const FRAMED_INPUTS: [&str; 24] = [
    "p",
    "text",
    "input",
    "candidate",
    "a",
    "b",
    "work",
    "question",
    "answer",
    "goal",
    "task",
    "trace",
    "claim",
    "evidence",
    "observations",
    "answers",
    "plan",
    "step",
    "reason",
    "critique",
    "items",
    "context",
    "instructions",
    // `think.answer_from`'s passages: their text is in the rendered request, and their
    // `id` and `source` are the caller's, never sent to a host or a model.
    "passages",
];

/// The conversation a `model.chat` or `model.chat_as` names (`0` when it names none).
fn conv_of(args: &[(Arc<str>, Value)]) -> super::ConvId {
    let conv = arg(args, "conv")
        .and_then(Value::as_int)
        .and_then(|c| u64::try_from(c).ok())
        .unwrap_or(0);
    super::ConvId(conv)
}

/// The host call a model built-in's effect makes. Every model call a `model.*` or `think.*`
/// built-in makes carries its rendered request; one that does not (a built-in this stage does
/// not carry yet) reaches no host.
fn model_call(req: &EffectRequest, builtin: Arc<str>, args: Vec<(Arc<str>, Value)>) -> Call {
    let model = model_of(&req.frame, &args);
    match &*builtin {
        "model.embed" => return embed_call(&args),
        "model.chat" => return chat_call(req, builtin, model, args),
        _ => {}
    }
    let Some(spec) = &req.model else {
        return Call::Unknown(builtin);
    };
    if &*builtin == "model.chat_as" {
        return chat_as_call(req, spec, builtin, model, args);
    }
    framed_call(req, spec, builtin, model, args)
}

/// `model.embed` of texts, each with its labels, for a model (`None`: the host's default).
fn embed_call(args: &[(Arc<str>, Value)]) -> Call {
    let texts = arg(args, "texts")
        .and_then(Value::elements)
        .unwrap_or_default()
        .iter()
        .map(|t| Labelled::new(t.as_text().unwrap_or_default().to_owned(), t.quick()))
        .collect();
    let m = arg(args, "model")
        .and_then(model_name)
        .map(|n| ModelRef(Arc::from(n)));
    Call::Embed(texts, m)
}

/// `model.chat`: a turn on a conversation, with the tools it offers.
fn chat_call(
    req: &EffectRequest,
    builtin: Arc<str>,
    model: ModelRef,
    args: Vec<(Arc<str>, Value)>,
) -> Call {
    let max_tokens = max_tokens_of(&args);
    let tools = offered_tools(&req.frame, &args, &req.ratio_tools);
    let thinking_cap = thinking_cap_of(&req.frame, &args);
    Call::Chat(
        conv_of(&args),
        super::ChatRequest {
            builtin,
            model: Some(model),
            max_tokens,
            options: args,
            instructions: None,
            schema: None,
            require_schema: false,
            attempt: 0,
            secret: false,
            tools,
            thinking_cap,
            ratio_tools: req.ratio_tools.clone(),
        },
    )
}

/// `model.chat_as`: a structured request on a conversation, its instructions rendered.
fn chat_as_call(
    req: &EffectRequest,
    spec: &crate::model::ModelSpec,
    builtin: Arc<str>,
    model: ModelRef,
    args: Vec<(Arc<str>, Value)>,
) -> Call {
    let max_tokens = max_tokens_of(&args);
    let thinking_cap = thinking_cap_of(&req.frame, &args);
    let conv = conv_of(&args);
    let options = args
        .into_iter()
        .filter(|(n, _)| &**n != "instructions")
        .collect();
    Call::Chat(
        conv,
        super::ChatRequest {
            builtin,
            model: Some(model),
            max_tokens,
            options,
            instructions: (!spec.rendered.is_empty()).then(|| Arc::clone(&spec.rendered)),
            schema: spec.schema.clone(),
            require_schema: spec.require_schema,
            attempt: spec.attempt,
            secret: false,
            // `chat_as` asks for a `T` with no tools offered (chapter 06).
            tools: Some(crate::frame::ToolSet::none()),
            thinking_cap,
            ratio_tools: Vec::new(),
        },
    )
}

/// Any other model built-in: its request is the rendered one, the inputs it frames left out of
/// the options (their labels still count).
fn framed_call(
    req: &EffectRequest,
    spec: &crate::model::ModelSpec,
    builtin: Arc<str>,
    model: ModelRef,
    args: Vec<(Arc<str>, Value)>,
) -> Call {
    use crate::model::CallKind;
    let max_tokens = max_tokens_of(&args);
    let thinking_cap = thinking_cap_of(&req.frame, &args);
    let (dropped, mut options): (Vec<_>, Vec<_>) = args
        .into_iter()
        .partition(|(n, _)| FRAMED_INPUTS.contains(&&**n));
    // What the rendered request holds is not sent twice, but its labels always count.
    let inputs = dropped
        .iter()
        .fold(crate::labels::Labels::NONE, |l, (_, v)| l | v.quick());
    if !inputs.is_empty() {
        options.push((Arc::from("~inputs"), Value::unit().with_labels(inputs)));
    }
    let m = ModelRequest {
        builtin,
        model,
        rendered: Arc::clone(&spec.rendered),
        max_tokens,
        options,
        schema: spec.schema.clone(),
        attempt: spec.attempt,
        temperature: spec.temperature,
        logprobs: spec.logprobs,
        raw: spec.raw,
        require_schema: spec.require_schema,
        secret: false,
        thinking_cap,
    };
    match spec.kind {
        CallKind::Generate => Call::Model(m),
        CallKind::Stream => Call::Stream(m),
        CallKind::StreamNext => Call::StreamNext,
        CallKind::StreamCancel => Call::StreamCancel,
    }
}

/// The value a model reply is given to the machine (and taped) as: its text, or, when it came
/// with token log probabilities or a mechanism, `{ text, tokens?: [{ token, logprob,
/// top: [{ token, logprob }] }], mechanism?: "native" | "grammar" }`.
pub(crate) fn response_value(r: &super::ModelResponse) -> Value {
    let v = tokens_value(r);
    let Some(m) = r.constrained else {
        return v;
    };
    let mut fields = vec![("mechanism", Value::text(m.name()))];
    if v.as_text().is_some() {
        fields.push(("text", v.clone()));
    } else {
        fields.push(("text", v.field("text").unwrap_or_default()));
        fields.push(("tokens", v.field("tokens").unwrap_or_default()));
    }
    Value::record(fields).unwrap_or(v)
}

/// The mechanism a taped or delivered model answer names (`None` when it names none).
///
/// # Errors
///
/// When it names one this library does not know.
pub(crate) fn answer_mechanism(v: &Value) -> Result<Option<super::Mechanism>, String> {
    if v.as_text().is_some() {
        return Ok(None);
    }
    match v.field("mechanism").filter(|m| !m.is_none()) {
        None => Ok(None),
        Some(m) => m
            .as_text()
            .and_then(super::Mechanism::named)
            .map(Some)
            .ok_or_else(|| "a model answer names an unknown mechanism".to_owned()),
    }
}

fn tokens_value(r: &super::ModelResponse) -> Value {
    let text = Value::text(&r.text.value).with_labels(r.text.labels);
    let Some(tokens) = &r.tokens else {
        return text;
    };
    let tok = |t: &str, lp: f64| {
        Value::record(vec![
            ("logprob", Value::float(lp)),
            ("token", Value::text(t).with_labels(r.text.labels)),
        ])
    };
    let mut items = Vec::with_capacity(tokens.len());
    for t in tokens {
        let top: Vec<Value> = t
            .top
            .iter()
            .filter_map(|(s, lp)| tok(s, *lp).ok())
            .collect();
        let Ok(top) = Value::list(top) else {
            return text;
        };
        let Ok(rec) = Value::record(vec![
            ("logprob", Value::float(t.logprob)),
            ("token", Value::text(&t.token).with_labels(r.text.labels)),
            ("top", top),
        ]) else {
            return text;
        };
        items.push(rec);
    }
    match Value::list(items)
        .and_then(|l| Value::record(vec![("text", text.clone()), ("tokens", l)]))
    {
        Ok(v) => v,
        Err(_) => text,
    }
}

/// A `Finish` as the tape and the language name it (`stop`, `length`, `cancelled`).
pub(crate) fn finish_name(f: super::Finish) -> &'static str {
    match f {
        super::Finish::Done => "stop",
        super::Finish::MaxTokens => "length",
        super::Finish::Cancelled => "cancelled",
        super::Finish::ToolCalls => "tool_calls",
    }
}

/// What a plain `model.chat` records: the host's reply facts, `{ text, usage: { input, output,
/// cost }, finish, model, tool_calls? }` (`finish` a plain string; `tool_calls`, `[{ id, name,
/// arguments }]` with the arguments as labelled JSON text, only when the reply has some, so a
/// reply without them is taped as before), never the program's `ModelReply`, which both live
/// and replay build from this ([`value_response`] reads it back).
pub(crate) fn chat_tape_value(r: &super::ModelResponse, model: &str) -> Value {
    let int = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    let text = Value::text(&r.text.value).with_labels(r.text.labels);
    let Ok(usage) = Value::record(vec![
        ("cost", int(r.usage.cost)),
        ("input", int(r.usage.input_tokens)),
        ("output", int(r.usage.output_tokens)),
    ]) else {
        return text;
    };
    let mut fields = vec![
        ("finish", Value::text(finish_name(r.finish))),
        ("model", Value::text(model)),
        ("text", text.clone()),
        ("usage", usage),
    ];
    if !r.tool_calls.is_empty() {
        let calls: Vec<Value> = r
            .tool_calls
            .iter()
            .filter_map(|c| {
                Value::record(vec![
                    (
                        "arguments",
                        Value::text(&c.arguments.value).with_labels(c.arguments.labels),
                    ),
                    ("id", Value::text(&c.id)),
                    ("name", Value::text(&c.name)),
                ])
                .ok()
            })
            .collect();
        let Ok(calls) = Value::list(calls) else {
            return text;
        };
        fields.push(("tool_calls", calls));
    }
    Value::record(fields).unwrap_or(text)
}

/// The tool calls a taped `model.chat` answer holds ([`chat_tape_value`]'s `tool_calls`), each
/// call's arguments with every label read with them.
fn taped_tool_calls(v: &Value) -> Vec<super::ToolCall> {
    let Some(items) = v.field("tool_calls").and_then(|l| l.elements()) else {
        return Vec::new();
    };
    let text = |c: &Value, name: &str| {
        c.field(name)
            .and_then(|x| x.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    items
        .iter()
        .map(|c| {
            let arguments = c.field("arguments").unwrap_or_default();
            super::ToolCall::new(
                &text(c, "id"),
                &text(c, "name"),
                Labelled::new(
                    arguments.as_text().unwrap_or_default().to_owned(),
                    arguments.quick(),
                ),
            )
        })
        .collect()
}

/// The token a taped answer holds with its log probability and its top alternatives.
fn taped_logprob(i: &Value) -> super::TokenLogprob {
    let token = |x: &Value| {
        x.field("token")
            .and_then(|t| t.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    let logprob = |x: &Value| x.field("logprob").and_then(|l| l.as_float()).unwrap_or(0.0);
    super::TokenLogprob {
        token: token(i),
        logprob: logprob(i),
        top: i
            .field("top")
            .and_then(|x| x.elements())
            .unwrap_or_default()
            .iter()
            .map(|e| (token(e), logprob(e)))
            .collect(),
    }
}

/// The reply a taped model answer holds ([`response_value`] read back).
pub(crate) fn value_response(v: &Value) -> super::ModelResponse {
    let (text, tokens) = if let Some(t) = v.as_text() {
        (Labelled::new(t.to_owned(), v.quick()), None)
    } else {
        let t = v.field("text").unwrap_or_default();
        let tokens = v
            .field("tokens")
            .and_then(|l| l.elements())
            .map(|items| items.iter().map(taped_logprob).collect());
        (
            Labelled::new(t.as_text().unwrap_or_default().to_owned(), v.quick()),
            tokens,
        )
    };
    // A `model.chat` entry also holds the usage and finish the host reported; an older one (a
    // plain text) has the defaults.
    let usage = v
        .field("usage")
        .filter(|u| !u.is_none())
        .map(|u| {
            let n = |k: &str| {
                u.field(k)
                    .and_then(|x| x.as_int())
                    .and_then(|x| u64::try_from(x).ok())
                    .unwrap_or(0)
            };
            super::Usage {
                input_tokens: n("input"),
                output_tokens: n("output"),
                cost: n("cost"),
            }
        })
        .unwrap_or_default();
    let finish = match v.field("finish").as_ref().and_then(Value::as_text) {
        Some("length") => super::Finish::MaxTokens,
        Some("cancelled") => super::Finish::Cancelled,
        Some("tool_calls") => super::Finish::ToolCalls,
        _ => super::Finish::Done,
    };
    super::ModelResponse {
        text,
        usage,
        tokens,
        finish,
        constrained: answer_mechanism(v).ok().flatten(),
        tool_calls: taped_tool_calls(v),
    }
}
