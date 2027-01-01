//! Spawn context contributes a keyed digest to v10 tape replay and is never stored as text.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [31; 32];
const SOURCE: &str = r#"
type Report = { title: Str }
fn main(context: SpawnContext) -> Untrusted<Report> {
  agents.delegate_as::<Report>("spawn with selected context", opts: { context })
}
"#;

fn prepared() -> Arc<Prepared> { support::prepared(SOURCE) }

fn excerpt(p: &Prepared, text: &str, role_name: &str, label: Labels) -> Value {
    let role = p.enum_value("Role", role_name, None).expect("role");
    let message = Value::record(vec![
        ("role", role),
        ("text", Value::text(text).with_labels(label)),
        ("images", Value::list(Vec::new()).unwrap()),
        ("tool_calls", Value::list(Vec::new()).unwrap()),
        ("tool_call_id", Value::none()),
    ]).unwrap();
    let transcript = Value::list(vec![message]).unwrap();
    let payload = Value::record(vec![("transcript", transcript)]).unwrap();
    p.enum_value("SpawnContext", "Excerpt", Some(payload)).expect("excerpt")
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op("agents.spawn_as", Ok(Value::text("task-1")));
    host.op("agents.join_as", Ok(Value::json_from_str(r#"{"title":"ok"}"#, Labels::NONE).unwrap()));
    host
}

fn evaluate(p: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>, context: Value) -> Outcome {
    host.load(p);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p), p.find("main.ratio", "main").expect("entry"), vec![context],
        Limits::default(), CancelToken::new(), &host.session(), Arc::clone(tape) as Arc<dyn Host>,
    ).expect("starts").with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(eval).outcome
}

fn record(p: &Arc<Prepared>, context: Value) -> String {
    let original = host();
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>, RecordOptions::new(KEY).expect("record key"),
    ));
    assert!(matches!(evaluate(p, &original, &tape, context), Outcome::Returned(_)));
    tape.tape()
}

#[test]
fn excerpt_replay_binds_variant_content_role_and_labels_without_recording_text() {
    let p = prepared();
    let raw = "SPAWN_CONTEXT_PRIVATE_SENTINEL_44129";
    let text = record(&p, excerpt(&p, raw, "user", Labels::NONE));
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(!text.contains(raw), "the tape stores only the context request digest");

    let fresh = host();
    let replay = Arc::new(TapeHost::replay(
        Arc::clone(&fresh) as Arc<dyn Host>, &text, ReplayOptions::default(),
    ).expect("tape loads"));
    assert!(matches!(evaluate(&p, &fresh, &replay, excerpt(&p, raw, "user", Labels::NONE)), Outcome::Returned(_)));
    assert_eq!(replay.divergence(), None);
    assert!(fresh.operations().is_empty(), "replay performs no live spawn or join");

    for changed in [
        excerpt(&p, "different content", "user", Labels::NONE),
        excerpt(&p, raw, "assistant", Labels::NONE),
        p.enum_value("SpawnContext", "Fresh", None).unwrap(),
    ] {
        let isolated = host();
        let replay = Arc::new(TapeHost::replay(
            Arc::clone(&isolated) as Arc<dyn Host>, &text, ReplayOptions::default(),
        ).expect("tape loads before the mismatched request"));
        assert!(matches!(evaluate(&p, &isolated, &replay, changed), Outcome::Raised(_)), "mismatched context fails closed");
        assert!(replay.divergence().is_some());
        assert!(isolated.operations().is_empty(), "divergence precedes live spawn effects");
    }
}
