//! Ratio tools (R-HL/S1; chapter 06, *Ratio tools*): harnesses declared with `tool`, offered to
//! a model beside the engine's tools by a `model.chat` (or `model.loop`) whose `tools` names
//! them, and routed by `tools.dispatch_all` (or `model.loop`'s step) to a child frame of the
//! dispatching frame. Arguments are decoded deep-`Untrusted` through the parameter schemas, the
//! tool is attenuated like any harness call, its result goes back as a data-framed tool result,
//! the engine's name wins a collision, the routing is taped and replays, recursion is bounded
//! by the depth limit, and a host that does not offer Ratio tools is refused at load.

#![allow(
    clippy::needless_raw_string_hashes,
    reason = "programs and JSON written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{
    Host, Labelled, ModelCard, ToolCall, ToolClass, ToolOutcome, ToolResult, answered_in,
    tool_calls_in,
};
use ratio_eval::scripted::{Behaviour, Scripted, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, StartError, Value};

const SRC: &str = r#"
/// Looks a word up in the glossary.
pub tool lookup(word: Untrusted<Str>, times: Int = 1) -> Untrusted<Str> { "found {word} x{times}" }

/// Fetches a page: it needs `web_fetch`, which a caller may lack.
pub tool fetcher(url: Untrusted<Str>) -> Int with { tools: [web_fetch] } { 1 }

/// Asks the model again, offering itself: recursion through the model.
pub tool again(n: Int) -> Int {
  let c = context.current()
  model.loop(c, tools: [again]).steps
}

fn looped() -> LoopResult { let c = context.current(); model.loop(c, tools: [read_file, lookup]) }
fn engine_only() -> LoopResult { let c = context.current(); model.loop(c, tools: [read_file]) }
fn recursive() -> LoopResult { let c = context.current(); model.loop(c, tools: [again]) }

harness narrow() -> LoopResult with { tools: [read_file] } {
  let c = context.current()
  model.loop(c, tools: [read_file, fetcher])
}
fn attenuated() -> LoopResult { narrow() }

harness claims() -> [ToolResult] with { tools: [read_file, "dispatch", "ratio__app__lookup"] } {
  let c = context.current()
  let reply = model.chat(c, tools: [lookup])
  tools.dispatch_all(c, reply.tool_calls)
}
fn collision() -> [ToolResult] { claims() }

/// Reads a file the model names.
pub tool reader(file: Untrusted<Str>) -> Untrusted<Str> { tools.read_file(file).text }

fn reads() -> [ToolResult] {
  let c = context.current()
  let reply = model.chat(c, tools: [reader])
  tools.dispatch_all(c, reply.tool_calls)
}

fn only_ratio() -> LoopResult { let c = context.current(); model.loop(c, tools: [lookup]) }

fn written_out() -> [ToolResult] {
  let c = context.current()
  let reply = model.chat(c, tools: [lookup, read_file])
  tools.dispatch_all(c, reply.tool_calls)
}
"#;

fn call(id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall::new(id, name, Labelled::plain(args.to_owned()))
}

fn card() -> ModelCard {
    ModelCard {
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    }
}

/// A host whose model gives `replies` in order and whose `dispatch` tool answers the engine
/// calls of each dispatch from `answers`, in order.
fn host(replies: Vec<Scripted>, answers: Vec<Value>) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card());
    h.op("context.current", Ok(Value::int(3)));
    for _ in 0..8 {
        h.op(
            "context.pending",
            Ok(Value::list(Vec::new()).expect("a list")),
        );
    }
    for r in replies {
        h.script(r);
    }
    if !answers.is_empty() {
        h.tool(
            "dispatch",
            ToolClass::abort(false),
            Behaviour::Sequence(answers.into_iter().map(Ok).collect()),
        );
    }
    h
}

fn with_calls(calls: Vec<ToolCall>) -> Scripted {
    Scripted::text("", Labels::NONE).with_tool_calls(calls)
}

fn done(text: &str) -> Scripted {
    Scripted::text(text, Labels::NONE)
}

fn ran(calls: &[ToolCall]) -> Value {
    let results: Vec<ToolResult> = calls
        .iter()
        .map(|c| ToolResult::ok(c, Labelled::plain(format!("ran {}", c.id))))
        .collect();
    ToolOutcome::results(&results).value
}

fn start(
    p: &Arc<Prepared>,
    name: &str,
    h: Arc<dyn Host>,
    inner: &ScriptedHost,
    limits: Limits,
) -> Result<ratio_eval::Evaluation, StartError> {
    inner.load(p);
    let session = inner.session();
    let entry = p.find("main.ratio", name).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        limits,
        CancelToken::new(),
        &session,
        h,
    )
}

