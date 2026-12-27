use std::sync::Arc;

use ratio::frame::{Caps, Folder, Location, Mode, Paths, Scope, Sees, SeesItem, ToolPat, ToolSet};
use ratio::{CancelToken, Labels, Limits, Outcome, Prepared, ScriptedHost, Value};

const SOURCE: &str = r#"
import std:workflow

fn mark_scope() -> () { workflow.log("run", "inside workflow.run") }

fn inherited() -> () { workflow.run({}, mark_scope) }

fn narrowed() -> () {
  workflow.run({
    tools: { need: [read_file], want: [web_fetch] },
    permissions: { mode: plan, paths: ["/workspace/notes", "/outside"], location: local },
    sees: { turn: false },
  }, mark_scope)
}

fn need_tool() -> () {
  workflow.run({tools: [web_fetch]}, mark_scope)
}

fn need_plan() -> () {
  workflow.run({sees: {plan: true}}, mark_scope)
}

fn need_cloud() -> () {
  workflow.run({permissions: {location: cloud}}, mark_scope)
}

type EffectiveCaps = { width: Int, tokens: Int, tool_calls: Int }

fn caps(limit: Int) -> EffectiveCaps {
  workflow.run({limit, budget: {tokens: 2000, tool_calls: 2}}, || {
    let effective = meta.limits()
    {
      width: effective.width,
      tokens: effective.budget.tokens ?? 0,
      tool_calls: effective.budget.tool_calls ?? 0,
    }
  })
}

fn caps_above() -> EffectiveCaps { caps(12) }
fn caps_below() -> EffectiveCaps { caps(2) }

type Review = { title: Str }

fn writer(mode: PermissionMode) -> Untrusted<Review> {
  workflow.run({permissions: {mode: mode}}, || workflow.agent({
    run: "run", phase: "review", label: "writer", profile: "critic", access: write,
  }, |opts| agents.delegate_as::<Review>("review the draft", opts: opts)))
}

fn writer_in_full() -> Untrusted<Review> { writer(full) }
fn writer_in_plan() -> Untrusted<Review> { writer(plan) }
"#;

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let builtin = ratio::StdRegistry::embedded();
    let loaded = ratio::Loader::new(&registry, &builtin)
        .load(&ratio::QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn run(p: &Arc<Prepared>, name: &str, host: &Arc<ScriptedHost>) -> Outcome {
    host.load(p);
    let eval = ratio::evaluate_with(
        Arc::clone(p),
        p.find_root("main.ratio", name).unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    ratio::block_on(eval).outcome
}

fn returned(p: &Arc<Prepared>, name: &str, host: &Arc<ScriptedHost>) -> Value {
    match run(p, name, host) {
        Outcome::Returned(value) => value,
        Outcome::Raised(error) => panic!("{name}: {}: {:?}", error.kind(p), error.message()),
    }
}

fn assert_denied(p: &Arc<Prepared>, name: &str, host: &Arc<ScriptedHost>, by: &str) {
    let Outcome::Raised(error) = run(p, name, host) else {
        panic!("{name} returned despite the denied request");
    };
    assert_eq!(error.kind(p), "Denied", "{name}");
    assert_eq!(error.denied_by(p).as_deref(), Some(by), "{name}");
}

fn paths(folder: &str) -> Paths {
    Paths::Within([Folder::parse(folder).unwrap()].into_iter().collect())
}

fn restricted_scope() -> Scope {
    Scope {
        tools: ToolSet::of([
            ToolPat::parse("read_file").unwrap(),
            ToolPat::parse("grep").unwrap(),
        ]),
        mode: Mode::Ask,
        paths: paths("/workspace"),
        location: Location::Local,
        sees: Sees::NONE.with(SeesItem::Turn).with(SeesItem::State),
        ..Scope::session()
    }
}

fn traced_host(scope: Scope) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", scope));
    host.enable_scope_trace();
    host
}

fn emitted_scope(host: &ScriptedHost) -> Arc<Scope> {
    let trace = host.scope_trace();
    let event = trace
        .iter()
        .find(|entry| entry.action == "session.emit")
        .expect("workflow body must emit");
    assert!(trace.iter().any(|entry| {
        entry.action == "open_frame" && entry.path == event.path && entry.scope == event.scope
    }));
    Arc::clone(&event.scope)
}

#[test]
fn run_inherits_authority_when_options_are_omitted() {
    let p = prepared();
    let parent = restricted_scope();
    let host = traced_host(parent.clone());
    returned(&p, "inherited", &host);
    let actual = emitted_scope(&host);
    assert_eq!(actual.tools, parent.tools);
    assert_eq!(actual.mode, parent.mode);
    assert_eq!(actual.paths, parent.paths);
    assert_eq!(actual.location, parent.location);
    assert_eq!(actual.sees, parent.sees);
}

#[test]
fn run_narrows_tools_mode_paths_and_visibility() {
    let p = prepared();
    let host = traced_host(Scope {
        location: Location::Any,
        ..restricted_scope()
    });
    returned(&p, "narrowed", &host);
    let actual = emitted_scope(&host);
    assert_eq!(
        actual.tools,
        ToolSet::of([ToolPat::parse("read_file").unwrap()])
    );
    assert_eq!(actual.mode, Mode::Plan);
    assert_eq!(actual.paths, paths("/workspace/notes"));
    assert_eq!(actual.location, Location::Local);
    assert_eq!(actual.sees, Sees::NONE.with(SeesItem::State));
}

#[test]
fn unavailable_required_authority_is_denied_before_the_body() {
    let p = prepared();
    for entry in ["need_tool", "need_plan", "need_cloud"] {
        let host = traced_host(restricted_scope());
        assert_denied(&p, entry, &host, "attenuation");
        assert!(host.events().is_empty(), "{entry} entered its body");
        assert!(host.operations().is_empty(), "{entry} dispatched work");
    }
}

#[test]
fn run_meets_requested_width_and_budget_with_the_parent_caps() {
    let p = prepared();
    let parent = Scope {
        width: 3,
        budget: Caps {
            tokens: Some(1000),
            tool_calls: Some(8),
            ..Caps::NONE
        },
        ..Scope::session()
    };
    for (entry, width) in [("caps_above", 3), ("caps_below", 2)] {
        let host = traced_host(parent.clone());
        let limits = returned(&p, entry, &host);
        assert_eq!(limits.field("width").unwrap().as_int(), Some(width));
        assert_eq!(limits.field("tokens").unwrap().as_int(), Some(1000));
        assert_eq!(limits.field("tool_calls").unwrap().as_int(), Some(2));
    }
}

fn writer_host() -> Arc<ScriptedHost> {
    let host = traced_host(Scope::session());
    host.op("agents.spawn_as", Ok(Value::text("review-1")));
    host.op(
        "agents.join_as",
        Ok(Value::json_from_str(r#"{"title":"reviewed"}"#, Labels::NONE).unwrap()),
    );
    host
}

#[test]
fn plan_mode_refuses_a_writer_before_dispatch() {
    let p = prepared();
    let full = writer_host();
    let report = returned(&p, "writer_in_full", &full);
    assert_eq!(report.field("title").unwrap().as_text(), Some("reviewed"));
    assert!(
        full.scope_trace()
            .iter()
            .any(|entry| entry.action == "agents.spawn_as" && entry.scope.mode == Mode::Full)
    );

    let plan = writer_host();
    assert_denied(&p, "writer_in_plan", &plan, "mode");
    assert_eq!(emitted_scope(&plan).mode, Mode::Plan);
    assert!(plan.operations().is_empty());
}
