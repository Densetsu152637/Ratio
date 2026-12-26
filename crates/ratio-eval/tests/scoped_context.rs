//! `context.scope_open`, `scope_close`, `recall`, `cull_candidates` and `cull` (host API 13).

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Limits, Outcome, Value};

const SRC: &str = r#"
fn work() -> Untrusted<Str> {
  let id = context.scope_open("read the parser")
  context.scope_close(id)
  let ids = context.cull_candidates() |> list.map(fn(c: CullCandidate) -> Str { c.id })
  let culled = context.cull(ids)
  context.recall(id: id)
}
fn open() -> Str { context.scope_open("t") }
fn close() -> () { context.scope_close("1") }
fn recall() -> Untrusted<Str> { context.recall(path: "src/lib.rs") }
fn candidates() -> Int { list.len(context.cull_candidates()) }
fn cull() -> Int { context.cull(["m1"]) }
fn bare() -> Untrusted<Str> {
  let id: Str? = none
  context.recall(id: id)
}
"#;

fn run(name: &str, host: &Arc<ScriptedHost>) -> String {
    let p = support::prepared(SRC);
    let entry = p.find("main.ratio", name).expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn Host>,
    )
    .expect("starts");
    match &ratio_eval::block_on(eval).outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(&p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(&p), e.message().unwrap_or_default()),
    }
}

#[test]
fn a_program_uses_scopes_on_a_host_that_keeps_them() {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let candidate = Value::record(vec![
        ("id", Value::text("m1")),
        ("class", Value::text("drop")),
        ("signal", Value::text("S3")),
        ("tokens", Value::int(40)),
    ])
    .expect("a record");
    host.op("context.scope_open", Ok(Value::text("1")))
        .op("context.scope_close", Ok(Value::unit()))
        .op(
            "context.cull_candidates",
            Ok(Value::list(vec![candidate]).expect("a list")),
        )
        .op("context.cull", Ok(Value::int(1)))
        .op("context.recall", Ok(Value::text("stored")));
    assert_eq!(run("work", &host), "\"stored\"");
}

#[test]
fn a_host_without_scopes_is_never_asked() {
    for (name, builtin) in [
        ("open", "context.scope_open"),
        ("close", "context.scope_close"),
        ("recall", "context.recall"),
        ("candidates", "context.cull_candidates"),
        ("cull", "context.cull"),
    ] {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        host.refuse_scoped_context();
        let out = run(name, &host);
        assert!(out.starts_with("raise Unsupported"), "{name}: {out}");
        assert!(out.contains(builtin), "{name}: {out}");
        assert!(host.ops_seen().is_empty(), "{name} reached the host");
    }
}

/// `@one_of(id, path, query)`: the check refuses a literal call without any of them, and a
/// call whose arguments are all `none` is refused when it runs, before the host is asked.
#[test]
fn recall_needs_one_of_id_path_or_query() {
    let loaded = support::load_files(&[(
        "main.ratio",
        "fn f() -> Untrusted<Str> { context.recall(part: \"a\") }\n",
    )]);
    let found = ratio_check::check(&loaded).diagnostics;
    assert!(
        found.iter().any(|d| d.message.contains("path")),
        "{found:?}"
    );
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op("context.recall", Ok(Value::text("stored")));
    let out = run("bare", &host);
    assert!(out.starts_with("raise Invalid"), "{out}");
}
