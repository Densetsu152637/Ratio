//! Ratio tools (R-HL/S1; chapter 06, *Ratio tools*): harnesses declared with `tool`, which a
//! model calls as tools.
//!
//! **Offering.** A `model.chat` (written out, or a step of `model.loop`) offers a Ratio tool
//! when its `tools` argument names it by its qualified name `ratio__<package>__<tool>` (the
//! checker writes that name for a bare `tool` item in a `ToolSet`). The engine's name wins a
//! collision: a name the frame's tool set holds exactly, or that another entry of `tools`
//! (a pattern) covers within the frame's tool set, stays an engine tool. Every other Ratio name
//! is taken out of the engine set and sent as a [`RatioTool`] spec beside the engine's
//! ([`crate::host::ChatRequest::ratio_tools`]). A `tools` of `none` (the frame's offered set)
//! offers no Ratio tool. What a chat offered is remembered per conversation, so only those
//! tools are reachable from its reply's calls.
//!
//! **Routing.** `tools.dispatch` and `tools.dispatch_all` (written out, or `model.loop`'s
//! step) send a call to a Ratio tool when its name is one the last `model.chat` on that
//! conversation offered; every other call goes to the engine as before. Each routed call, in
//! the calls' order: its arguments are decoded deep-`Untrusted` through the tool's parameter
//! schemas ([`crate::args`], `run_harness`'s rules: an unknown, repeated or missing argument,
//! or one that does not fit, is a `failed` result and nothing runs); then the tool runs as a
//! child frame of the dispatching frame, attenuated like any harness call, so it can do no
//! more than that frame (the engine checks every effect it makes). Its value becomes an `ok`
//! result (a text result as its text, anything else as JSON); a catchable error becomes a
//! `denied` result (for `Denied { by }`) or a `failed` one, its kind and message as the text;
//! a budget, cancellation or fatal error passes through. Then the host call is made as
//! before, at the same site, with the routed calls' results as `answered`: the host runs only
//! the other calls and appends every result to the conversation in the calls' order, a
//! routed one exactly as it was given (the interpreter checks the echo). So the routing is in
//! the dispatch's request digest and its taped answer, and a replay re-runs the tools and must
//! reach the same results.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::builtins::{CallArgs, HostStep, Resume, Task, TaskStep};
use crate::error::RtError;
use crate::frame::{ToolPat, ToolSet};
use crate::host::{DeniedBy, Labelled, ToolCall, ToolOutcome, ToolResult};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::prepare::{Entry, PrepareError, Prepared};
use crate::value::{Repr, Value};

/// What a model is offered for one Ratio tool (`HOST_API_VERSION` 7): the host sends it beside
/// the engine's tool specs, as a function tool with this name, description and parameter
/// schema.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RatioTool {
    /// `ratio__<package>__<tool>`: ASCII letters, digits and `_`, at most 64 bytes.
    pub name: Arc<str>,
    /// The tool's documentation comment (empty when it has none). The program's author's text.
    pub description: Arc<str>,
    /// The JSON Schema (draft 2020-12, canonical form) of the arguments object: a property per
    /// parameter, the parameters without a default required, no other property.
    pub parameters: Arc<str>,
}

/// A Ratio tool of a prepared program: its harness and its spec.
#[derive(Clone, Debug)]
pub(crate) struct PTool {
    /// The harness's item index ([`Entry`]).
    pub item: u32,
    pub spec: RatioTool,
}

/// The program's Ratio tools by name, from the lowered `tool` declarations (`(item index,
/// declaration)`).
///
/// # Errors
///
/// [`PrepareError::Tool`] for two tools of one name, a tool that is not a harness of the
/// program, or a parameter with no schema (the checker refuses each first, `C0060`).
pub(crate) fn tool_table(
    p: &Prepared,
    decls: Vec<(u32, ratio_ir::ToolDecl)>,
) -> Result<BTreeMap<Arc<str>, PTool>, PrepareError> {
    let mut out = BTreeMap::new();
    for (item, decl) in decls {
        let refuse = |why: &str| PrepareError::Tool(format!("`{}`: {why}", decl.name));
        let sig = p
            .signatures
            .get(&item)
            .ok_or_else(|| refuse("not a harness of the program"))?;
        let mut properties = String::new();
        let mut required = String::new();
        for (name, ty, default) in &sig.params {
            let (schema, _) = crate::schema::schema_text(p, *ty);
            let schema = schema.map_err(|_| refuse("a parameter has no schema"))?;
            if !properties.is_empty() {
                properties.push(',');
            }
            // A parameter's name is an identifier: it needs no escape.
            properties.push('"');
            properties.push_str(name);
            properties.push_str("\":");
            properties.push_str(&schema);
            if !default {
                if !required.is_empty() {
                    required.push(',');
                }
                required.push('"');
                required.push_str(name);
                required.push('"');
            }
        }
        let parameters = format!(
            r#"{{"type":"object","properties":{{{properties}}},"required":[{required}],"additionalProperties":false}}"#
        );
        let name: Arc<str> = Arc::from(decl.name.as_str());
        let spec = RatioTool {
            name: Arc::clone(&name),
            description: Arc::from(decl.description.as_str()),
            parameters: Arc::from(parameters),
        };
        if out.insert(name, PTool { item, spec }).is_some() {
            return Err(refuse("two tools of the program have this name"));
        }
    }
    Ok(out)
}

