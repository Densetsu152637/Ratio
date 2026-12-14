//! `context.safe_point` and `context.compact` are plain host effects: the host answers them as
//! engine operations, like every other `context.*` built-in that is not a model call of its own
//! (the engine's compactor, not a rendered request the guard builds, makes the summary).

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Finished, Limits, Outcome, Prepared, Value};

const SRC: &str = r#"
fn pause() -> Int {
  let c = context.current()
  context.safe_point(c).notices
}
fn shrink() -> Int {
  let c = context.current()
  context.compact(c, keep_turns: 1, focus: "the plan").tokens_after
}
"#;

fn run(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> Finished {
    h.load(p);
    let session = h.session();
    let entry = p.find("main.ratio", name).expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(h) as Arc<dyn Host>,
    )
    .expect("starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn host() -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.op("context.current", Ok(Value::int(3)));
    h
}

fn returned(f: &Finished, p: &Prepared) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

#[test]
fn safe_point_reaches_the_host_as_an_engine_operation() {
    let p = support::prepared(SRC);
    let h = host();
    let answer = Value::record(vec![
        ("steered", Value::list(Vec::new()).expect("a list")),
        ("notices", Value::int(2)),
        ("compacted", Value::bool(false)),
        ("paused_agents", Value::list(Vec::new()).expect("a list")),
    ])
    .expect("a record");
    h.op("context.safe_point", Ok(answer));
    let got = returned(&run(&p, "pause", &h), &p);
    assert_eq!(got, "2");
    let seen = h.ops_seen();
    assert!(
        seen.iter().any(|(b, _)| b == "context.safe_point"),
        "{seen:?}"
    );
}

#[test]
fn compact_reaches_the_host_with_its_arguments() {
    let p = support::prepared(SRC);
    let h = host();
    let answer = Value::record(vec![
        ("tokens_before", Value::int(900)),
        ("tokens_after", Value::int(300)),
        ("summarised", Value::int(4)),
        ("model", Value::text("default")),
    ])
    .expect("a record");
    h.op("context.compact", Ok(answer));
    let got = returned(&run(&p, "shrink", &h), &p);
    assert_eq!(got, "300");
    let seen = h.ops_seen();
    let (_, args) = seen
        .iter()
        .find(|(b, _)| b == "context.compact")
        .unwrap_or_else(|| panic!("compact never reached the host: {seen:?}"));
    let arg = |n: &str| args.iter().find(|(k, _)| &**k == n).map(|(_, v)| v);
    assert_eq!(arg("keep_turns").and_then(|v| v.as_int()), Some(1));
    assert_eq!(arg("focus").and_then(|v| v.as_text()), Some("the plan"));
}