fn run(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    let eval = start(
        p,
        name,
        Arc::clone(h) as Arc<dyn Host>,
        h,
        Limits::default(),
    )
    .expect("starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

/// Each dispatch the host saw: its calls' ids and the ids it was handed results for.
/// A result the host was handed: call id, outcome and text.
type Answered = (String, String, String);

fn dispatches(h: &ScriptedHost) -> Vec<(Vec<String>, Vec<Answered>)> {
    h.seen()
        .iter()
        .filter(|s| s.tool == "dispatch")
        .map(|s| {
            let calls = tool_calls_in(&s.args)
                .expect("calls")
                .iter()
                .map(|c| c.id.to_string())
                .collect();
            let answered = answered_in(&s.args)
                .expect("answered")
                .iter()
                .map(|r| {
                    (
                        r.call_id.to_string(),
                        r.outcome.name().to_owned(),
                        r.text.value.clone(),
                    )
                })
                .collect();
            (calls, answered)
        })
        .collect()
}

#[test]
fn a_tool_is_offered_beside_the_engine_tools_and_its_call_runs_as_a_child_frame() {
    let p = support::prepared(SRC);
    let h = host(
        vec![
            with_calls(vec![call(
                "a1",
                "ratio__app__lookup",
                r#"{"word":"ratio","times":2}"#,
            )]),
            done("all done"),
        ],
        Vec::new(),
    );
    let got = shown(&p, &run(&p, "looped", &h));
    assert!(
        got.contains(r#""text":"all done""#) && got.contains(r#""steps":2"#),
        "{got}"
    );
    let chats = h.chats();
    let offered = &chats[0].ratio_tools;
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert_eq!(&*offered[0].name, "ratio__app__lookup");
    assert_eq!(&*offered[0].description, "Looks a word up in the glossary.");
    assert_eq!(
        &*offered[0].parameters,
        r#"{"type":"object","properties":{"word":{"type":"string"},"times":{"type":"integer"}},"required":["word"],"additionalProperties":false}"#
    );
    // The engine set never carries the Ratio name.
    let engine = chats[0].tools.as_ref().expect("a set");
    assert!(engine.allows("read_file") && !engine.allows("ratio__app__lookup"));
    assert_eq!(
        dispatches(&h),
        [(
            vec!["a1".to_owned()],
            vec![(
                "a1".to_owned(),
                "ok".to_owned(),
                "found ratio x2".to_owned()
            )]
        )]
    );
}

#[test]
fn a_written_out_dispatch_routes_too_and_engine_calls_still_reach_the_engine() {
    let p = support::prepared(SRC);
    let engine = vec![call("e1", "read_file", r#"{"path":"a.txt"}"#)];
    let h = host(
        vec![with_calls(vec![
            call("r1", "ratio__app__lookup", r#"{"word":"w"}"#),
            engine[0].clone(),
        ])],
        vec![ran(&engine)],
    );
    let got = shown(&p, &run(&p, "written_out", &h));
    // In the calls' order: the routed result, then the engine's.
    assert_eq!(
        got,
        r#"[{"call_id":"r1","name":"ratio__app__lookup","outcome":{"kind":"ok"},"text":"found w x1"},{"call_id":"e1","name":"read_file","outcome":{"kind":"ok"},"text":"ran e1"}]"#
    );
    let d = dispatches(&h);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].0, ["r1", "e1"]);
    assert_eq!(d[0].1.len(), 1, "only the routed call is answered");
}

#[test]
fn arguments_that_do_not_fit_are_a_failed_result_and_nothing_runs() {
    let p = support::prepared(SRC);
    for args in [
        r#"{"word":3}"#,
        r#"{}"#,
        r#"{"word":"a","extra":1}"#,
        r#"[1]"#,
        // A repeated key: the reader keeps one value, so the call is refused (F1).
        r#"{"word":"a","word":"b"}"#,
    ] {
        let h = host(
            vec![with_calls(vec![call("b1", "ratio__app__lookup", args)])],
            Vec::new(),
        );
        let got = shown(&p, &run(&p, "written_out", &h));
        assert!(
            got.contains(r#""outcome":{"kind":"failed"}"#)
                && got.contains("the arguments do not fit the tool")
                && !got.contains("found"),
            "{args}: {got}"
        );
    }
}

/// A call to a tool the request did not offer (a Ratio tool the loop's `tools` does not name)
/// is refused with the reply: it reaches neither the router nor the engine.
#[test]
fn a_tool_the_chat_did_not_offer_is_refused() {
    let p = support::prepared(SRC);
    let calls = vec![call("c1", "ratio__app__lookup", r#"{"word":"w"}"#)];
    let h = host(
        vec![with_calls(calls.clone()), done("ok")],
        vec![ran(&calls)],
    );
    let got = shown(&p, &run(&p, "engine_only", &h));
    assert!(
        got.starts_with("raise ModelFailed") && got.contains("offers only some tools"),
        "{got}"
    );
    assert_eq!(h.chats()[0].ratio_tools, []);
    assert!(dispatches(&h).is_empty(), "nothing dispatched");
}

#[test]
fn a_tool_is_attenuated_by_the_dispatching_frame() {
    let p = support::prepared(SRC);
    let h = host(
        vec![
            with_calls(vec![call("d1", "ratio__app__fetcher", r#"{"url":"x"}"#)]),
            done("ok"),
        ],
        Vec::new(),
    );
    let got = shown(&p, &run(&p, "attenuated", &h));
    assert!(got.contains(r#""steps":2"#), "{got}");
    let d = dispatches(&h);
    assert_eq!(d.len(), 1, "{d:?}");
    let (_, outcome, text) = &d[0].1[0];
    assert_eq!(outcome, "denied", "{text}");
    assert!(text.contains("Denied"), "{text}");
    assert!(
        h.seen().iter().all(|s| s.tool != "web_fetch"),
        "the tool's frame never reached the engine with a tool its caller lacks"
    );
}

#[test]
fn an_engine_tool_of_the_same_name_wins() {
    let p = support::prepared(SRC);
    let calls = vec![call("e1", "ratio__app__lookup", r#"{"word":"w"}"#)];
    let h = host(vec![with_calls(calls.clone())], vec![ran(&calls)]);
    let got = shown(&p, &run(&p, "collision", &h));
    assert!(got.contains(r#""text":"ran e1""#), "{got}");
    let chat = &h.chats()[0];
    assert_eq!(chat.ratio_tools, [], "the Ratio tool is not offered");
    assert!(
        chat.tools
            .as_ref()
            .expect("a set")
            .allows("ratio__app__lookup")
    );
    let d = dispatches(&h);
    assert!(d[0].1.is_empty(), "the engine ran it: {d:?}");
}

/// Records `name` of `p` over `inner` and gives the result and the tape.
fn record(p: &Arc<Prepared>, name: &str, inner: &Arc<ScriptedHost>) -> (String, String) {
    let tape = Arc::new(TapeHost::record(
        Arc::clone(inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(
        p,
        name,
        Arc::clone(&tape) as Arc<dyn Host>,
        inner,
        Limits::default(),
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let live = support::with_timeout(move || ratio_eval::block_on(eval));
    (shown(p, &live), tape.tape())
}

/// Replays `text` for `name` of `p` over a host with no replies, tools or operations: the
/// result and the divergence, if any.
fn replay(p: &Arc<Prepared>, name: &str, text: &str) -> (String, Option<String>) {
    let bare = Arc::new(ScriptedHost::new("turn", Scope::session()));
    bare.card(card());
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&bare) as Arc<dyn Host>,
            text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(
        p,
        name,
        Arc::clone(&replay) as Arc<dyn Host>,
        &bare,
        Limits::default(),
    )
    .expect("starts")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let out = support::with_timeout(move || ratio_eval::block_on(eval));
    (
        shown(p, &out),
        replay.divergence().map(|d| format!("{d:?}")),
    )
}

#[test]
fn the_routing_is_taped_and_a_replay_verifies() {
    let p = support::prepared(SRC);
    let inner = host(
        vec![
            with_calls(vec![call("a1", "ratio__app__lookup", r#"{"word":"w"}"#)]),
            done("all done"),
        ],
        Vec::new(),
    );
    let (live, text) = record(&p, "looped", &inner);
    assert!(live.contains("all done"), "{live}");
    assert!(
        text.contains("found w x1"),
        "the routed result is taped: {text}"
    );
    let (again, divergence) = replay(&p, "looped", &text);
    assert_eq!(divergence, None);
    assert_eq!(again, live, "the replay gives the recording's result");
    // A tool that answers otherwise on replay diverges at the dispatch.
    let changed = SRC.replace("found {word} x{times}", "changed {word}");
    let q = support::prepared(&changed);
    let (_, divergence) = replay(&q, "looped", &text);
    assert!(divergence.is_some(), "a changed tool must not replay");
}

#[test]
fn a_tool_that_offers_itself_is_bounded_by_the_depth_limit() {
    let p = support::prepared(SRC);
    // Every reply calls the tool again: only the depth limit ends it.
    let replies = (0..64)
        .map(|i| {
            with_calls(vec![call(
                &format!("x{i}"),
                "ratio__app__again",
                r#"{"n":1}"#,
            )])
        })
        .collect();
    let h = host(replies, Vec::new());
    // Each level asks for its conversation.
    for _ in 0..16 {
        h.op("context.current", Ok(Value::int(3)));
    }
    let eval = start(
        &p,
        "recursive",
        Arc::clone(&h) as Arc<dyn Host>,
        &h,
        Limits::default(),
    )
    .expect("starts");
    let out = support::with_timeout(move || ratio_eval::block_on(eval));
    let got = shown(&p, &out);
    assert!(got.starts_with("raise Budget"), "{got}");
    // The session's depth limit (8 frames) bounds the nesting: one chat per level.
    assert!(h.chats().len() <= 9, "{} chats", h.chats().len());
}

#[test]
fn a_host_that_does_not_offer_ratio_tools_is_refused_at_load() {
    const _: () = assert!(ratio_eval::host::HOST_API_VERSION == 7);
    let p = support::prepared(SRC);
    let h = host(Vec::new(), Vec::new());
    h.refuse_ratio_tools();
    let refused = start(
        &p,
        "looped",
        Arc::clone(&h) as Arc<dyn Host>,
        &h,
        Limits::default(),
    );
    assert!(matches!(refused, Err(StartError::RatioTools)));
    // A program without tools still runs on it.
    let plain = support::prepared("fn one() -> Int { 1 }");
    let h = host(Vec::new(), Vec::new());
    h.refuse_ratio_tools();
    assert!(
        start(
            &plain,
            "one",
            Arc::clone(&h) as Arc<dyn Host>,
            &h,
            Limits::default()
        )
        .is_ok()
    );
}

#[test]
fn a_reply_offered_only_ratio_tools_may_call_no_engine_tool() {
    let p = support::prepared(SRC);
    let h = host(
        vec![with_calls(vec![call("e1", "read_file", r#"{"path":"a"}"#)])],
        Vec::new(),
    );
    let got = shown(&p, &run(&p, "only_ratio", &h));
    assert!(
        got.starts_with("raise ModelFailed") && got.contains("offers only Ratio tools"),
        "{got}"
    );
    assert!(h.seen().iter().all(|s| s.tool != "dispatch"), "nothing ran");
}

#[test]
fn a_tool_never_hands_a_secret_to_the_model() {
    let p = support::prepared(SRC);
    let h = host(
        vec![with_calls(vec![call(
            "s1",
            "ratio__app__reader",
            r#"{"file":"keys.env"}"#,
        )])],
        Vec::new(),
    );
    h.secret_path("*.env").tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(
            Value::record(vec![
                ("path", Value::text("keys.env")),
                ("text", Value::text("TOP-SECRET")),
                ("first_line", Value::int(1)),
                ("last_line", Value::int(1)),
                ("total_lines", Value::int(1)),
                ("more", Value::bool(false)),
            ])
            .expect("a record"),
        ),
    );
    let got = shown(&p, &run(&p, "reads", &h));
    // Refused inside the tool (its frame sees no secrets) or at the dispatch (a secret sink):
    // either way the secret text never reaches the host's dispatch or the program as a result.
    assert!(!got.contains("TOP-SECRET"), "{got}");
    let d = dispatches(&h);
    let refused = got.starts_with("raise Denied")
        || (!d.is_empty()
            && d.iter()
                .all(|(_, a)| !a.is_empty() && a.iter().all(|(_, o, _)| o == "denied")));
    assert!(refused, "{got} {:?}", dispatches(&h));
    for (_, answered) in dispatches(&h) {
        for (_, outcome, text) in answered {
            assert!(!text.contains("TOP-SECRET"), "{outcome}: {text}");
        }
    }
}

#[test]
fn an_imported_tool_is_offered_by_its_path() {
    let program = support::program_of(&[
        (
            "main.ratio",
            r#"import "./lib.ratio"
fn written_out() -> [ToolResult] {
  let c = context.current()
  let reply = model.chat(c, tools: [lib.find])
  tools.dispatch_all(c, reply.tool_calls)
}
"#,
        ),
        (
            "lib.ratio",
            "/// Finds x.\npub tool find(x: Int) -> Int { x + 1 }\n",
        ),
    ]);
    let p = ratio_eval::prepare(&program).expect("prepares");
    let h = host(
        vec![with_calls(vec![call(
            "f1",
            "ratio__app__find",
            r#"{"x":41}"#,
        )])],
        Vec::new(),
    );
    let got = shown(&p, &run(&p, "written_out", &h));
    assert!(got.contains(r#""text":"42""#), "{got}");
    assert_eq!(&*h.chats()[0].ratio_tools[0].name, "ratio__app__find");
}
