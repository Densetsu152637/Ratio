//! The sink guard (chapter 03, "Sinks"; chapter 10, "Security requirements by side").
//!
//! The interpreter wraps every host in a [`Guard`]; no host can opt out of it, because the
//! evaluation builds it around whatever host it is given, and calls the host through it for
//! every effect. The guard refuses a labelled value at every secrecy sink before the host sees
//! it (`Denied { by: secrecy }`), recomputes the per-call secrecy flag from the labels (never
//! trusting a flag it was handed), redacts labelled parts of an approval's text, and checks
//! every frame it forwards against its parent with [`check_within`] as defence in depth. The
//! engine enforces the same sinks again at dispatch from the flag, which catches a bug here
//! (but not a dropped label: propagation is the interpreter's alone).
//!
//! The rules fail closed. They are read from the checker's table of built-ins: a tool or
//! operation is a sink unless the table marks it `@local` (its effects keep its arguments on the
//! machine) or `@pure`; `write_file` and `edit_file` may write a secret only to a path in
//! `ratio.secret_paths`; a built-in the table does not know is refused outright. Where the
//! guard cannot know what the engine knows, it refuses: an MCP server may be local, a model
//! without a card may be local; a labelled value reaches none of them through the guard.

use std::sync::Arc;
use std::time::Instant;

use super::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, DeniedBy, Digest, EffectCtx,
    EffectKey, FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef,
    ModelRequest, ModelResponse, OpFamily, Operation, RatioEvent, TokenCount, ToolClass,
    ToolInvocation, ToolOutcome, Usage,
};
use crate::commitments::refinement::{self, BEGIN, COMMIT, Snapshot};
use crate::frame::{FrameCtx, Location, check_within};
use crate::labels::Labels;
use crate::value::Value;

/// How a sink treats labelled arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SinkRule {
    /// Not a sink: labelled arguments pass, with the secrecy flag set.
    Open,
    /// A sink: any labelled argument is refused.
    Refuse,
    /// `write_file` and `edit_file`: labelled content is refused unless the target path
    /// itself matches `ratio.secret_paths` (the path argument must be unlabelled either way).
    UnlessSecretPath,
}

/// Whether the checker's table marks `builtin` as keeping its arguments on the machine.
fn local(builtin: &str) -> bool {
    super::bridge::traits(builtin).is_some_and(|t| (t.local || t.pure) && !t.secrecy_sink)
}

/// The sink rule of a tool call made by `builtin` naming `tool` (chapter 03, "Sinks"): a sink
/// unless the table marks the built-in `@local`, whatever the tool it names.
#[must_use]
pub fn sink_rule(builtin: &str, tool: &str) -> SinkRule {
    // They can reach any tool by name, outbound ones included.
    if matches!(
        builtin,
        "tools.call_tool" | "tools.mcp_call" | "tools.dispatch" | "tools.dispatch_all"
    ) {
        return SinkRule::Refuse;
    }
    if matches!(tool, "write_file" | "edit_file") {
        return SinkRule::UnlessSecretPath;
    }
    if local(builtin) {
        SinkRule::Open
    } else {
        SinkRule::Refuse
    }
}

/// The sink rule of an engine operation or output event: a sink unless the table marks it
/// `@local` (logs, traces, streams and notices pass, for the host to redact).
#[must_use]
pub fn operation_rule(builtin: &str) -> SinkRule {
    if builtin.starts_with("log.")
        || matches!(builtin, "trace.event" | "session.stream" | "session.notify")
    {
        return SinkRule::Open;
    }
    if local(builtin) {
        SinkRule::Open
    } else {
        SinkRule::Refuse
    }
}

fn labels_of<'a>(values: impl IntoIterator<Item = &'a Value>) -> Labels {
    values
        .into_iter()
        .fold(Labels::NONE, |acc, v| match crate::sink::check(v) {
            Ok(()) => acc,
            Err(l) => acc | l,
        })
}

fn args_labels(args: &[(Arc<str>, Value)]) -> Labels {
    labels_of(args.iter().map(|(_, v)| v))
}