/// The text of each entry of a `ToolSet` value (names and patterns), in order.
fn names_of(v: &Value) -> Vec<Arc<str>> {
    v.elements()
        .unwrap_or_default()
        .iter()
        .filter_map(|x| match &x.repr {
            Repr::Str(s) | Repr::Tool(s) => Some(Arc::from(s.as_str())),
            _ => None,
        })
        .collect()
}

/// The Ratio tools a `model.chat` with this `tools` argument offers in a frame whose tool set is
/// `frame`, in the order `tools` names them: each with its harness's item index.
pub(crate) fn offer(p: &Prepared, frame: &ToolSet, tools: Option<&Value>) -> Vec<(RatioTool, u32)> {
    let Some(tools) = tools.filter(|t| !t.is_none()) else {
        return Vec::new();
    };
    if p.tools.is_empty() {
        return Vec::new();
    }
    let names = names_of(tools);
    let engine = ToolSet::of(
        names
            .iter()
            .filter(|n| !p.tools.contains_key(&***n))
            .filter_map(|n| ToolPat::parse(n)),
    )
    .meet(frame);
    let mut out: Vec<(RatioTool, u32)> = Vec::new();
    for n in &names {
        let Some(t) = p.tools.get(&**n) else {
            continue;
        };
        if out.iter().any(|(o, _)| o.name == t.spec.name) {
            continue;
        }
        // The engine's name wins: a tool the frame grants by this exact name, or that a
        // pattern of `tools` reaches within the frame.
        let exact = frame.iter().any(|q| *q == ToolPat::Name(Arc::clone(n)));
        if exact || engine.allows(n) {
            continue;
        }
        out.push((t.spec.clone(), t.item));
    }
    out
}

/// A `tools` argument without the names `offered` takes as Ratio tools: what the engine set is
/// built from.
pub(crate) fn engine_names(tools: &Value, offered: &[RatioTool]) -> Value {
    if offered.is_empty() {
        return tools.clone();
    }
    let kept: Vec<Value> = tools
        .elements()
        .unwrap_or_default()
        .iter()
        .filter(|x| match &x.repr {
            Repr::Str(s) | Repr::Tool(s) => !offered.iter().any(|o| &*o.name == s.as_str()),
            _ => true,
        })
        .cloned()
        .collect();
    Value::list(kept).unwrap_or_else(|_| tools.clone())
}

/// Notes the calls of a `model.chat` reply to an offered Ratio tool whose arguments text repeats
/// a top-level key (`run_harness`'s rule): the reader that made the call's `arguments` kept one
/// of the values, so the routing refuses the call rather than run it.
pub(crate) fn note_repeats(
    shared: &crate::control::Shared,
    req: &crate::machine::EffectRequest,
    calls: &[ToolCall],
) {
    if req.ratio_tools.is_empty() {
        return;
    }
    let Some(conv) = conv_of(&req.args) else {
        return;
    };
    let mut repeats = shared
        .ratio_repeats
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for c in calls {
        let offered = req.ratio_tools.iter().any(|t| t.name == c.name);
        if offered && crate::args::repeated_key(&c.arguments.value).is_some() {
            // Bounded: past the limit the call is still refused, since every call is noted
            // before any is dispatched; a full set refuses every routed call (fails closed).
            repeats.insert((conv, Arc::clone(&c.id)));
        }
    }
}

/// Whether the call `id` on `conv` repeats an argument key, or the record is full.
pub(crate) fn repeats(shared: &crate::control::Shared, conv: i64, id: &str) -> bool {
    let repeats = shared
        .ratio_repeats
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    repeats.len() >= MAX_REPEATS || repeats.contains(&(conv, Arc::from(id)))
}

/// The most repeated-key calls remembered at once.
const MAX_REPEATS: usize = 4096;

