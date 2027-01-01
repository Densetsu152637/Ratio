//! Typed spawn context crosses the host boundary without becoming report or diagnostic text.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const SOURCE: &str = r#"
import std:workflow

type Report = { title: Str }

fn spawn(context: SpawnContext) -> Untrusted<Report> {
  agents.delegate_as::<Report>("inspect selected context", opts: { context })
}
fn fanout(context: SpawnContext) -> [TaskReport] {
  agents.map(["one", "two", "three"], opts: { context })
}
fn capped(context: SpawnContext) -> [TaskReport] {
  workflow.run({max_agents: 2}, || agents.map(["one", "two", "three"], opts: { context }))
}
"#;

fn prepared() -> Arc<Prepared> {
    support::prepared(SOURCE)
}

fn role(p: &Prepared, name: &str) -> Value {
    p.enum_value("Role", name, None).expect("native role")
}

fn message(p: &Prepared, role_name: &str, text: &str, call: bool, result_id: Option<&str>, labels: Labels) -> Value {
    let calls = if call {
        vec![Value::record(vec![
            ("id", Value::text("lookup-17")),
            ("name", Value::text("lookup")),
            ("arguments", Value::text("{}")),
        ]).expect("tool call")]
    } else { Vec::new() };
    Value::record(vec![
        ("role", role(p, role_name)),
        ("text", Value::text(text).with_labels(labels)),
        ("images", Value::list(Vec::new()).expect("images")),
        ("tool_calls", Value::list(calls).expect("calls")),
        ("tool_call_id", result_id.map_or_else(Value::none, Value::text)),
    ]).expect("quote")
}

fn transcript(p: &Prepared, text: &str, labels: Labels) -> Value {
    Value::list(vec![
        message(p, "user", "Question", false, None, Labels::NONE),
        message(p, "assistant", "Searching", true, None, labels),
        message(p, "tool", "Found", false, Some("lookup-17"), Labels::NONE),
        message(p, "assistant", text, false, None, Labels::NONE),
    ]).expect("transcript")
}

fn excerpt(p: &Prepared, text: &str, labels: Labels) -> Value {
    let payload = Value::record(vec![("transcript", transcript(p, text, labels))]).expect("excerpt payload");
    p.enum_value("SpawnContext", "Excerpt", Some(payload)).expect("typed excerpt")
}

fn run(p: &Arc<Prepared>, name: &str, host: &Arc<ScriptedHost>, context: Value) -> Outcome {
    host.load(p);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p), p.find("main.ratio", name).expect("entry"), vec![context],
        Limits::default(), CancelToken::new(), &host.session(), Arc::clone(host) as Arc<dyn Host>,
    ).expect("starts");
    ratio_eval::block_on(eval).outcome
}

fn spawn_reply(host: &ScriptedHost) {
    host.op("agents.spawn_as", Ok(Value::text("task-1")));
    host.op("agents.join_as", Ok(Value::json_from_str(r#"{"title":"ok"}"#, Labels::NONE).unwrap()));
}

fn context_seen(host: &ScriptedHost, builtin: &str) -> Value {
    let operation = host.operations().into_iter().find(|op| &*op.builtin == builtin).expect("spawn operation reached host");
    let opts = operation.args.iter().find(|(name, _)| &**name == "opts").map(|(_, value)| value).expect("typed spawn opts");
    opts.field("context").expect("context remains in opts")
}

fn same_value_without_printing(left: &Value, right: &Value) -> bool {
    format!("{left:?}") == format!("{right:?}")
}

#[test]
fn excerpt_reaches_typed_spawn_with_order_pairing_and_labels_intact() {
    let p = prepared();
    let context = excerpt(&p, "UNIQUE_CONTEXT_SENTINEL_7421", Labels::NONE);
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    spawn_reply(&host);
    assert!(matches!(run(&p, "spawn", &host, context.clone()), Outcome::Returned(_)));
    let observed = context_seen(&host, "agents.spawn_as");
    assert!(same_value_without_printing(&context, &observed), "host receives the exact typed excerpt, role order, tool pair, labels and provenance");
    assert!(observed.quick().is_empty(), "the unlabelled excerpt stays unlabelled at the host boundary");
    let wire = ratio_eval::to_json_text(&p, &observed);
    assert!(wire.contains("excerpt"));
    assert!(wire.contains("UNIQUE_CONTEXT_SENTINEL_7421"));
    assert!(wire.find("Searching").unwrap() < wire.find("Found").unwrap());
}

#[test]
fn fresh_context_is_a_distinct_typed_request() {
    let p = prepared();
    let context = p.enum_value("SpawnContext", "Fresh", None).expect("Fresh context");
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    spawn_reply(&host);
    assert!(matches!(run(&p, "spawn", &host, context.clone()), Outcome::Returned(_)));
    assert!(same_value_without_printing(&context, &context_seen(&host, "agents.spawn_as")), "Fresh remains explicit at the host boundary");
}

#[test]
fn map_forwards_one_exact_excerpt_and_budget_refusal_precedes_host_effects() {
    let p = prepared();
    let context = excerpt(&p, "FANOUT_CONTEXT_SENTINEL_9182", Labels::NONE);
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op("agents.map", Ok(Value::list(Vec::new()).unwrap()));
    assert!(matches!(run(&p, "fanout", &host, context.clone()), Outcome::Returned(_)));
    let observed = context_seen(&host, "agents.map");
    assert!(same_value_without_printing(&context, &observed), "all briefs are submitted with the same exact context snapshot");

    let capped = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let context = p.enum_value("SpawnContext", "Fresh", None).unwrap();
    let Outcome::Raised(error) = run(&p, "capped", &capped, context) else { panic!("map exceeds the frame's total-agent budget"); };
    assert_eq!(error.kind(&p), "Budget");
    assert!(capped.operations().is_empty(), "the entire known map count is refused before host effects");
}

#[test]
fn secret_excerpt_is_refused_before_the_host_sees_spawn() {
    let p = prepared();
    let context = excerpt(&p, "PRIVATE_CONTEXT_SENTINEL_5510", Labels::source(0));
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Raised(error) = run(&p, "spawn", &host, context) else { panic!("secret context is refused"); };
    assert_eq!(error.kind(&p), "Denied");
    assert_eq!(error.denied_by(&p).as_deref(), Some("secrecy"));
    assert!(host.operations().is_empty(), "secret context does not reach provider-facing operations");
    assert!(!format!("{:?}", error.message()).contains("PRIVATE_CONTEXT_SENTINEL_5510"), "diagnostics never expose transcript text");
}
