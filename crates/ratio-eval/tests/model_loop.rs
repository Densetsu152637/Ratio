//! `model.loop` (R-LOOP): the tool-using agent loop over the `HOST_API_VERSION` 5 seams. Each
//! step is a `model.chat` and, when the reply has tool calls, a `tools.dispatch_all` of them, at
//! the loop's call site; the loop ends on a reply without calls (`done`), after `max_steps`
//! model calls (`max_steps`), or when `until` holds after a step (`until`); a steering message
//! in `context.pending` keeps it going past a reply without calls, as `std:default` does. It is
//! taped as those calls and replays from the tape alone. Also: a host builds the program's enum values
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
fn until_labelled() -> LoopResult {
  let c = context.current()
  model.loop(c, until: |r| session.info().max_steps > 100)
}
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
/// `tools.dispatch_all` from `answers`, in order; nothing is pending when the loop reaches a
/// reply without calls.
fn host(replies: Vec<Scripted>, answers: Vec<Value>) -> Arc<ScriptedHost> {
    host_pending(replies, answers, vec![nothing_pending()])
}

/// As [`host`], with `context.pending` answered from `pending`, in order.
fn host_pending(
    replies: Vec<Scripted>,
    answers: Vec<Value>,
    pending: Vec<Value>,
) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card());
    h.op("context.current", Ok(Value::int(3)));
    for p in pending {
        h.op("context.pending", Ok(p));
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

fn nothing_pending() -> Value {
    Value::list(Vec::new()).expect("a list")
}

/// `context.pending`'s answer holding one steering message (its `kind` built by the host).
fn steering_pending(p: &Prepared) -> Value {
    let item = Value::record(vec![
        (
            "kind",
            p.enum_value("PendingKind", "steering", None)
                .expect("builds"),
        ),
        ("text", Value::text("also run the tests")),
    ])
    .expect("a record");
    Value::list(vec![item]).expect("a list")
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
    let h = host_pending(Vec::new(), Vec::new(), vec![list.clone()]);
    assert_eq!(shown(&p, &run(&p, "steering", &h)), "true");
    let h = host_pending(Vec::new(), Vec::new(), vec![list]);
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
    // As in a record literal: an optional field may be left out, any other may not.
    let routed = p
        .enum_value(
            "ModelRef",
            "Routed",
            Some(Value::record(vec![("tags", Value::list(vec![]).expect("l"))]).expect("r")),
        )
        .expect("`tier` and `location` are optional");
    assert_eq!(
        ratio_eval::to_json_text(&p, &routed),
        r#"{"kind":"routed","location":null,"tags":[],"tier":null}"#
    );
    assert!(
        bad(
            "ModelRef",
            "Routed",
            Some(
                Value::record(vec![(
                    "tier",
                    p.enum_value("Tier", "strong", None).expect("t")
                )])
                .expect("r")
            )
        ),
        "`tags` is not optional"
    );
    assert!(
        bad("ModelRef", "Named", Some(Value::record(vec![]).expect("r"))),
        "`id` is not optional"
    );
}

/// A steering message pending when the model gives a reply without calls keeps the loop going
/// for another step, as `std:default`'s `run` does; the next step's `model.chat` takes it.
#[test]
fn a_pending_steering_message_keeps_the_loop_going() {
    let p = support::prepared(SRC);
    let h = host_pending(
        vec![
            Scripted::text("first answer", Labels::NONE),
            Scripted::text("after steering", Labels::NONE),
        ],
        Vec::new(),
        vec![steering_pending(&p), nothing_pending()],
    );
    let got = shown(&p, &run(&p, "looped", &h));
    assert!(
        got.contains(r#""text":"after steering""#)
            && got.contains(r#""steps":2"#)
            && got.contains(r#""stopped":"done""#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 2, "one more model call for the steering");
    let asked = h
        .ops_seen()
        .iter()
        .filter(|(b, _)| b == "context.pending")
        .count();
    assert_eq!(asked, 2, "asked after each reply without calls");
    // Only steering continues: a background notice alone ends the loop.
    let notice = Value::list(vec![
        Value::record(vec![
            (
                "kind",
                p.enum_value("PendingKind", "background_notice", None)
                    .expect("builds"),
            ),
            ("text", Value::text("a job finished")),
        ])
        .expect("a record"),
    ])
    .expect("a list");
    let h = host_pending(
        vec![Scripted::text("only", Labels::NONE)],
        Vec::new(),
        vec![notice],
    );
    let got = shown(&p, &run(&p, "looped", &h));
    assert!(
        got.contains(r#""steps":1"#) && got.contains(r#""stopped":"done""#),
        "{got}"
    );
    // At max_steps the steering waits: the loop stops there, as `run` does.
    let h = host_pending(
        vec![Scripted::text("one", Labels::NONE)],
        Vec::new(),
        vec![steering_pending(&p)],
    );
    assert_eq!(shown(&p, &run(&p, "stopped_by_steps", &h)), "true");
    assert_eq!(h.chats().len(), 1);
}

/// Records `name` over `inner`, then replays the tape over a host with no replies, tools or
/// operations: the replay gives the recording's result. Returns the result and the tape.
fn record_and_replay(p: &Arc<Prepared>, name: &str, inner: &Arc<ScriptedHost>) -> (String, String) {
    let tape = Arc::new(TapeHost::record(
        Arc::clone(inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(p, name, Arc::clone(&tape) as Arc<dyn Host>, inner)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let live = support::with_timeout(move || ratio_eval::block_on(eval));
    let live = shown(p, &live);
    let text = tape.tape();
    let bare = Arc::new(ScriptedHost::new("turn", Scope::session()));
    bare.card(card());
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&bare) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(p, name, Arc::clone(&replay) as Arc<dyn Host>, &bare)
        .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let replayed = support::with_timeout(move || ratio_eval::block_on(eval));
    assert_eq!(replay.divergence(), None);
    assert_eq!(
        shown(p, &replayed),
        live,
        "the replay gives the recording's result"
    );
    (live, text)
}

/// Host answers holding enum values (built with `Prepared::enum_value`) are on the tape by
/// their names, and a replay restores them: `context.pending`'s steering inside `model.loop`,
/// and `session.info`'s `mode`.
#[test]
fn enum_values_in_host_answers_replay_from_the_tape() {
    let p = support::prepared(SRC);
    let inner = host_pending(
        vec![
            Scripted::text("first answer", Labels::NONE),
            Scripted::text("after steering", Labels::NONE),
        ],
        Vec::new(),
        vec![steering_pending(&p), nothing_pending()],
    );
    let (live, tape) = record_and_replay(&p, "looped", &inner);
    assert!(
        live.contains(r#""steps":2"#) && live.contains(r#""text":"after steering""#),
        "{live}"
    );
    assert!(
        tape.contains(r#"["e","PendingKind","steering"]"#),
        "the steering message's kind is on the tape by name: {tape}"
    );
    assert!(tape.starts_with(r#"{"tape":10,"#), "{tape}");
    let inner = host(Vec::new(), Vec::new());
    let auto = p
        .enum_value("PermissionMode", "auto", None)
        .expect("builds");
    inner.op(
        "session.info",
        Ok(Value::record(vec![("mode", auto)]).expect("a record")),
    );
    let (live, tape) = record_and_replay(&p, "mode_is_auto", &inner);
    assert_eq!(live, "true");
    assert!(tape.contains(r#"["e","PermissionMode","auto"]"#), "{tape}");
}

/// A reply's calls carry the reply's labels: a secret-labelled reply's calls are refused at
/// `tools.dispatch_all` (the sink), and no tool runs.
#[test]
fn a_secret_replys_calls_are_refused_at_dispatch() {
    let p = support::prepared(SRC);
    let calls = vec![call("s1", "read_file", r#"{"path":"a"}"#)];
    let h = host(
        vec![Scripted::text("", Labels::source(1)).with_tool_calls(calls.clone())],
        vec![ran(&calls)],
    );
    let got = shown(&p, &run(&p, "looped", &h));
    assert!(got.starts_with("raise Denied"), "{got}");
    assert_eq!(
        dispatched(&h),
        Vec::<Vec<String>>::new(),
        "the host never saw the dispatch"
    );
}

/// The result carries the labels of every reply, every tool result and every `until` answer,
/// each of which decided how the loop went.
#[test]
fn the_result_carries_the_labels_of_replies_tool_results_and_until() {
    let p = support::prepared(SRC);
    let (reply, tool, until) = (Labels::source(4), Labels::source(2), Labels::source(5));
    let c1 = vec![call("l1", "read_file", "{}")];
    let results: Vec<ToolResult> = c1
        .iter()
        .map(|c| ToolResult::ok(c, Labelled::new("secret".to_owned(), tool)))
        .collect();
    let h = host(
        vec![with_calls("", c1.clone()), Scripted::text("done", reply)],
        vec![ToolOutcome::results(&results).value],
    );
    h.op(
        "session.info",
        Ok(Value::record(vec![("max_steps", Value::int(5).with_labels(until))]).expect("a record")),
    );
    let f = run(&p, "until_labelled", &h);
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{}", shown(&p, &f))
    };
    assert!(shown(&p, &f).contains(r#""stopped":"done""#));
    for (what, l) in [
        ("a reply's", reply),
        ("a tool result's", tool),
        ("until's", until),
    ] {
        assert!(v.labels().contains(l), "{what} labels are on the result");
    }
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

/// R-HL/S7: loops with no step cap (`max_steps: none`), which a guard or a frame budget ends.
const UNCAPPED: &str = r#"
const LOOSE: Budget = {}

fn guarded() -> LoopResult {
  let c = context.current()
  model.loop(c, max_steps: none, guard: { repeats: 3, period: 2 })
}
fn guarded_capped() -> LoopResult {
  let c = context.current()
  model.loop(c, max_steps: 3, guard: { repeats: 3, period: 2 })
}
harness budgeted() -> LoopResult with { budget: { model_calls: 4 } } {
  model.loop(context.current(), max_steps: none)
}
fn stopped_by_the_budget() -> Bool {
  match result(|| budgeted()) {
    Ok { value } => false,
    Err { error } => error.kind is Budget,
  }
}
fn unbounded() -> LoopResult {
  let c = context.current()
  with { budget: LOOSE } { model.loop(c, max_steps: none) }
}
fn bad_guard() -> LoopResult {
  let c = context.current()
  model.loop(c, max_steps: none, guard: { repeats: 1 })
}

@task
pub harness task(task: TaskInput) -> Report
  with { context: main }
{
  let conv = context.main()
  context.append_task(conv, task)
  let r = model.loop(conv, max_steps: none, guard: {})
  { text: r.text, ok: r.stopped is done, unfinished: r.stopped is looping }
}
"#;

/// `steps` replies that each make the call `args` gives for the step, with the results `says`
/// gives, then a reply without calls.
fn working(
    steps: usize,
    args: impl Fn(usize) -> String,
    says: impl Fn(usize) -> String,
) -> Arc<ScriptedHost> {
    working_pending(steps, args, says, vec![nothing_pending()])
}

/// As [`working`], with `context.pending` answered from `pending`, in order.
fn working_pending(
    steps: usize,
    args: impl Fn(usize) -> String,
    says: impl Fn(usize) -> String,
    pending: Vec<Value>,
) -> Arc<ScriptedHost> {
    let calls: Vec<ToolCall> = (0..steps)
        .map(|i| call(&format!("w{i}"), "read_file", &args(i)))
        .collect();
    let mut replies: Vec<Scripted> = calls
        .iter()
        .map(|c| with_calls("working", vec![c.clone()]))
        .collect();
    replies.push(Scripted::text("finished", Labels::NONE));
    let answers = calls
        .iter()
        .enumerate()
        .map(|(i, c)| ToolOutcome::results(&[ToolResult::ok(c, plain(&says(i)))]).value)
        .collect();
    host_pending(replies, answers, pending)
}

#[test]
fn the_guard_stops_repeated_steps_and_cycles() {
    let p = support::prepared(UNCAPPED);
    // One step over and over: stopped after the third, whose calls are answered.
    let h = working(10, |_| r#"{"path":"a"}"#.to_owned(), |_| "same".to_owned());
    let got = shown(&p, &run(&p, "guarded", &h));
    assert!(
        got.contains(r#""stopped":"looping""#) && got.contains(r#""steps":3"#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 3);
    assert_eq!(dispatched(&h).len(), 3, "no call is left unanswered");
    // Two steps in turn: a cycle of two, three times over.
    let h = working(
        10,
        |i| format!(r#"{{"path":"{}"}}"#, i % 2),
        |_| "same".to_owned(),
    );
    let got = shown(&p, &run(&p, "guarded", &h));
    assert!(
        got.contains(r#""stopped":"looping""#) && got.contains(r#""steps":6"#),
        "{got}"
    );
}

/// Steering that arrives while the step that closes the cycle runs reaches the model: the guard
/// starts afresh and needs the whole cycle again before it stops the loop.
#[test]
fn steering_pending_when_the_guard_trips_starts_it_afresh() {
    let p = support::prepared(UNCAPPED);
    let steered = |pending: Vec<Value>| {
        working_pending(
            10,
            |_| r#"{"path":"a"}"#.to_owned(),
            |_| "same".to_owned(),
            pending,
        )
    };
    let h = steered(vec![steering_pending(&p), nothing_pending()]);
    let got = shown(&p, &run(&p, "guarded", &h));
    assert!(
        got.contains(r#""stopped":"looping""#) && got.contains(r#""steps":6"#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 6, "three steps, then three after steering");
    assert_eq!(dispatched(&h).len(), 6, "no call is left unanswered");
    // Steering does not lift the step cap: the loop stops there, and the message waits.
    let h = steered(vec![steering_pending(&p)]);
    let got = shown(&p, &run(&p, "guarded_capped", &h));
    assert!(
        got.contains(r#""stopped":"max_steps""#) && got.contains(r#""steps":3"#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 3);
}

/// The guard detects loops and caps nothing: a loop that makes progress runs past the default
/// step cap to its end, whether its calls change or only their answers do.
#[test]
fn the_guard_does_not_cap_a_loop_that_makes_progress() {
    let p = support::prepared(UNCAPPED);
    for h in [
        working(
            70,
            |i| format!(r#"{{"path":"{i}"}}"#),
            |_| "same".to_owned(),
        ),
        working(
            70,
            |_| r#"{"path":"log"}"#.to_owned(),
            |i| format!("line {i}"),
        ),
    ] {
        let got = shown(&p, &run(&p, "guarded", &h));
        assert!(
            got.contains(r#""stopped":"done""#) && got.contains(r#""steps":71"#),
            "{got}"
        );
    }
}

#[test]
fn a_frame_budget_ends_a_loop_with_no_step_cap() {
    let p = support::prepared(UNCAPPED);
    let h = working(
        10,
        |i| format!(r#"{{"path":"{i}"}}"#),
        |_| "same".to_owned(),
    );
    assert_eq!(shown(&p, &run(&p, "stopped_by_the_budget", &h)), "true");
    assert_eq!(h.chats().len(), 4, "the budget's four model calls");
}

/// What the checker cannot see (a budget that is not written out) is refused when it runs.
#[test]
fn a_loop_that_nothing_ends_is_refused_before_any_model_call() {
    let p = support::prepared(UNCAPPED);
    for (entry, says) in [
        ("unbounded", "max_steps: none"),
        ("bad_guard", "guard.repeats"),
    ] {
        let h = working(1, |_| "{}".to_owned(), |_| "same".to_owned());
        let got = shown(&p, &run(&p, entry, &h));
        assert!(
            got.starts_with("raise Invalid") && got.contains(says),
            "{got}"
        );
        assert!(h.chats().is_empty(), "refused before any model call");
    }
}

/// Runs the program's `@task` entry on a read-only brief.
fn run_task(p: &Arc<Prepared>, h: &Arc<ScriptedHost>) -> Finished {
    use ratio_eval::frame::FrameOrigin;
    h.op("context.main", Ok(Value::int(5)));
    h.op("context.append_task", Ok(Value::unit()));
    h.load(p);
    let entry = p
        .loaded()
        .harnesses
        .iter()
        .find_map(|o| match o {
            FrameOrigin::Harness {
                package,
                entry_hash,
                key,
            } if key.ends_with("::task") => Some(FrameOrigin::Entry {
                package: Arc::clone(package),
                entry_hash: *entry_hash,
                key: Arc::clone(key),
            }),
            _ => None,
        })
        .expect("the task harness");
    h.start_entry(entry);
    let task = Value::record(vec![
        ("brief", Value::text("Read the file.")),
        ("title", Value::text("Read")),
        (
            "access",
            p.enum_value("Access", "read", None).expect("builds"),
        ),
        ("follow_up", Value::bool(false)),
    ])
    .expect("a record");
    let session = h.session();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        p.find("main.ratio", "task").expect("the entry"),
        vec![task],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(h) as Arc<dyn Host>,
    )
    .expect("starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

/// A looping subagent with no step cap is stopped by the guard, and says that it stopped
/// unfinished.
#[test]
fn a_looping_subagent_is_stopped_by_the_guard_alone() {
    let p = support::prepared(UNCAPPED);
    let h = working(10, |_| r#"{"path":"a"}"#.to_owned(), |_| "same".to_owned());
    let got = shown(&p, &run_task(&p, &h));
    assert!(
        got.contains(r#""ok":false"#) && got.contains(r#""unfinished":true"#),
        "{got}"
    );
    assert_eq!(h.chats().len(), 3, "the guard's three repeats, not a cap");
}

/// A subagent whose model still calls tools at the step cap reports itself unfinished, and one
/// that ends before the cap does not: `std:default`'s `@task` entry (its cap is the session's)
/// and the conformance file's (its cap is 20).
#[test]
fn a_task_entry_reports_unfinished_only_at_its_step_cap() {
    const DEFAULT: &str = include_str!("../../../std/default/main.ratio");
    const CONFORMANCE: &str =
        include_str!("../../../conformance/types/ok-s7-taskreport-unfinished.ratio");
    for (source, cap) in [(DEFAULT, 4), (CONFORMANCE, 20)] {
        let p = support::prepared(source);
        // `working` replies with calls `steps` times, then once without.
        for (steps, unfinished) in [(cap + 5, true), (cap, true), (cap - 1, false)] {
            let h = working(
                steps,
                |i| format!(r#"{{"path":"{i}"}}"#),
                |_| "same".to_owned(),
            );
            if source == DEFAULT {
                let cap = i64::try_from(cap).expect("a small cap");
                h.op(
                    "session.info",
                    Ok(Value::record(vec![("max_steps", Value::int(cap))]).expect("a record")),
                );
            }
            let got = shown(&p, &run_task(&p, &h));
            assert!(
                got.contains(&format!(r#""ok":{}"#, !unfinished))
                    && got.contains(&format!(r#""unfinished":{unfinished}"#)),
                "cap {cap}, {steps} steps with calls: {got}"
            );
            assert_eq!(h.chats().len(), cap, "{steps} steps with calls");
        }
    }
}
