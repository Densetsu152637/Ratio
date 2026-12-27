//! Replay a tape written in the version 9 wire format.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Limits, Outcome};

const SOURCE: &str = r#"fn main() -> Int { model.count_tokens("x").tokens }"#;

// Hand-built from 02c6957, the parent of the version 10 change. The count is
// the first occurrence at IR site 2. Version 9 records its answer without an
// issue event and only child branches record a steps event. The request digest
// covers model "default" and text "x". The end digest covers the reply `ok:37`.
const V9_TAPE: &str = concat!(
    r#"{"tape":9,"ratio":"0.7.0","ir":2,"mode":"default","headless":false,"#,
    r#""seed":"2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a2a","#,
    r#""root":"turn","caps":{"tokens":null,"cost":null,"wall":null,"steps":null,"#,
    r#""model_calls":null,"tool_calls":null},"width":16}"#,
    "\n",
    r#"{"e":"turn/e2#0","q":"003854cd5a61ace94442ff5edcffd3c0c7a86a6393d7f649dae97d372bce5adc","#,
    r#""v":["r",{"method":["s","exact"],"tokens":["i",37]}]}"#,
    "\n",
    r#"{"end":"557c14389abd273e37247180493ed3d9576cd9995a468c239d1e1f65b9b0af3a"}"#,
    "\n",
);

const HISTORICAL_STEPS_CAP: u64 = 5_000_000;

fn replay_v9(tape: &str) -> (Outcome, Option<String>, Arc<ScriptedHost>) {
    let program = support::prepared(SOURCE);
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(&program);
    let session = host.session();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&host) as Arc<dyn Host>,
            tape,
            ReplayOptions::default(),
        )
        .expect("loads the version 9 tape"),
    );
    let entry = program.find("main.ratio", "main").expect("a main function");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&program),
        entry,
        Vec::new(),
        Limits {
            steps: HISTORICAL_STEPS_CAP,
            ..Limits::default()
        },
        CancelToken::new(),
        &session,
        Arc::clone(&replay) as Arc<dyn Host>,
    )
    .expect("starts replay")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);

    let finished = support::with_timeout(move || ratio_eval::block_on(eval));
    (finished.outcome, replay.divergence(), host)
}

#[test]
fn rejects_a_version_9_tape_with_mismatched_root_caps() {
    let (outcome, divergence, host) = replay_v9(V9_TAPE);
    assert_eq!(
        divergence.as_deref(),
        Some("the tape's root caps are not the session's")
    );
    assert!(matches!(outcome, Outcome::Raised(_)), "{outcome:?}");
    assert!(host.counts().is_empty());
}

#[test]
fn replays_a_version_9_token_count() {
    // The recorder in 02c6957 stamped the interpreter limit into the root caps.
    let (header, body) = V9_TAPE.split_once('\n').expect("a v9 tape header");
    let uncapped_steps = "\"steps\":null";
    assert_eq!(header.matches(uncapped_steps).count(), 1);
    let capped_steps = format!("\"steps\":{HISTORICAL_STEPS_CAP}");
    let header = header.replacen(uncapped_steps, &capped_steps, 1);
    let tape = format!("{header}\n{body}");
    let (outcome, divergence, host) = replay_v9(&tape);
    assert_eq!(divergence, None);
    let Outcome::Returned(value) = outcome else {
        panic!("replay should return the recorded token count");
    };
    assert_eq!(value.as_int(), Some(37));
    assert!(host.counts().is_empty());
}
