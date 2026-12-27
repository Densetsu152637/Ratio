//! Host API 5 (R-HOST5): a model's tool calls reach the program in order with their ids, names
//! and labelled arguments; a host answers `tools.dispatch`, `tools.dispatch_all` and
//! `tools.refuse` with typed results, paired with their calls by id; every outcome round-trips
//! through a tape; a version 8 tape still replays; a result for an unknown call is refused.

#![allow(
    clippy::needless_raw_string_hashes,
    clippy::many_single_char_names,
    reason = "programs and JSON written as raw strings; positions and hosts named briefly"
)]

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{
    DeniedBy, Finish, Host, Labelled, ModelCard, ToolCall, ToolClass, ToolOutcome, ToolResult,
    tool_calls_in,
};
use ratio_eval::scripted::{Behaviour, Scripted, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const SRC: &str = r#"
fn whole() -> ModelReply { let c = context.current(); model.chat(c) }
fn all() -> [ToolResult] { let c = context.current(); let reply = model.chat(c); tools.dispatch_all(c, reply.tool_calls) }
fn one() -> ToolResult { let c = context.current(); let reply = model.chat(c); tools.dispatch(c, reply.tool_calls[0]) }
fn refused() -> ToolResult { let c = context.current(); let reply = model.chat(c); tools.refuse(c, reply.tool_calls[0], "not here") }
fn args() -> Json { let c = context.current(); let reply = model.chat(c); reply.tool_calls[0].arguments }
fn offered() -> ModelReply { let c = context.current(); model.chat(c, tools: [read_file]) }
fn none_offered() -> ModelReply { let c = context.current(); model.chat(c, tools: []) }
fn looped() -> LoopResult { let c = context.current(); model.loop(c, tools: [read_file], max_steps: 1) }
fn generated() -> Untrusted<Str> { model.generate(prompt { instruct "Answer." }) }
"#;

fn call(id: &str, name: &str, args: &str) -> ToolCall {
    ToolCall::new(id, name, Labelled::plain(args.to_owned()))
}

/// Three calls, in this order.
fn calls() -> Vec<ToolCall> {
    vec![
        call("call_a", "read_file", r#"{"path":"a.txt"}"#),
        call("call_b", "grep", r#"{"pattern":"x","max_results":3}"#),
        call("call_c", "run_command", r#"{"command":"ls"}"#),
    ]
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

/// A host whose model answers once with `reply`, whose `dispatch` tool answers with `answer`,
/// and whose `tools.refuse` answers with `refusal`.
fn host(reply: Scripted, answer: Option<Value>, refusal: Option<Value>) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card());
    h.op("context.current", Ok(Value::int(3)));
    h.script(reply);
    if let Some(v) = answer {
        h.tool("dispatch", ToolClass::abort(false), Behaviour::Reply(v));
    }
    if let Some(v) = refusal {
        h.op("tools.refuse", Ok(v));
    }
    h
}

fn with_calls(calls: Vec<ToolCall>) -> Scripted {
    Scripted::text("", Labels::NONE).with_tool_calls(calls)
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

/// Records `name` over `inner`: the finished run and the tape's text.
fn record(p: &Arc<Prepared>, name: &str, inner: &Arc<ScriptedHost>) -> (Finished, String) {
    let tape = Arc::new(TapeHost::record(
        Arc::clone(inner) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(p, name, Arc::clone(&tape) as Arc<dyn Host>, inner)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = support::with_timeout(move || ratio_eval::block_on(eval));
    (f, tape.tape())
}

/// Replays `text` for `name` over a host with no replies and no tools of its own: whatever the
/// program sees comes from the tape.
fn replay(p: &Arc<Prepared>, name: &str, text: &str) -> Finished {
    let inner = Arc::new(ScriptedHost::new("turn", Scope::session()));
    inner.card(card());
    inner.op("context.current", Ok(Value::int(3)));
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            text,
            ReplayOptions::default(),
        )
        .expect("loads"),
    );
    let eval = start(p, name, Arc::clone(&replay) as Arc<dyn Host>, &inner)
        .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

fn returned(p: &Prepared, f: &Finished) -> Value {
    match &f.outcome {
        Outcome::Returned(v) => v.clone(),
        Outcome::Raised(_) => panic!("{}", shown(p, f)),
    }
}

/// The result of each of the four outcomes a host gives, for `calls()`, out of the calls'
/// order: `c`, then `a`, then `b`.
fn four_outcomes() -> Vec<ToolResult> {
    let cs = calls();
    vec![
        ToolResult::blocked(&cs[2], "pre_tool", plain("blocked by pre_tool")),
        ToolResult::ok(&cs[0], plain("file text")),
        ToolResult::denied(&cs[1], DeniedBy::Rule, plain("denied")),
    ]
}

#[test]
fn tool_calls_reach_the_program_in_order_with_ids_names_and_arguments() {
    let p = support::prepared(SRC);
    let h = host(with_calls(calls()), None, None);
    let got = shown(&p, &run(&p, "whole", &h));
    let a = got.find(r#""id":"call_a""#).expect("call_a");
    let b = got.find(r#""id":"call_b""#).expect("call_b");
    let c = got.find(r#""id":"call_c""#).expect("call_c");
    assert!(a < b && b < c, "the model's order: {got}");
    assert!(
        got.contains(r#""name":"grep""#)
            && got.contains(r#""arguments":{"pattern":"x","max_results":3}"#)
            && got.contains(r#""finish":"tool_calls""#),
        "{got}"
    );
}

#[test]
fn dispatch_all_pairs_results_with_calls_by_id_in_the_calls_order() {
    let p = support::prepared(SRC);
    let answer = ToolOutcome::results(&four_outcomes()).value;
    let h = host(with_calls(calls()), Some(answer), None);
    let got = shown(&p, &run(&p, "all", &h));
    let a = got.find(r#""call_id":"call_a""#).expect("call_a");
    let b = got.find(r#""call_id":"call_b""#).expect("call_b");
    let c = got.find(r#""call_id":"call_c""#).expect("call_c");
    assert!(a < b && b < c, "the calls' order, not the host's: {got}");
    assert!(
        got.contains(r#""outcome":{"kind":"ok"}"#)
            && got.contains(r#""outcome":{"kind":"denied","by":"rule"}"#)
            && got.contains(r#""outcome":{"kind":"blocked","hook":"pre_tool"}"#),
        "{got}"
    );
    // The host saw the calls as typed `ToolCall`s, in order, arguments as JSON text.
    let seen = h.seen();
    let dispatched = tool_calls_in(&seen[0].args).expect("tool calls");
    assert_eq!(
        dispatched
            .iter()
            .map(|c| c.id.to_string())
            .collect::<Vec<_>>(),
        ["call_a", "call_b", "call_c"]
    );
    assert_eq!(
        dispatched[1].arguments.value,
        r#"{"pattern":"x","max_results":3}"#
    );
}

#[test]
fn each_outcome_round_trips_through_a_tape() {
    let p = support::prepared(SRC);
    // `ok`, `denied { by }` and `blocked { hook }` through `dispatch_all`.
    let h = host(
        with_calls(calls()),
        Some(ToolOutcome::results(&four_outcomes()).value),
        None,
    );
    let (live, tape) = record(&p, "all", &h);
    assert!(tape.starts_with("{\"tape\":10,"), "{}", &tape[..30]);
    assert!(
        tape.contains("tool_results") && tape.contains("tool_calls"),
        "{tape}"
    );
    let live_text = shown(&p, &live);
    assert!(!live_text.starts_with("raise"), "{live_text}");
    assert_eq!(shown(&p, &replay(&p, "all", &tape)), live_text);
    // `failed` through `dispatch`.
    let cs = calls();
    let failed = ToolOutcome::result(&ToolResult::failed(&cs[0], plain("no such file"))).value;
    let h = host(with_calls(calls()), Some(failed), None);
    let (live, tape) = record(&p, "one", &h);
    let live_text = shown(&p, &live);
    assert!(
        live_text.contains(r#""outcome":{"kind":"failed"}"#),
        "{live_text}"
    );
    assert_eq!(shown(&p, &replay(&p, "one", &tape)), live_text);
    // `refused { reason }` through `tools.refuse`, an operation.
    let refusal = ToolResult::refused(&cs[0], "not here", plain("refused: not here")).into_value();
    let h = host(with_calls(calls()), None, Some(refusal));
    let (live, tape) = record(&p, "refused", &h);
    let live_text = shown(&p, &live);
    assert!(
        live_text.contains(r#""outcome":{"kind":"refused","reason":"not here"}"#),
        "{live_text}"
    );
    assert_eq!(shown(&p, &replay(&p, "refused", &tape)), live_text);
}

#[test]
fn argument_and_result_labels_are_kept_live_and_in_replay() {
    let p = support::prepared(SRC);
    let secret = Labels::source(1);
    let labelled = ToolCall::new(
        "call_s",
        "read_file",
        Labelled::new(r#"{"path":"secret.txt"}"#.to_owned(), secret),
    );
    let h = host(with_calls(vec![labelled]), None, None);
    let (live, tape) = record(&p, "args", &h);
    let lv = returned(&p, &live);
    assert!(
        lv.quick().bits() & secret.bits() != 0,
        "argument labels lost"
    );
    let rv = returned(&p, &replay(&p, "args", &tape));
    assert!(
        rv.quick().bits() & secret.bits() != 0,
        "argument labels lost in replay"
    );
    // A result's text keeps the labels the host gave it.
    let cs = calls();
    let answer = ToolOutcome::result(&ToolResult::ok(
        &cs[0],
        Labelled::new("hush".to_owned(), secret),
    ))
    .value;
    let h = host(with_calls(calls()), Some(answer), None);
    let (live, tape) = record(&p, "one", &h);
    let text = returned(&p, &live).field("text").expect("text");
    assert!(
        text.quick().bits() & secret.bits() != 0,
        "result labels lost"
    );
    let text = returned(&p, &replay(&p, "one", &tape))
        .field("text")
        .expect("text");
    assert!(
        text.quick().bits() & secret.bits() != 0,
        "result labels lost in replay"
    );
}

#[test]
fn a_version_8_or_9_tape_still_replays() {
    let p = support::prepared(SRC);
    let h = host(Scripted::text("hello there", Labels::NONE), None, None);
    let (live, tape) = record(&p, "whole", &h);
    // A version 8 or 9 tape holds no write-ahead `issue` lines (version 10 added them): drop
    // them and renumber the events, as a recorder of that version would have written the same
    // turn.
    for v in [8, 9] {
        let mut next = 0;
        let old = tape
            .replacen("{\"tape\":10,", &format!("{{\"tape\":{v},"), 1)
            .lines()
            .filter(|l| !l.contains("\"ev\":\"issue\""))
            .map(|l| match l.strip_prefix("{\"seq\":") {
                Some(rest) => {
                    next += 1;
                    let tail = rest.trim_start_matches(|c: char| c.is_ascii_digit());
                    format!("{{\"seq\":{next}{tail}")
                }
                None => l.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(
                "
",
            );
        assert!(old.starts_with(&format!("{{\"tape\":{v},")));
        assert_eq!(shown(&p, &replay(&p, "whole", &old)), shown(&p, &live));
    }
}

#[test]
fn a_result_for_an_unknown_call_id_is_refused() {
    let p = support::prepared(SRC);
    let stray = ToolCall::new("call_z", "read_file", plain("{}"));
    let answer = ToolOutcome::result(&ToolResult::ok(&stray, plain("text"))).value;
    let h = host(with_calls(calls()), Some(answer), None);
    let got = shown(&p, &run(&p, "one", &h));
    assert!(
        got.starts_with("raise Invalid") && got.contains("call_z"),
        "{got}"
    );
    // A call left without a result, and a call answered twice, are refused too.
    let cs = calls();
    let short = ToolOutcome::results(&[ToolResult::ok(&cs[0], plain("a"))]).value;
    let h = host(with_calls(calls()), Some(short), None);
    let got = shown(&p, &run(&p, "all", &h));
    assert!(
        got.starts_with("raise Invalid") && got.contains("call_b"),
        "{got}"
    );
    let twice = ToolOutcome::results(&[
        ToolResult::ok(&cs[0], plain("a")),
        ToolResult::ok(&cs[0], plain("a")),
    ])
    .value;
    let h = host(with_calls(calls()), Some(twice), None);
    let got = shown(&p, &run(&p, "one", &h));
    assert!(
        got.starts_with("raise Invalid") && got.contains("two"),
        "{got}"
    );
}

#[test]
fn a_reply_with_unusable_tool_calls_fails_the_call() {
    let p = support::prepared(SRC);
    for (bad, why) in [
        (vec![call("x", "grep", "{not json")], "not JSON"),
        (
            vec![call("x", "grep", "{}"), call("x", "grep", "{}")],
            "two tool calls",
        ),
        (vec![call("", "grep", "{}")], "empty id"),
    ] {
        let h = host(with_calls(bad), None, None);
        let got = shown(&p, &run(&p, "whole", &h));
        assert!(
            got.starts_with("raise ModelFailed") && got.contains(why),
            "{got}"
        );
    }
}

#[test]
fn a_request_offering_no_tools_refuses_tool_calls() {
    let p = support::prepared(SRC);
    // `model.generate` offers none.
    let h = host(with_calls(calls()), None, None);
    let got = shown(&p, &run(&p, "generated", &h));
    assert!(
        got.starts_with("raise ModelFailed") && got.contains("offers no tools"),
        "{got}"
    );
    // Nor does a `model.chat` offering the empty set.
    let h = host(with_calls(calls()), None, None);
    let got = shown(&p, &run(&p, "none_offered", &h));
    assert!(
        got.starts_with("raise ModelFailed") && got.contains("offers no tools"),
        "{got}"
    );
}

/// A request offering some tools takes no call to another, though the frame's scope holds it:
/// `model.chat`'s reply and `model.loop`'s step are refused before anything is dispatched.
#[test]
fn a_request_offering_some_tools_refuses_calls_to_others() {
    let p = support::prepared(SRC);
    for entry in ["offered", "looped"] {
        let h = host(
            with_calls(calls()),
            Some(Value::text("ran")),
            Some(Value::text("refused")),
        );
        let got = shown(&p, &run(&p, entry, &h));
        assert!(
            got.starts_with("raise ModelFailed") && got.contains("offers only some tools"),
            "{entry}: {got}"
        );
        assert!(
            h.operations()
                .iter()
                .all(|o| !o.builtin.starts_with("tools.")),
            "{entry}: nothing was dispatched"
        );
    }
    // A reply naming only an offered tool passes.
    let h = host(
        with_calls(vec![call("call_a", "read_file", r#"{"path":"a.txt"}"#)]),
        None,
        None,
    );
    let got = shown(&p, &run(&p, "offered", &h));
    assert!(!got.starts_with("raise"), "{got}");
}

#[test]
fn a_chat_request_carries_the_tools_it_offers() {
    let p = support::prepared(SRC);
    let h = host(Scripted::text("hi", Labels::NONE), None, None);
    run(&p, "offered", &h);
    let tools = h.chats()[0].tools.clone().expect("an offer");
    assert!(tools.allows("read_file") && !tools.allows("write_file"));
    let h = host(Scripted::text("hi", Labels::NONE), None, None);
    run(&p, "whole", &h);
    assert!(h.chats()[0].tools.is_none(), "no offer: the frame's set");
    let h = host(
        Scripted::text("hi", Labels::NONE).with_tool_calls(Vec::new()),
        None,
        None,
    );
    let got = shown(&p, &run(&p, "whole", &h));
    assert!(got.contains(r#""tool_calls":[]"#), "{got}");
    // Finish names round-trip.
    assert_eq!(Finish::named("tool_calls"), Some(Finish::ToolCalls));
}