/// Whether `v` holds a `Prompt` value in itself or in any data it contains (its records,
/// tuples, lists, maps and variant payloads; a function value's captures are not data sent).
pub(crate) fn holds_prompt(v: &Value) -> bool {
    use crate::value::Repr;
    match &v.repr {
        Repr::Prompt(_) => true,
        Repr::Tuple(_)
        | Repr::Record(_)
        | Repr::Computed(_)
        | Repr::Quote(_)
        | Repr::List(_)
        | Repr::Map(_)
        | Repr::VariantP(_) => {
            let mut found = false;
            v.for_each_child(&mut |c| found = found || holds_prompt(c));
            found
        }
        _ => false,
    }
}

/// Refuses a request that would hand the host a `Prompt` value (`HOST_API_VERSION` 4: no host
/// renders a prompt; the interpreter sends every prompt rendered, so the framing rules stay its
/// own). `Invalid`, before the host sees anything.
///
/// # Errors
///
/// `Invalid` naming the argument that holds a prompt.
pub(crate) fn no_prompts<'a>(
    what: &str,
    args: impl IntoIterator<Item = (&'a str, &'a Value)>,
) -> Result<(), HostError> {
    for (name, v) in args {
        #[cfg(all(test, feature = "r6-token-pilot"))]
        if v.holds_checked_arguments() {
            return Err(HostError::Invalid {
                message: format!("`{what}`'s `{name}` holds checked arguments"),
            });
        }
        if holds_prompt(v) {
            return Err(HostError::Invalid {
                message: format!(
                    "`{what}`'s `{name}` holds a `Prompt` value, which never crosses to the host: \
                     the interpreter sends every prompt rendered"
                ),
            });
        }
    }
    Ok(())
}

fn named(args: &[(Arc<str>, Value)]) -> impl Iterator<Item = (&str, &Value)> {
    args.iter().map(|(n, v)| (&**n, v))
}

/// Refuses an MCP tool call whose name is ambiguous (`Invalid`): `tools.mcp_*`'s `server` and
/// `tool` must have the one name [`super::bridge::mcp_name`] gives them, and a name passed to
/// `tools.call_tool` with the `mcp__` prefix must be one it gives, and so must every `mcp__`
/// name of a call a model chose (`tools.dispatch`, `tools.dispatch_all`, so `model.loop`), so
/// the scope the call is checked against and the server the host reaches agree. A host takes
/// the server to be everything up to the first `__` after the prefix.
fn check_mcp_name(call: &ToolInvocation) -> Result<(), HostError> {
    let text = |n: &str| call.arg(n).and_then(Value::as_text).unwrap_or_default();
    let ok =
        match &*call.builtin {
            "tools.mcp_call" => super::bridge::mcp_name(text("server"), text("tool"))
                .is_some_and(|n| *n == *call.tool),
            "tools.mcp_resources"
            | "tools.mcp_read_resource"
            | "tools.mcp_prompts"
            | "tools.mcp_get_prompt" => super::bridge::mcp_parts(&call.tool)
                .is_some_and(|(server, _)| server == text("server")),
            "tools.call_tool" if call.tool.starts_with("mcp__") => {
                super::bridge::mcp_parts(&call.tool).is_some()
            }
            // The calls a model chose reach the host by the names it wrote.
            "tools.dispatch" | "tools.dispatch_all" => call.tool_calls()?.iter().all(|c| {
                !c.name.starts_with("mcp__") || super::bridge::mcp_parts(&c.name).is_some()
            }),
            _ => true,
        };
    if ok {
        Ok(())
    } else {
        Err(HostError::Invalid {
            message: format!(
                "`{}` names an MCP server or tool without one unambiguous name \
                 (`mcp__<server>__<tool>`: a server without `__` or `*`, not starting or ending \
                 with `_`; a non-empty tool)",
                call.builtin
            ),
        })
    }
}

fn refusal(what: &str) -> HostError {
    HostError::secrecy(format!("a secret cannot reach {what}"))
}

fn refused<T: Send + 'static>(e: HostError) -> HostFuture<Result<T, HostError>> {
    Box::pin(async move { Err(e) })
}

/// A stream the guard refused: it fails at once.
pub(crate) struct Refused(pub(crate) Option<HostError>);

