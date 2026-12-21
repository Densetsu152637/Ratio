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

#[test]
fn replays_a_version_9_token_count() {
    let program = support::prepared(SOURCE);
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(&program);
    let session = host.session();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&host) as Arc<dyn Host>,
            V9_TAPE,
            ReplayOptions::default(),
        )
        .expect("loads the version 9 tape"),
    );
    let entry = program.find("main.ratio", "main").expect("a main function");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&program),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&replay) as Arc<dyn Host>,
    )
    .expect("starts replay")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);

    let finished = support::with_timeout(move || ratio_eval::block_on(eval));
    assert_eq!(replay.divergence(), None);
    let Outcome::Returned(value) = finished.outcome else {
        panic!("replay should return the recorded token count");
    };
    assert_eq!(value.as_int(), Some(37));
    assert!(host.counts().is_empty());
}
