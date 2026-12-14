//! `model.loop` (R-LOOP): the tool-using agent loop over the `HOST_API_VERSION` 5 seams. Each
//! step is a `model.chat` and, when the reply has tool calls, a `tools.dispatch_all` of them, at
//! the loop's call site; the loop ends on a reply without calls (`done`), after `max_steps`
//! model calls (`max_steps`), or when `until` holds after a step (`until`). It is taped as those
//! calls and replays from the tape alone. Also: a host builds the program's enum values
//! (`Prepared::enum_value`), so `context.pending` and the enum fields of engine reads can be
//! answered.

#![allow(
    clippy::needless_raw_string_hashes,
    reason = "programs and JSON written as raw strings"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{
    Host, Labelled, ModelCard, ToolCall, ToolClass, ToolOutcome, ToolResult, tool_calls_in,
};
use ratio_eval::scripted::{Behaviour, Scripted, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const SRC: &str = r#"
fn looped() -> LoopResult { let c = context.current(); model.loop(c) }
fn capped() -> LoopResult { let c = context.current(); model.loop(c, max_steps: 2) }
fn zero() -> LoopResult { let c = context.current(); model.loop(c, max_steps: 0) }
fn until_called() -> LoopResult {
  let c = context.current()
  model.loop(c, until: |r| not r.tool_calls.is_empty())
}
fn offered() -> LoopResult { let c = context.current(); model.loop(c, tools: [read_file]) }
fn stopped_by_steps() -> Bool { let c = context.current(); model.loop(c, max_steps: 1).stopped is max_steps }
fn pending() -> [Pending] { let c = context.current(); context.pending(c) }
fn steering() -> Bool { let c = context.current(); context.pending(c).any(|p| p.kind is steering) }
fn mode_is_auto() -> Bool { meta_mode() is auto }
fn meta_mode() -> PermissionMode { session.info().mode }
"#;

fn call(id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall::new(id, name, Labelled::plain(args.to_owned()))
}

fn plain(text: &str) -> Labelled<String> {
    Labelled::plain(text.to_owned())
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

/// A host whose model gives `replies` in order and whose `dispatch` tool answers each
/// `tools.dispatch_all` from `answers`, in order.
fn host(replies: Vec<Scripted>, answers: Vec<Value>) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card());
    h.op("context.current", Ok(Value::int(3)));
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

fn with_calls(text: &str, calls: Vec<ToolCall>) -> Scripted {
    Scripted::text(text, Labels::NONE).with_tool_calls(calls)
}

/// The typed answer of a `dispatch_all` of `calls`: each ran and answered `ok`.
fn ran(calls: &[ToolCall]) -> Value {
    let results: Vec<ToolResult> = calls
        .iter()
        .map(|c| ToolResult::ok(c, plain(&format!("ran {}", c.id))))
        .collect();
    ToolOutcome::results(&results).value
}

fn start(
    p: &Arc<Prepared>,
    name: &str,
    h: Arc<dyn Host>,
    inner: &ScriptedHost,
) -> ratio_eval::Evaluation {
    inner.load(p);
    let session = inner.session();
    let entry = p.find("main.ratio", name).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        h,
    )
    .expect("starts")
}