impl super::ModelStream for Refused {
    fn poll_next(&mut self, _: &mut std::task::Context<'_>) -> std::task::Poll<super::StreamItem> {
        match self.0.take() {
            Some(e) => {
                std::task::Poll::Ready(super::StreamItem::Failed(e, Some(super::Usage::default())))
            }
            None => std::task::Poll::Pending,
        }
    }
}

/// The placeholder a labelled part of an approval's text is shown as.
fn placeholder(labels: Labels) -> String {
    let sources: Vec<String> = (0..32)
        .filter(|i| labels.contains(Labels::source(*i)))
        .map(|i| i.to_string())
        .collect();
    format!("[secret: source {}]", sources.join(", "))
}

/// `v` with every labelled part replaced by a placeholder naming its label sources: text
/// leaves, list elements, record fields and tuple items are redacted one by one; a part whose
/// own labels decided its shape (or any other labelled kind) is replaced whole.
pub(crate) fn redact(v: &Value) -> Value {
    use crate::value::Repr;
    if crate::sink::check(v).is_ok() {
        return v.clone();
    }
    if !v.labels().is_empty() {
        return Value::text(&placeholder(v.scan()));
    }
    match &v.repr {
        Repr::List(l) => {
            let mut items = Vec::new();
            l.for_each(&mut |x| items.push(redact(x)));
            Value::list(items).unwrap_or_else(|_| Value::text(&placeholder(v.scan())))
        }
        Repr::Tuple(a) => Value::tuple(a.items.iter().map(redact).collect())
            .unwrap_or_else(|_| Value::text(&placeholder(v.scan()))),
        Repr::Record(r) | Repr::Computed(r) | Repr::Quote(r) => {
            let fields: Vec<(&str, Value)> = r
                .layout
                .names
                .iter()
                .zip(r.items.iter())
                .map(|(n, x)| (&**n, redact(x)))
                .collect();
            Value::record(fields).unwrap_or_else(|_| Value::text(&placeholder(v.scan())))
        }
        _ => Value::text(&placeholder(v.scan())),
    }
}

/// The guard every evaluation wraps its host in.
pub struct Guard {
    inner: Arc<dyn Host>,
    /// The **test flag** (slice T): whether this evaluation may script its host
    /// (`eval.script_model`, `eval.script_tool`). Only the test runner
    /// ([`crate::testing::run`]) sets it, through [`crate::Evaluation`]; no host and no program
    /// can.
    test: std::sync::atomic::AtomicBool,
}

/// The built-ins only a test may call: they script the testing host.
pub(crate) fn is_script(builtin: &str) -> bool {
    matches!(builtin, "eval.script_model" | "eval.script_tool")
}

/// Whether an effect is made in a concurrent branch: its key has a branch path, or its frame's
/// path has a branch element (`c<site>#<occurrence>.b<index>`, the only elements without an
/// `@`) below the evaluation's root.
pub(crate) fn in_branch(key: &super::EffectKey) -> bool {
    !key.branch.is_empty() || key.frame.split('/').skip(1).any(|s| !s.contains('@'))
}

impl std::fmt::Debug for Guard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Guard")
    }
}