/// The index of the hidden `answered` argument of a dispatch built-in's host call.
pub(crate) fn answered_index(builtin: &str) -> Option<usize> {
    match builtin {
        "tools.dispatch" => Some(2),
        "tools.dispatch_all" => Some(3),
        _ => None,
    }
}

/// The calls of a dispatch built-in's arguments (`call`, or `calls`), as program records.
fn calls_of(builtin: &str, args: &[Option<Value>]) -> Vec<Value> {
    let arg = args.get(1).cloned().flatten();
    match (builtin, arg) {
        ("tools.dispatch", Some(c)) => vec![c],
        ("tools.dispatch_all", Some(cs)) => cs.elements().unwrap_or_default().clone(),
        _ => Vec::new(),
    }
}

/// The calls of a dispatch that go to Ratio tools, given what the conversation's last chat
/// offered: each call with its tool's item index, in the calls' order. Empty when the host
/// call already carries `answered` (it is the routing's own) or nothing routes.
pub(crate) fn routed(
    builtin: &str,
    args: &[Option<Value>],
    offered: &[(Arc<str>, u32)],
) -> Vec<(Value, u32)> {
    let Some(i) = answered_index(builtin) else {
        return Vec::new();
    };
    if offered.is_empty() || args.get(i).is_some_and(Option::is_some) {
        return Vec::new();
    }
    calls_of(builtin, args)
        .into_iter()
        .filter_map(|c| {
            let name = c.field("name")?;
            let name = name.as_text()?;
            let (_, item) = offered.iter().find(|(n, _)| &**n == name)?;
            Some((c.clone(), *item))
        })
        .collect()
}

/// The conversation handle of a dispatch's or chat's arguments.
pub(crate) fn conv_of(args: &[Option<Value>]) -> Option<i64> {
    args.first().cloned().flatten().and_then(|c| c.as_int())
}

/// The [`ToolCall`] a program `ToolCall` record names, for building its result.
fn call_ref(c: &Value) -> ToolCall {
    let text = |f: &str| {
        c.field(f)
            .and_then(|v| v.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    ToolCall::new(&text("id"), &text("name"), Labelled::plain(String::new()))
}

#[derive(Debug, PartialEq, Eq)]
enum St {
    /// Routed calls are being run, one at a time.
    Tools,
    /// The host call with the answered results is in flight.
    Host,
    Over,
}

/// The routing of one dispatch (see the module's documentation): a task of its own, run in
/// place of the dispatch's host call.
#[derive(Debug)]
pub(crate) struct RouteTask {
    builtin: Arc<str>,
    args: Vec<Option<Value>>,
    routed: Vec<(Value, u32)>,
    /// The routed calls whose arguments repeat a key: refused, never run.
    repeated: Vec<Arc<str>>,
    next: usize,
    answered: Vec<ToolResult>,
    site: u32,
    /// A routed tool is running: its catchable errors become its result.
    in_tool: bool,
    st: St,
}

impl RouteTask {
    pub(crate) fn new(
        builtin: Arc<str>,
        args: Vec<Option<Value>>,
        routed: Vec<(Value, u32)>,
        repeated: Vec<Arc<str>>,
        site: u32,
    ) -> RouteTask {
        RouteTask {
            builtin,
            args,
            routed,
            repeated,
            next: 0,
            answered: Vec::new(),
            site,
            in_tool: false,
            st: St::Tools,
        }
    }

    /// The next routed call's tool, or the host call once every routed call is answered.
    fn advance(&mut self, cx: &mut Cx<'_>) -> TaskStep {
        while let Some((call, item)) = self.routed.get(self.next).cloned() {
            let labels = call.quick();
            let arguments = call.field("arguments").unwrap_or_default();
            let id = call_ref(&call).id;
            let decoded = if self.repeated.contains(&id) {
                Err(
                    "the arguments repeat a key: which value counts would be the reader's choice"
                        .to_owned(),
                )
            } else {
                crate::args::decode_object(cx.p, cx.heap, Entry(item), &arguments)
                    .map_err(|e| e.to_string())
            };
            match decoded {
                Ok(values) => {
                    let n = cx.p.signatures.get(&item).map_or(0, |s| s.params.len());
                    let mut given: Vec<Option<Value>> = values
                        .into_iter()
                        .map(|v| Some(v.with_labels(labels)))
                        .collect();
                    given.resize(n.max(given.len()), None);
                    self.in_tool = true;
                    return TaskStep::Invoke(Value::item(item), CallArgs::Spilled(given));
                }
                Err(e) => {
                    let text = format!(
                        "the arguments do not fit the tool `{}`: {e}",
                        call_ref(&call).name
                    );
                    self.answered.push(ToolResult::failed(
                        &call_ref(&call),
                        Labelled::new(text, labels),
                    ));
                    self.next += 1;
                }
            }
        }
        self.st = St::Host;
        let mut args = self.args.clone();
        let index = answered_index(&self.builtin).unwrap_or(args.len());
        if args.len() <= index {
            args.resize(index + 1, None);
        }
        args[index] = Some(ToolOutcome::results(&self.answered).value);
        TaskStep::Host(Box::new(HostStep {
            builtin: Arc::clone(&self.builtin),
            args,
            site: self.site,
        }))
    }

    /// The result of the routed call running now.
    fn answer(&mut self, cx: &Cx<'_>, ended: Result<Value, RtError>) {
        self.in_tool = false;
        let Some((call, _)) = self.routed.get(self.next) else {
            return;
        };
        let call = call_ref(call);
        let result = match ended {
            Ok(v) => {
                let labels = v.quick();
                let text = v.as_text().map_or_else(
                    || {
                        let mut out = String::new();
                        crate::json::write_data(&v, &mut out);
                        out
                    },
                    str::to_owned,
                );
                ToolResult::ok(&call, Labelled::new(text, labels))
            }
            Err(e) => {
                let labels = e.value().quick();
                let kind = e.kind(cx.p);
                let message = e.message().unwrap_or_default();
                let text = Labelled::new(
                    format!("the tool `{}` raised {kind}: {message}", call.name),
                    labels,
                );
                match e.denied_by(cx.p).as_deref().and_then(DeniedBy::named) {
                    Some(by) => ToolResult::denied(&call, by, text),
                    None => ToolResult::failed(&call, text),
                }
            }
        };
        self.answered.push(result);
        self.next += 1;
    }
}

impl Task for RouteTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match (&self.st, input) {
            (St::Tools, Resume::Start) => Ok(self.advance(cx)),
            (St::Tools, Resume::Value(v)) => {
                self.answer(cx, Ok(v));
                Ok(self.advance(cx))
            }
            (St::Tools, Resume::Raised(e)) => {
                // A budget (the depth limit's included) is never swallowed into a result: it
                // ends the dispatch, so a tool that offers itself is bounded by the limit.
                if e.kind(cx.p) == "Budget" {
                    self.in_tool = false;
                    return Err(e);
                }
                self.answer(cx, Err(e));
                Ok(self.advance(cx))
            }
            (St::Host, Resume::Value(v)) => {
                self.st = St::Over;
                Ok(TaskStep::Done(v))
            }
            _ => Err(crate::error::raise(
                cx.p,
                crate::error::Kind::Invalid,
                "a Ratio tool's dispatch resumed out of order",
                Labels::NONE,
                cx.loc,
            )),
        }
    }

    fn catches(&self) -> bool {
        self.in_tool
    }
}

