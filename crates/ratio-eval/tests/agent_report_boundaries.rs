mod support;

use std::sync::Arc;

use ratio_eval::frame::{Scope, ToolPat, ToolSet};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Value};

const SOURCE: &str = r#"
type Finding = { title: Str }

fn collect(repairs: Int) -> Untrusted<Finding> {
  let task = agents.spawn_as::<Finding>("review", repairs: repairs)
  agents.join_as::<Finding>(task)
}

fn delegate(repairs: Int) -> Untrusted<Finding> {
  agents.delegate_as::<Finding>("review", repairs: repairs)
}
"#;

fn failure(host: &Arc<ScriptedHost>, entry: &str, repairs: i64) -> String {
    let program = support::prepared(SOURCE);
    host.load(&program);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&program),
        program.find("main.ratio", entry).expect("entry"),
        vec![Value::int(repairs)],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        host.clone(),
    )
    .expect("start");
    let Outcome::Raised(error) = ratio_eval::block_on(eval).outcome else {
        panic!("expected {entry} to fail with repair limit {repairs}")
    };
    error.kind(&program)
}

#[test]
fn explicit_zero_repair_budget_survives_spawning_and_joining_separately() {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op("agents.spawn_as", Ok(Value::text("task")));
    host.op(
        "agents.join_as",
        Ok(Value::json_from_str("{}", Labels::NONE).unwrap()),
    );
    assert_eq!(failure(&host, "collect", 0), "SchemaMismatch");

    let operations = host.operations();
    assert_eq!(operations.len(), 2);
    assert_eq!(&*operations[0].builtin, "agents.spawn_as");
    assert_eq!(&*operations[1].builtin, "agents.join_as");
}

#[test]
fn invalid_repair_limits_fail_before_starting_an_agent() {
    for repairs in [-1, 9] {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        assert_eq!(failure(&host, "delegate", repairs), "Invalid");
        assert!(host.operations().is_empty());
    }
}

#[test]
fn delegation_with_spawn_permission_only_does_not_start_an_agent() {
    let host = Arc::new(ScriptedHost::new(
        "turn",
        Scope {
            tools: ToolSet::of([ToolPat::parse("spawn_agent").unwrap()]),
            ..Scope::session()
        },
    ));
    assert_eq!(failure(&host, "delegate", 2), "Denied");
    assert!(host.operations().is_empty());
}