impl Guard {
    /// A guard around `inner`, not yet in test mode.
    #[must_use]
    pub fn new(inner: Arc<dyn Host>) -> Guard {
        Guard {
            inner,
            test: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Sets the test flag (see [`Guard`]): only the test runner calls it.
    pub(crate) fn allow_scripts(&self) {
        self.test.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The interpreter's own refusal of a script call (slice T), before any host is asked:
    /// `Invalid` without the test flag, and `Invalid` in a concurrent branch (a script's order
    /// must be the program's, never a completion order's).
    fn refuse_script(&self, builtin: &str, key: &super::EffectKey) -> Option<HostError> {
        if !is_script(builtin) {
            return None;
        }
        if !self.test.load(std::sync::atomic::Ordering::SeqCst) {
            return Some(HostError::Invalid {
                message: format!(
                    "`{builtin}` is available only in `test` blocks run by `ratio test`"
                ),
            });
        }
        in_branch(key).then(|| HostError::Invalid {
            message: format!(
                "`{builtin}` in a concurrent branch: write scripts at the test's top level"
            ),
        })
    }

    /// Checks a tool call and sets its secrecy flag.
    ///
    /// # Errors
    ///
    /// `Denied { by: secrecy }` when a labelled argument would reach a sink.
    pub fn check_tool(&self, frame: &FrameCtx, call: &mut ToolInvocation) -> Result<(), HostError> {
        no_prompts(&call.builtin, named(&call.args))?;
        check_mcp_name(call)?;
        let labels = args_labels(&call.args);
        call.secret = !labels.is_empty();
        if !call.secret {
            return Ok(());
        }
        match sink_rule(&call.builtin, &call.tool) {
            SinkRule::Open => Ok(()),
            SinkRule::Refuse => Err(refusal(&format!("the tool `{}`", call.tool))),
            SinkRule::UnlessSecretPath => {
                let path = call.arg("path");
                let path_labelled = path.is_some_and(|p| crate::sink::check(p).is_err());
                let secret_path = path
                    .and_then(Value::as_text)
                    .is_some_and(|p| self.inner.is_secret_path(frame, p));
                if path_labelled || !secret_path {
                    Err(refusal(&format!(
                        "`{}` outside `ratio.secret_paths`",
                        call.tool
                    )))
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Checks an engine operation and sets its secrecy flag.
    ///
    /// # Errors
    ///
    /// `Denied { by: secrecy }` when a labelled argument would reach a sink.
    /// `Invalid` for a malformed `meta.evaluate` request.
    pub fn check_operation(op: &mut Operation) -> Result<(), HostError> {
        no_prompts(&op.builtin, named(&op.args))?;
        let rendered = op
            .rendered
            .iter()
            .fold(Labels::NONE, |l, (_, r)| l | r.labels());
        op.secret = !(args_labels(&op.args) | rendered).is_empty();
        if op.secret && operation_rule(&op.builtin) == SinkRule::Refuse {
            return Err(refusal(&format!("`{}`", op.builtin)));
        }
        if &*op.builtin == "meta.evaluate" {
            Self::evaluation_candidate(op)?;
        }
        Ok(())
    }

    /// Extracts the sole argument allowed in a native `meta.evaluate` request.
    ///
    /// # Errors
    ///
    /// `Invalid` for another operation, any other argument shape, or a nonpositive handle.
    /// `Denied { by: secrecy }` for a labelled handle.
    pub fn evaluation_candidate(op: &Operation) -> Result<i64, HostError> {
        if op.family == OpFamily::Meta
            && &*op.builtin == "meta.evaluate"
            && op.rendered.is_empty()
            && let [(name, value)] = op.args.as_slice()
            && &**name == "candidate"
            && let Some(candidate) = value.as_int().filter(|id| *id > 0)
        {
            if op.secret || !value.labels().is_empty() {
                return Err(refusal("`meta.evaluate`"));
            }
            return Ok(candidate);
        }
        Err(HostError::Invalid {
            message: "`meta.evaluate` expects one positive candidate handle".to_owned(),
        })
    }

    fn check_refinement(frame: &FrameCtx, op: &mut Operation) -> Result<(), HostError> {
        if op.family != OpFamily::Commitments || !op.rendered.is_empty() {
            return Err(HostError::Invalid {
                message: "invalid refinement operation".to_owned(),
            });
        }
        Guard::check_operation(op)?;
        refinement::check_caps(op, &frame.scope.commitments).map_err(|message| HostError::Denied {
            by: DeniedBy::Attenuation,
            message,
        })
    }

    /// Checks an output-only event and sets its secrecy flag (`session.emit` is a sink; logs,
    /// traces and streams pass, for the host to redact).
    ///
    /// # Errors
    ///
    /// `Denied { by: secrecy }` for a labelled `session.emit`.
    pub fn check_event(event: &mut RatioEvent) -> Result<(), HostError> {
        no_prompts(&event.builtin, named(&event.args))?;
        event.secret = !args_labels(&event.args).is_empty();
        if event.secret && operation_rule(&event.builtin) == SinkRule::Refuse {
            return Err(refusal(&format!("`{}`", event.builtin)));
        }
        Ok(())
    }

    /// Whether `model` is local (its card says so); a model whose card cannot be read counts
    /// as hosted.
    fn is_local(&self, frame: &FrameCtx, model: Option<&ModelRef>) -> bool {
        model
            .and_then(|m| self.inner.resolve_model(frame, m).ok())
            .is_some_and(|c| c.location == Location::Local)
    }

    /// Whether `model` is the model the host will use for a request with `options` in `frame`,
    /// and local: the selector the host reads (`opts.model`, else the frame's `model`) must name
    /// exactly `model`, so the guard decides on the one identity the host resolves. A selector
    /// that names no model here (`ModelRef.session`, `inherit`, `Routed`) or another model leaves
    /// the host free to resolve it otherwise: it counts as hosted (fail closed).
    fn is_bound_local(
        &self,
        frame: &FrameCtx,
        options: &[(Arc<str>, Value)],
        model: Option<&ModelRef>,
    ) -> bool {
        let selector = options
            .iter()
            .find(|(n, _)| &**n == "opts")
            .and_then(|(_, o)| o.field("model"))
            .filter(|m| !m.is_none())
            .or_else(|| frame.settings.model.clone().filter(|m| !m.is_none()));
        let bound = match (&selector, model) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(s), Some(m)) => super::bridge::model_name(s).as_deref() == Some(&*m.0),
        };
        bound && self.is_local(frame, model)
    }

    /// Checks a model request and sets its secrecy flag: a labelled prompt, option or frame
    /// setting (`system`, `thinking`, `sampling`, `effort`, `model`) may reach a local model
    /// only, and only one the request binds ([`Guard::is_bound_local`]).
    ///
    /// # Errors
    ///
    /// `Denied { by: secrecy }` for a secret sent to a hosted model.
    pub fn check_model(&self, frame: &FrameCtx, req: &mut ModelRequest) -> Result<(), HostError> {
        no_prompts(&req.builtin, named(&req.options))?;
        let labels = req.rendered.labels()
            | labels_of(req.options.iter().map(|(_, v)| v))
            | frame.settings.model_labels();
        req.secret = !labels.is_empty();
        if req.secret && !self.is_bound_local(frame, &req.options, Some(&req.model)) {
            return Err(refusal(&format!("the hosted model `{}`", req.model.0)));
        }
        Ok(())
    }

    /// Generates a locked reply for the scheduler. Usage reported by the host is retained
    /// when validation refuses its reply. Only a validated tape value crosses this boundary.
    pub(crate) fn generate_locked(
        &self,
        frame: FrameCtx,
        cx: EffectCtx,
        mut req: ModelRequest,
    ) -> HostFuture<(Result<Value, HostError>, Option<Usage>)> {
        if let Err(error) = self.check_model(&frame, &mut req) {
            return Box::pin(async move { (Err(error), None) });
        }
        let reply = Arc::clone(&self.inner).generate(frame, cx, req);
        Box::pin(async move {
            match reply.await {
                Ok(reply) => (
                    super::bridge::locked_response_value(&reply),
                    Some(reply.usage),
                ),
                Err(error) => (Err(error), None),
            }
        })
    }

    /// `model.count_tokens` of a conversation (an engine operation): a labelled conversation (or
    /// one whose labels cannot be read) counted for a hosted model is refused, as a count of
    /// labelled text is; a `model` that names no model is `Invalid`, as for a typed count, and
    /// so is an `x` that is not a conversation id.
    ///
    /// # Errors
    ///
    /// `Denied { by: secrecy }`; `Invalid`.
    fn check_conversation_count(&self, frame: &FrameCtx, op: &Operation) -> Result<(), HostError> {
        if &*op.builtin != "model.count_tokens" {
            return Ok(());
        }
        // Text and prompts are counted through the typed count; what reaches the operation
        // must be a conversation, a non-negative integer id. Anything else is refused rather
        // than counted unchecked.
        let Some(conv) = op
            .args
            .iter()
            .find(|(n, _)| &**n == "x")
            .and_then(|(_, v)| v.as_int())
            .and_then(|c| u64::try_from(c).ok())
        else {
            return Err(HostError::Invalid {
                message: "`model.count_tokens` of something that is not a conversation id"
                    .to_owned(),
            });
        };
        let given = op
            .args
            .iter()
            .find(|(n, _)| &**n == "model")
            .map(|(_, v)| v)
            .filter(|v| !v.is_none());
        if given.is_some_and(|m| super::bridge::model_name(m).is_none()) {
            return Err(HostError::Invalid {
                message: "`model.count_tokens`'s `model` must name a model (a name or \
                          `ModelRef.Named`)"
                    .to_owned(),
            });
        }
        let model = given
            .and_then(super::bridge::model_name)
            .or_else(|| {
                frame
                    .settings
                    .model
                    .as_ref()
                    .and_then(super::bridge::model_name)
            })
            .unwrap_or_else(|| "default".to_owned());
        let labelled = self
            .inner
            .conversation_labels(frame, ConvId(conv))
            .map_or(true, |l| !l.is_empty());
        if labelled && !self.is_local(frame, Some(&ModelRef(Arc::from(model.as_str())))) {
            return Err(refusal(&format!("a count for the hosted model `{model}`")));
        }
        Ok(())
    }

    /// Checks a chat request's options for prompts and sets its secrecy flag from its options
    /// and its rendered instructions (the conversation's own labels are the caller's to add).
    ///
    /// # Errors
    ///
    /// `Invalid` for a `Prompt` value among the options.
    pub fn check_chat(req: &mut ChatRequest) -> Result<(), HostError> {
        no_prompts(&req.builtin, named(&req.options))?;
        let instructions = req
            .instructions
            .as_ref()
            .map_or(Labels::NONE, |r| r.labels());
        req.secret = !(args_labels(&req.options) | instructions).is_empty();
        Ok(())
    }

    /// An approval's summary and detail with every labelled part replaced by a placeholder
    /// naming its label sources: the user is asked, but no secret is shown to the host.
    #[must_use]
    pub fn redact_approval(mut req: ApprovalRequest) -> ApprovalRequest {
        if req.summary.is_labelled() {
            req.summary = Labelled::plain(placeholder(req.summary.labels));
        }
        if let Some(d) = &req.detail {
            req.detail = Some(redact(d));
        }
        req
    }
}

/// A reply to a request that offered no tools, refused when it carries tool calls
/// (`HOST_API_VERSION` 5): nothing could have offered the tools it names.
fn no_tool_calls(
    fut: HostFuture<Result<ModelResponse, HostError>>,
    builtin: &str,
) -> HostFuture<Result<ModelResponse, HostError>> {
    only_tool_calls(fut, builtin, crate::frame::ToolSet::none(), Vec::new())
}

/// A reply to a request that offered the engine tools `offered` and the Ratio tools `ratio`
/// (R-HL/S1), refused when it carries a call to any other tool: what a model was not offered is
/// never dispatched, whatever else the frame's scope holds.
fn only_tool_calls(
    fut: HostFuture<Result<ModelResponse, HostError>>,
    builtin: &str,
    offered: crate::frame::ToolSet,
    ratio: Vec<Arc<str>>,
) -> HostFuture<Result<ModelResponse, HostError>> {
    let builtin = builtin.to_owned();
    Box::pin(async move {
        match fut.await {
            Ok(r)
                if r.tool_calls
                    .iter()
                    .any(|c| !ratio.contains(&c.name) && !offered.allows(&c.name)) =>
            {
                let what = match (offered.is_empty(), ratio.is_empty()) {
                    (true, true) => "offers no tools",
                    (true, false) => "offers only Ratio tools",
                    (false, _) => "offers only some tools",
                };
                Err(HostError::ModelFailed {
                    message: Labelled::new(
                        format!(
                            "a reply to `{builtin}`, which {what}, carries a call to a tool it \
                             did not offer"
                        ),
                        r.text.labels,
                    ),
                })
            }
            other => other,
        }
    })
}

impl Host for Guard {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        if let Err(e) = self.check_model(&frame, &mut req) {
            return refused(e);
        }
        // A single request offers no tools: a reply with tool calls is refused.
        let name = req.builtin.to_string();
        no_tool_calls(Arc::clone(&self.inner).generate(frame, cx, req), &name)
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut req: ModelRequest,
    ) -> Box<dyn super::ModelStream> {
        if let Err(e) = self.check_model(&frame, &mut req) {
            return Box::new(Refused(Some(e)));
        }
        Arc::clone(&self.inner).stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        if texts.iter().any(Labelled::is_labelled) && !self.is_local(&frame, model.as_ref()) {
            return refused(refusal("a hosted embedding model"));
        }
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        // A count of a secret reaches no further than a model call of it could: a hosted
        // model's count is refused, whoever asks (a program, or admission, which counts an
        // embedding's texts before the embedding itself is checked).
        if !self.is_local(&frame, Some(&model)) {
            let labelled = match &what {
                Countable::Text(t) => t.is_labelled(),
                Countable::Rendered(r) => !r.labels().is_empty(),
            };
            if labelled {
                return refused(refusal(&format!(
                    "a count for the hosted model `{}`",
                    model.0
                )));
            }
        }
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        if let Err(e) = self.check_tool(&frame, &mut call) {
            return refused(e);
        }
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn offers_typed_agent_reports(&self) -> bool {
        self.inner.offers_typed_agent_reports()
    }

    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        let c = self.inner.tool_class(frame, tool);
        // A class that breaks the contract is treated as the unlisted one.
        if c.is_bounded() {
            c
        } else {
            ToolClass::UNLISTED
        }
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.inner.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.inner.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.inner.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.inner.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        mut req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        // A call on a labelled conversation is a sink as if its whole content were secret; a
        // conversation whose labels cannot be read counts as labelled.
        if let Err(e) = Guard::check_chat(&mut req) {
            return refused(e);
        }
        // The conversation the guard checks is the one the host is told: a `conv` among the
        // request's options must name exactly it (no other conversation can be resolved from
        // them; a value that is no conversation id is refused too).
        let mismatched = req
            .options
            .iter()
            .find(|(n, _)| &**n == "conv")
            .is_some_and(|(_, v)| v.as_int().and_then(|c| u64::try_from(c).ok()) != Some(conv.0));
        if mismatched {
            return refused(HostError::Invalid {
                message: format!(
                    "`{}` on a conversation its `conv` does not name",
                    req.builtin
                ),
            });
        }
        let conv_labelled = self
            .inner
            .conversation_labels(&frame, conv)
            .map_or(true, |l| !l.is_empty());
        req.secret |= conv_labelled || !frame.settings.model_labels().is_empty();
        if req.secret && !self.is_bound_local(&frame, &req.options, req.model.as_ref()) {
            return refused(refusal("a hosted model"));
        }
        // A request that names the tools it offers (`model.chat_as`'s none, or a `model.chat`'s
        // `tools`) takes no tool calls but to those and to the Ratio tools it offers (R-HL/S1);
        // only a request that passes no `tools` offers the frame's whole scope.
        let offered = req.tools.clone();
        let ratio: Vec<Arc<str>> = req
            .ratio_tools
            .iter()
            .map(|t| Arc::clone(&t.name))
            .collect();
        let name = req.builtin.to_string();
        let fut = Arc::clone(&self.inner).chat(frame, cx, conv, req);
        match offered {
            Some(offered) => only_tool_calls(fut, &name, offered, ratio),
            None => fut,
        }
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        if !child.origin.fits(child.kind) {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!(
                    "the frame `{}` has an origin that does not fit its kind",
                    child.path
                ),
            });
        }
        if let Err(d) = check_within(&parent.scope, &child.scope, child.kind) {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!(
                    "the frame `{}` is wider than its caller in `{}`",
                    child.path,
                    d.name()
                ),
            });
        }
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if matches!(&*op.builtin, BEGIN | COMMIT) {
            return refused(HostError::Invalid {
                message: "refinement requires the dedicated host operation".to_owned(),
            });
        }
        if let Some(e) = self.refuse_script(&op.builtin, &cx.key) {
            return refused(e);
        }
        if let Err(e) = self.check_conversation_count(&frame, &op) {
            return refused(e);
        }
        if let Err(e) = Guard::check_operation(&mut op) {
            return refused(e);
        }
        // What the person is shown (`session.ask`'s questions) shows no secret to the host.
        if super::bridge::from_user(&op.builtin) {
            op.args = op
                .args
                .iter()
                .map(|(n, v)| (Arc::clone(n), redact(v)))
                .collect();
        }
        Arc::clone(&self.inner).operate(frame, cx, op)
    }