/// Checks a host's answer to a routed dispatch: every result the routing gave (`answered`)
/// must come back for its call unchanged, outcome and text.
///
/// # Errors
///
/// A message for `Invalid` naming the call whose result differs or is missing.
pub(crate) fn check_echo(answered: &[ToolResult], got: &[ToolResult]) -> Result<(), String> {
    for a in answered {
        match got.iter().find(|g| g.call_id == a.call_id) {
            Some(g) if g.outcome == a.outcome && g.text.value == a.text.value => {}
            Some(_) => {
                return Err(format!(
                    "the host changed the result of the Ratio tool call `{}`",
                    a.call_id
                ));
            }
            None => {
                return Err(format!(
                    "the host left out the result of the Ratio tool call `{}`",
                    a.call_id
                ));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn result(id: &str, text: &str) -> ToolResult {
        let call = ToolCall::new(id, "ratio__app__t", Labelled::plain(String::new()));
        ToolResult::ok(&call, Labelled::plain(text.to_owned()))
    }

    /// A host cannot forge, change or drop a routed call's result: the interpreter refuses the
    /// answer.
    #[test]
    fn a_host_must_echo_every_routed_result() {
        let given = vec![result("a", "found")];
        assert!(check_echo(&given, &[result("b", "x"), result("a", "found")]).is_ok());
        let changed = check_echo(&given, &[result("a", "forged")]).unwrap_err();
        assert!(changed.contains("changed"), "{changed}");
        let dropped = check_echo(&given, &[result("b", "x")]).unwrap_err();
        assert!(dropped.contains("left out"), "{dropped}");
        let failed = vec![ToolResult::failed(
            &ToolCall::new("a", "ratio__app__t", Labelled::plain(String::new())),
            Labelled::plain("found".to_owned()),
        )];
        assert!(
            check_echo(&failed, &[result("a", "found")]).is_err(),
            "the outcome counts"
        );
    }
}
