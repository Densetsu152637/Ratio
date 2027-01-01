//! Regression guard: the opt-in async contract leaves ordinary version 10 tapes readable.

mod support;
#[path = "support/async_host.rs"]
mod async_host;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [12; 32];

const ASYNC_SOURCE: &str = r#"
fn run() -> Int {
  let conv = context.main()
  let receipt = tools.start(conv, [{ id: "A", name: "fast", arguments: "{}" }])
  let page = tools.take(receipt.run, 0, limit: 128)
  let delivered = tools.deliver(conv, receipt.run, page.completions)
  delivered.delivered
}
"#;

fn host() -> Arc<ScriptedHost> {
    Arc::new(ScriptedHost::new("turn", Scope::session()))
}

fn run(program: &Arc<Prepared>, host: &Arc<ScriptedHost>, tape: &Arc<TapeHost>) -> Outcome {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("main entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("evaluation starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(evaluation).outcome
}

#[test]
fn ordinary_v10_tape_replays_without_async_capability_or_live_operations() {
    let program = support::prepared("fn main() -> Untrusted<Str> { memory.environment() }");
    let original = host();
    original.op("memory.environment", Ok(Value::text("recorded environment")));
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));

    assert!(matches!(run(&program, &original, &recording), Outcome::Returned(value)
        if value.as_text() == Some("recorded environment")));
    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(text.contains(r#""ev":"issue""#));

    let fresh = host();
    let replay = Arc::new(TapeHost::replay(
        Arc::clone(&fresh) as Arc<dyn Host>,
        &text,
        ReplayOptions::default(),
    ).expect("v10 tape loads"));
    assert!(matches!(run(&program, &fresh, &replay), Outcome::Returned(value)
        if value.as_text() == Some("recorded environment")));
    assert_eq!(replay.divergence(), None);
    assert!(fresh.operations().is_empty(), "replay must not launch live operations");
}
#[test]
fn async_start_take_delivery_replay_uses_tape_without_live_tool_operations() {
    let program = support::prepared(ASYNC_SOURCE);
    let fixture = async_host::AsyncHost::new();
    let host = fixture.host_for(&program);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    let recorded = run_async(&program, &recording, &host.scripted().session());
    assert!(matches!(recorded, Outcome::Returned(value) if value.as_int() == Some(1)));
    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(text.contains(r#""ev":"issue""#));
    assert_eq!(fixture.starts().len(), 1);
    assert_eq!(fixture.deliveries().iter().map(|receipt| receipt.delivered).sum::<u64>(), 1);

    let fresh = async_host::AsyncHost::new();
    let fresh_host = fresh.host_for(&program);
    let replay = Arc::new(TapeHost::replay(
        Arc::clone(&fresh_host) as Arc<dyn Host>,
        &text,
        ReplayOptions::default(),
    ).expect("async v10 tape loads"));
    let replayed = run_async(&program, &replay, &fresh_host.scripted().session());
    assert!(matches!(replayed, Outcome::Returned(value) if value.as_int() == Some(1)));
    assert_eq!(replay.divergence(), None);
    assert!(fresh.starts().is_empty(), "replay must not start live tools");
    assert!(fresh.deliveries().is_empty(), "replay must not write live notices");
}

fn run_async(program: &Arc<Prepared>, tape: &Arc<TapeHost>, session: &ratio_eval::frame::Session) -> Outcome {
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "run").expect("async tape entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        session,
        Arc::clone(tape) as Arc<dyn Host>,
    ).expect("async evaluation starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(evaluation).outcome
}