    fn operate_refinement(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if !matches!(&*op.builtin, BEGIN | COMMIT) {
            return refused(HostError::Invalid {
                message: "invalid refinement operation".to_owned(),
            });
        }
        if let Err(error) = Guard::check_refinement(&frame, &mut op) {
            return refused(error);
        }
        Arc::clone(&self.inner).operate_refinement(frame, cx, op)
    }

    fn refinement_snapshot(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<Arc<Snapshot>, HostError> {
        if &*op.builtin != BEGIN {
            return Err(HostError::Invalid {
                message: "snapshot evidence requires a refinement begin operation".to_owned(),
            });
        }
        let mut op = op.clone();
        Guard::check_refinement(frame, &mut op)?;
        refinement::receipt_token(receipt).map_err(|message| HostError::Invalid { message })?;
        self.inner.refinement_snapshot(frame, key, &op, receipt)
    }

    fn verify_refinement_commit(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<(), HostError> {
        if &*op.builtin != COMMIT {
            return Err(HostError::Invalid {
                message: "commit evidence requires a refinement commit operation".to_owned(),
            });
        }
        let mut op = op.clone();
        Guard::check_refinement(frame, &mut op)?;
        refinement::receipt_token(receipt).map_err(|message| HostError::Invalid { message })?;
        self.inner
            .verify_refinement_commit(frame, key, &op, receipt)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        if let Some(d) = &req.detail
            && let Err(e) = no_prompts("session.request_approval", [("detail", d)])
        {
            return refused(e);
        }
        Arc::clone(&self.inner).approve(frame, cx, Guard::redact_approval(req))
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> super::WallClock {
        self.inner.wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, mut event: RatioEvent) -> Result<(), HostError> {
        Guard::check_event(&mut event)?;
        self.inner.emit(frame, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block_on;
    use crate::commitments::CommitmentCaps;
    use crate::commitments::refinement::{FieldSpec, Shape};
    use crate::frame::{Session, stack::FrameStack};
    use crate::host::NoHost;
    use crate::machine::CancelToken;

    fn refinement_begin() -> (FrameCtx, EffectCtx, Operation) {
        let mut session = Session::default();
        session.scope.commitments = CommitmentCaps::default();
        let frame = FrameStack::new(&session, 100).top().ctx.clone();
        let cx = EffectCtx {
            key: EffectKey {
                frame: Arc::clone(&frame.path),
                branch: Arc::from(""),
                site: ([0; 32], 1),
                occurrence: 0,
            },
            cancel: CancelToken::new(),
            deadline: None,
        };
        let fields = refinement::begin_args(&[FieldSpec {
            field: "mode".to_owned(),
            key: "key:mode".to_owned(),
            shape: Shape::Identifier,
        }]);
        let fields = fields.into_iter().flatten().next().expect("begin fields");
        let op = Operation {
            builtin: Arc::from(BEGIN),
            family: OpFamily::Commitments,
            args: vec![(Arc::from("fields"), fields)],
            rendered: Vec::new(),
            secret: false,
        };
        (frame, cx, op)
    }

    #[test]
    fn hosts_without_refinement_support_refuse_the_effect_and_its_evidence() {
        let (frame, cx, op) = refinement_begin();
        let host = Arc::new(NoHost);
        let receipt = Value::text("receipt");
        assert!(matches!(
            block_on(Arc::clone(&host).operate_refinement(frame.clone(), cx.clone(), op.clone())),
            Err(HostError::Unsupported { .. })
        ));
        assert!(matches!(
            host.refinement_snapshot(&frame, &cx.key, &op, &receipt),
            Err(HostError::Unsupported { .. })
        ));
        let commit = Operation {
            builtin: Arc::from(COMMIT),
            ..op
        };
        assert!(matches!(
            host.verify_refinement_commit(&frame, &cx.key, &commit, &receipt),
            Err(HostError::Unsupported { .. })
        ));
    }

    #[test]
    fn guard_refuses_generic_refinement_and_checks_caps_on_the_dedicated_route() {
        let (frame, cx, op) = refinement_begin();
        let host = Arc::new(Guard::new(Arc::new(NoHost)));
        assert!(matches!(
            block_on(Arc::clone(&host).operate(frame.clone(), cx.clone(), op.clone())),
            Err(HostError::Invalid { .. })
        ));
        assert!(matches!(
            block_on(host.operate_refinement(frame, cx, op)),
            Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message,
            }) if message == "refinement requires read and write access to every key"
        ));
    }
}
