//! `context.scope_open`, `scope_close`, `recall`, `cull_candidates` and `cull` (host API 13).

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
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
fn fallback() -> Str {
  try { context.scope_open("t") } catch e { "fallback" }
}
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

struct Sink;

impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct Unused;

impl Resolver for Unused {}

/// Runs `fallback` with `tape` around `host`.
fn run_taped(host: &Arc<ScriptedHost>, tape: Arc<TapeHost>) -> String {
    let p = support::prepared(SRC);
    let entry = p.find("main.ratio", "fallback").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(tape as Arc<dyn Tape>);
    match &ratio_eval::block_on(eval).outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(&p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(&p), e.message().unwrap_or_default()),
    }
}

/// A caught refusal is on the tape: it replays on a host with or without scopes, and resumes.
#[test]
fn a_caught_refusal_replays_and_resumes() {
    let host = |scopes: bool| {
        let p = support::prepared(SRC);
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        host.load(&p);
        if !scopes {
            host.refuse_scoped_context();
        }
        host
    };
    let live = host(false);
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    assert_eq!(run_taped(&live, Arc::clone(&tape)), "\"fallback\"");
    let text = tape.tape();
    for scopes in [false, true] {
        let other = host(scopes);
        let replay = TapeHost::replay(
            Arc::clone(&other) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("a recording");
        assert_eq!(run_taped(&other, Arc::new(replay)), "\"fallback\"");
        assert!(other.ops_seen().is_empty());

        let prefix = text
            .lines()
            .take_while(|line| !line.starts_with("{\"end\":"))
            .collect::<Vec<_>>()
            .join("\n");
        let other = host(scopes);
        let resume = TapeHost::resume(
            Arc::clone(&other) as Arc<dyn Host>,
            &prefix,
            ResumeOptions {
                redaction_key: [7; 32],
                mode: RecordMode::Default,
                since_start: std::time::Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(Sink),
            Arc::new(Unused),
        )
        .expect("a prefix");
        assert_eq!(run_taped(&other, Arc::new(resume)), "\"fallback\"");
        assert!(other.ops_seen().is_empty());
    }
}