fn run(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    let eval = start(p, name, Arc::clone(h) as Arc<dyn Host>, h);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

/// The ids of the calls each `tools.dispatch_all` the host saw carried, in order.
fn dispatched(h: &ScriptedHost) -> Vec<Vec<String>> {
    h.seen()
        .iter()
        .filter_map(|s| tool_calls_in(&s.args).ok())
        .map(|cs| cs.iter().map(|c| c.id.to_string()).collect())
        .collect()
}

#[test]
fn the_loop_dispatches_each_steps_calls_and_ends_on_a_reply_without_calls() {
    let p = support::prepared(SRC);
    let first = vec![
        call("a1", "read_file", r#"{"path":"a.txt"}"#),
        call("a2", "grep", r#"{"pattern":"x"}"#),
    ];
    let second = vec![call("b1", "run_command", r#"{"command":"ls"}"#)];
    let h = host(
        vec![
            with_calls("", first.clone()),
            with_calls("", second.clone()),
            Scripted::text("all done", Labels::NONE),
        ],
        vec![ran(&first), ran(&second)],
    );
    let got = shown(&p, &run(&p, "looped", &h));
    assert!(
        got.contains(r#""text":"all done""#)
            && got.contains(r#""steps":3"#)
            && got.contains(r#""stopped":"done""#)
            && got.contains(r#""finish":"stop""#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 3, "one model call per step");
    assert_eq!(
        dispatched(&h),
        [
            vec!["a1".to_owned(), "a2".to_owned()],
            vec!["b1".to_owned()]
        ],
        "each step's calls, in the model's order"
    );
    assert_eq!(h.unconsumed_replies(), 0);
}

#[test]
fn the_loop_stops_at_max_steps_with_the_last_steps_calls_answered() {
    let p = support::prepared(SRC);
    let c1 = vec![call("c1", "read_file", "{}")];
    let c2 = vec![call("c2", "read_file", "{}")];
    let c3 = vec![call("c3", "read_file", "{}")];
    let h = host(
        vec![
            with_calls("one", c1.clone()),
            with_calls("two", c2.clone()),
            with_calls("three", c3),
        ],
        vec![ran(&c1), ran(&c2)],
    );
    let got = shown(&p, &run(&p, "capped", &h));
    assert!(
        got.contains(r#""steps":2"#)
            && got.contains(r#""stopped":"max_steps""#)
            && got.contains(r#""text":"two""#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 2, "no model call past max_steps");
    // The last step's calls were dispatched: the conversation has no unanswered calls.
    assert_eq!(dispatched(&h).len(), 2);
    let h = host(vec![with_calls("", c1.clone())], vec![ran(&c1)]);
    assert_eq!(shown(&p, &run(&p, "stopped_by_steps", &h)), "true");
}

#[test]
fn until_is_asked_after_each_step_that_ran_tools() {
    let p = support::prepared(SRC);
    let c1 = vec![call("u1", "read_file", "{}")];
    let h = host(
        vec![
            with_calls("first", c1.clone()),
            Scripted::text("never asked", Labels::NONE),
        ],
        vec![ran(&c1)],
    );
    let got = shown(&p, &run(&p, "until_called", &h));
    assert!(
        got.contains(r#""steps":1"#)
            && got.contains(r#""stopped":"until""#)
            && got.contains(r#""text":"first""#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 1);
    assert_eq!(dispatched(&h).len(), 1, "the step's calls ran before until");
    // A reply without calls ends the loop as `done`, whatever `until` would say.
    let h = host(vec![Scripted::text("plain", Labels::NONE)], Vec::new());
    let got = shown(&p, &run(&p, "until_called", &h));
    assert!(got.contains(r#""stopped":"done""#), "{got}");
}

#[test]
fn a_bad_max_steps_and_a_failed_step_are_errors() {
    let p = support::prepared(SRC);
    let h = host(vec![Scripted::text("x", Labels::NONE)], Vec::new());
    let got = shown(&p, &run(&p, "zero", &h));
    assert!(
        got.starts_with("raise Invalid") && got.contains("max_steps"),
        "{got}"
    );
    assert!(h.chats().is_empty(), "refused before any model call");
    // A reply whose calls are unusable fails the step's `model.chat`: `ModelFailed`.
    let h = host(
        vec![with_calls(
            "",
            vec![call("x", "grep", "{}"), call("x", "grep", "{}")],
        )],
        Vec::new(),
    );
    let got = shown(&p, &run(&p, "looped", &h));
    assert!(got.starts_with("raise ModelFailed"), "{got}");
    assert_eq!(
        dispatched(&h),
        Vec::<Vec<String>>::new(),
        "no dispatch after a failed step"
    );
}

#[test]
fn each_step_offers_the_loops_tools() {
    let p = support::prepared(SRC);
    let c1 = vec![call("t1", "read_file", "{}")];
    let h = host(
        vec![
            with_calls("", c1.clone()),
            Scripted::text("ok", Labels::NONE),
        ],
        vec![ran(&c1)],
    );
    let got = shown(&p, &run(&p, "offered", &h));
    assert!(got.contains(r#""stopped":"done""#), "{got}");
    for chat in h.chats() {
        let tools = chat.tools.clone().expect("an offer");
        assert!(tools.allows("read_file") && !tools.allows("write_file"));
    }
}

#[test]
fn a_loop_replays_from_its_tape_alone() {
    let p = support::prepared(SRC);
    let c1 = vec![call("r1", "read_file", r#"{"path":"a"}"#)];
    let inner = host(
        vec![
            with_calls("", c1.clone()),
            Scripted::text("done here", Labels::NONE),
        ],
        vec![ran(&c1)],
    );
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(&p, "looped", Arc::clone(&tape) as Arc<dyn Host>, &inner)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let live = support::with_timeout(move || ratio_eval::block_on(eval));
    let live = shown(&p, &live);
    assert!(live.contains(r#""stopped":"done""#), "{live}");
    let text = tape.tape();
    // Replayed over a host with no replies and no tools: everything comes from the tape.
    let bare = Arc::new(ScriptedHost::new("turn", Scope::session()));
    bare.card(card());
    bare.op("context.current", Ok(Value::int(3)));
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&bare) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(&p, "looped", Arc::clone(&replay) as Arc<dyn Host>, &bare)
        .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let replayed = support::with_timeout(move || ratio_eval::block_on(eval));
    assert_eq!(shown(&p, &replayed), live);
}

#[test]
fn a_host_builds_enum_values_the_program_matches() {
    let p = support::prepared(SRC);
    // A unit variant of a frame enum, matched with `is`.
    let auto = p
        .enum_value("PermissionMode", "auto", None)
        .expect("builds");
    let info = Value::record(vec![("mode", auto)]).expect("a record");
    let h = host(Vec::new(), Vec::new());
    h.op("session.info", Ok(info));
    assert_eq!(shown(&p, &run(&p, "mode_is_auto", &h)), "true");
    // `context.pending`: a `PendingKind`, which the interpreter itself never builds.
    let steering = p
        .enum_value("PendingKind", "steering", None)
        .expect("builds");
    let item = Value::record(vec![
        ("kind", steering),
        ("text", Value::text("stop and run the tests")),
    ])
    .expect("a record");
    let list = Value::list(vec![item]).expect("a list");
    let h = host(Vec::new(), Vec::new());
    h.op("context.pending", Ok(list.clone()));
    assert_eq!(shown(&p, &run(&p, "steering", &h)), "true");
    let h = host(Vec::new(), Vec::new());
    h.op("context.pending", Ok(list));
    assert_eq!(
        shown(&p, &run(&p, "pending", &h)),
        r#"[{"kind":"steering","text":"stop and run the tests"}]"#
    );
}

#[test]
fn the_enum_constructor_builds_payloads_and_refuses_what_the_prelude_lacks() {
    // A program that names none of these enums still has them all.
    let p = support::prepared("fn main() -> Int { 1 }\n");
    for (e, v) in [
        ("StepStatus", "in_progress"),
        ("Effort", "high"),
        ("PendingKind", "background_notice"),
        ("LoopStop", "max_steps"),
    ] {
        let value = p.enum_value(e, v, None).expect("builds");
        assert_eq!(ratio_eval::to_json_text(&p, &value), format!("\"{v}\""));
    }
    // A variant with a payload: its record, a declared field left out reads as absent.
    let named = p
        .enum_value(
            "ModelRef",
            "Named",
            Some(Value::record(vec![("id", Value::text("qwen"))]).expect("a record")),
        )
        .expect("builds");
    let shown = ratio_eval::to_json_text(&p, &named);
    assert_eq!(shown, r#"{"kind":"named","id":"qwen"}"#);
    // Refusals.
    let bad = |e: &str, v: &str, payload: Option<Value>| p.enum_value(e, v, payload).is_err();
    assert!(bad("NoSuchEnum", "x", None), "an enum the prelude lacks");
    assert!(
        bad("PermissionMode", "sometimes", None),
        "a variant it lacks"
    );
    assert!(
        bad(
            "PermissionMode",
            "auto",
            Some(Value::record(vec![]).expect("r"))
        ),
        "a payload on a unit variant"
    );
    assert!(
        bad("ModelRef", "Named", None),
        "no payload where one is needed"
    );
    assert!(
        bad("ModelRef", "Named", Some(Value::int(1))),
        "a payload that is not a record"
    );
    assert!(
        bad(
            "ModelRef",
            "Named",
            Some(Value::record(vec![("nope", Value::int(1))]).expect("r"))
        ),
        "a field the variant does not declare"
    );
}

/// Imperium's Aedile worker harness (`harnesses/aedile/main.ratio` of Imperium-AI at
/// `origin/experimental` 1adef9b3, copied as a fixture): a general brief runs its `model.loop`
/// to a complete report with one tool call on the way, through the testing host.
const AEDILE: &str = include_str!("fixtures/aedile/main.ratio");

#[test]
fn the_aedile_harness_runs_a_trivial_task_through_model_loop() {
    use ratio_eval::frame::FrameOrigin;
    let p = support::prepared(AEDILE);
    let read = vec![call("k1", "read_file", r#"{"path":"notes.md"}"#)];
    let report = "Done: wrote the summary.\nVerified: read notes.md back.\nNot done: nothing.";
    let h = host(
        vec![
            with_calls("", read.clone()),
            Scripted::text(report, Labels::NONE),
        ],
        vec![ran(&read)],
    );
    h.op("context.main", Ok(Value::int(5)));
    h.op("context.append_task", Ok(Value::unit()));
    h.op("eval.label", Ok(Value::unit()));
    h.op(
        "session.info",
        Ok(Value::record(vec![("max_steps", Value::int(10))]).expect("a record")),
    );
    h.load(&p);
    let origin = p
        .loaded()
        .harnesses
        .iter()
        .find(|o| matches!(o, FrameOrigin::Harness { key, .. } if key.ends_with("::task")))
        .cloned()
        .expect("the task harness");
    let FrameOrigin::Harness {
        package,
        entry_hash,
        key,
    } = origin
    else {
        panic!("a harness")
    };
    h.start_entry(FrameOrigin::Entry {
        package,
        entry_hash,
        key,
    });
    let task = Value::record(vec![
        (
            "brief",
            Value::text("Write a summary of the meeting notes in notes.md for the team."),
        ),
        ("title", Value::text("Summarise the notes")),
        (
            "access",
            p.enum_value("Access", "write", None).expect("builds"),
        ),
        ("follow_up", Value::bool(false)),
    ])
    .expect("a record");
    let session = h.session();
    let entry = p.find("main.ratio", "task").expect("the entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        vec![task],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&h) as Arc<dyn Host>,
    )
    .expect("starts");
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    let got = shown(&p, &f);
    assert!(
        got.contains(r#""ok":true"#)
            && got.contains("Status: ready")
            && got.contains("Done: wrote"),
        "{got}"
    );
    assert_eq!(h.chats().len(), 2, "two steps of the loop");
    assert_eq!(dispatched(&h), [vec!["k1".to_owned()]]);
}
