//! Regression guard: the opt-in async contract leaves ordinary version 10 tapes readable.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [12; 32];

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