use std::sync::Arc;

use ratio::frame::{Caps, Scope};
use ratio::{CancelToken, Limits, Outcome, Prepared, ScriptedHost, Value};

const SOURCE: &str = r#"
import std:workflow

fn run_parallel() -> [Result<Int>] {
  workflow.parallel([|| 3, || { raise fail("broken", "branch failed") }, || 7])
}
fn run_pipeline() -> [Result<Int>] {
  workflow.pipeline([1, 2], [
    |x| {
      if x == 2 { time.sleep(1s) }
      workflow.log("run", "first {x}")
      x
    },
    |x| {
      workflow.log("run", "second {x}")
      x + 10
    },
  ])
}
fn rounds() -> [Int] {
  workflow.loop_until_dry::<[Int]>([], |i, previous| {
    {state: previous + [i], added: if i == 2 { 1 } else { 0 }}
  }, max_rounds: 8, dry_after: 2)
}
fn budget() -> FrameLimits { workflow.run({}, || meta.limits()) }
fn lower_width() -> FrameLimits { workflow.run({limit: 2}, || meta.limits()) }
fn lower_tokens() -> FrameLimits { workflow.run({budget: {tokens: 1000}}, || meta.limits()) }
fn lower_wall() -> FrameLimits { workflow.run({budget: {wall: 1m}}, || meta.limits()) }
fn raised() -> FrameLimits {
  workflow.run({budget: {tokens: 3_000_000, wall: 5h}}, || meta.limits())
}
fn nested_raise() -> FrameLimits {
  workflow.run({}, || workflow.run({limit: 12, budget: {tokens: 3_000_000, wall: 5h}}, || {
    meta.limits()
  }))
}
fn hold(index: Int) -> Int {
  workflow.log("run", "start {index}")
  time.sleep(200ms)
  workflow.log("run", "end {index}")
  index
}
fn nine_ready() -> [Result<Int>] {
  workflow.run({}, || workflow.pipeline([0, 1, 2, 3, 4, 5, 6, 7, 8], [hold], limit: 9))
}
fn start(count: Int) -> Int {
  for index in 1..=count {
    let _ = agents.spawn("task {index}")
  }
  count
}
fn default_agents_parallel() -> [Result<Int>] {
  workflow.run({}, || workflow.parallel([|| start(33), || start(33)]))
}
fn default_agents() -> [Result<Int>] {
  workflow.run({}, || workflow.parallel([|| start(65)]))
}
fn lower_agents() -> [Result<Int>] {
  workflow.run({max_agents: 2}, || workflow.parallel([|| start(3)]))
}
type Review = { title: Str }
fn review() -> Untrusted<Review> {
  workflow.phase("run", "inspect")
  workflow.log("run", "review starting")
  workflow.agent({
    run: "run", phase: "inspect", label: "runtime", profile: "critic",
    tier: strong, access: write, budget: { tokens: 2000 },
  }, |opts| agents.delegate_as::<Review>("review the source", opts: opts))
}
fn votes_a(items: [Str]) -> [Bool] {
  workflow.log("run", "lens A saw {items.len()}")
  [item != "reject" for item in items]
}
fn votes_b(items: [Str]) -> [Bool] {
  workflow.log("run", "lens B saw {items.len()}")
  [item == "accept" for item in items]
}
fn arbitrate(batch: [workflow.Disagreement<Str>]) -> [Bool] {
  workflow.log("run", "arbiter saw {batch.len()}")
  [entry.item == "split" for entry in batch]
}
fn verification() -> [workflow.Verdict<Str>] {
  workflow.adversarial_verify(["accept", "split", "reject"], [votes_a, votes_b], arbitrate)
}
fn scores() -> [workflow.Ranked<Str>] {
  workflow.judge_panel(["A", "B"], [
    |items| [0.1, 0.9],
    |items| [0.5, 0.1],
    |items| [0.6, 0.3],
  ])
}
fn coverage() -> [Str] {
  workflow.completeness_critic(["coverage-note"], ["existing-title"], |notes, titles| {
    workflow.log("run", "{notes[0]} and {titles[0]}")
    ["split", "reject"]
  }, [votes_a, votes_b], arbitrate)
}
fn modes() -> [Str] {
  workflow.multi_modal_sweep(["documentation", "tests"], |mode| {
    workflow.log("run", mode)
    [mode, "shared"]
  }, |finding| finding)
}
fn capped() -> [Result<Untrusted<Review>>] {
  workflow.run({max_agents: 2}, || {
    let _ = agents.delegate_as::<Review>("first")
    with { max_agents: 50 } {
      workflow.parallel([
        || agents.delegate_as::<Review>("parallel one"),
        || agents.delegate_as::<Review>("parallel two"),
      ])
    }
  })
}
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

fn run(p: &Arc<Prepared>, name: &str, host: &Arc<ScriptedHost>) -> Value {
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
    match ratio::block_on(eval).outcome {
        Outcome::Returned(answer) => answer,
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(p), error.message()),
    }
}

#[test]
fn parallel_settles_a_failure_and_returns_siblings_in_order() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let value = ratio::interp::to_json_text(&p, &run(&p, "run_parallel", &host));
    assert!(
        value.starts_with(r#"[{"kind":"ok","value":3},{"kind":"err","#),
        "{value}"
    );
    assert!(value.ends_with(r#",{"kind":"ok","value":7}]"#), "{value}");
}

#[test]
fn an_item_enters_its_second_stage_while_a_sibling_is_still_in_its_first() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let value = ratio::interp::to_json_text(&p, &run(&p, "run_pipeline", &host));
    assert_eq!(
        value,
        r#"[{"kind":"ok","value":11},{"kind":"ok","value":12}]"#
    );
    let messages: Vec<String> = host
        .events()
        .iter()
        .map(|event| {
            let data = event.args.iter().find(|(key, _)| &**key == "data").unwrap();
            ratio::interp::to_json_text(&p, &data.1)
        })
        .collect();
    let second = messages
        .iter()
        .position(|s| s.contains("second 1"))
        .unwrap();
    let first = messages.iter().position(|s| s.contains("first 2")).unwrap();
    assert!(second < first, "{messages:?}");
}

#[test]
fn the_workflow_carries_options_and_emits_progress() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op("agents.spawn_as", Ok(Value::text("review-1")));
    host.op(
        "agents.join_as",
        Ok(Value::json_from_str(r#"{"title":"one"}"#, ratio::Labels::NONE).unwrap()),
    );
    let report = run(&p, "review", &host);
    assert_eq!(report.field("title").unwrap().as_text(), Some("one"));
    let ops = host.operations();
    let req = ops[0]
        .args
        .iter()
        .find(|(key, _)| &**key == "opts")
        .unwrap();
    let data = ratio::interp::to_json_text(&p, &req.1);
    for required in [
        "doctrine:critic",
        "\"strong\"",
        "\"write\"",
        "wf:run",
        "phase:inspect",
        "label:runtime",
        "\"tokens\":2000",
    ] {
        assert!(data.contains(required), "{required} in {data}");
    }
    let events: Vec<String> = host
        .events()
        .iter()
        .map(|event| {
            let (_, value) = event.args.iter().find(|(key, _)| &**key == "data").unwrap();
            ratio::interp::to_json_text(&p, value)
        })
        .collect();
    assert_eq!(events.len(), 4);
    assert_eq!(
        events,
        [
            r#"{"kind":"phase","phase":"inspect","run":"run","schema":"workflow.event/1"}"#,
            r#"{"kind":"log","run":"run","schema":"workflow.event/1","text":"review starting"}"#,
            r#"{"kind":"agent_started","label":"runtime","phase":"inspect","profile":"critic","run":"run","schema":"workflow.event/1"}"#,
            r#"{"kind":"agent_finished","label":"runtime","phase":"inspect","profile":"critic","run":"run","schema":"workflow.event/1","status":"done"}"#,
        ]
    );
}

#[test]
fn dry_rounds_must_be_consecutive_and_the_run_opens_a_finite_scope() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let value = ratio::interp::to_json_text(&p, &run(&p, "rounds", &host));
    assert_eq!(value, "[1,2,3,4]");
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let frame = ratio::interp::to_json_text(&p, &run(&p, "budget", &host));
    assert!(
        frame.contains(r#""wall":"4h""#)
            && frame.contains(r#""width":16"#)
            && frame.contains(r#""tokens":2000000"#),
        "{frame}"
    );
    let host = Arc::new(ScriptedHost::new(
        "turn",
        Scope {
            budget: Caps {
                wall: Some(480_000_000),
                ..Caps::NONE
            },
            ..Scope::session()
        },
    ));
    let inherited = ratio::interp::to_json_text(&p, &run(&p, "budget", &host));
    assert!(inherited.contains(r#""wall":"8m""#), "{inherited}");
}

#[test]
fn run_limits_take_an_explicit_value_within_the_enclosing_run() {
    let p = prepared();
    for (entry, expected) in [
        ("lower_width", r#""width":2"#),
        ("lower_tokens", r#""tokens":1000"#),
        ("lower_wall", r#""wall":"1m""#),
        ("raised", r#""tokens":3000000"#),
        ("raised", r#""wall":"5h""#),
        ("nested_raise", r#""tokens":2000000"#),
        ("nested_raise", r#""wall":"4h""#),
        ("nested_raise", r#""width":16"#),
    ] {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        let limits = ratio::interp::to_json_text(&p, &run(&p, entry, &host));
        assert!(limits.contains(expected), "{entry}: {limits}");
    }
}

#[test]
fn run_starts_the_ninth_ready_branch_only_after_one_ends() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let _ = run(&p, "nine_ready", &host);
    let events = event_payloads(&p, &host);
    assert_eq!(events.len(), 18, "{events:?}");
    let (mut running, mut peak) = (0_i32, 0);
    for event in &events {
        running += if event.contains("start ") { 1 } else { -1 };
        peak = peak.max(running);
    }
    assert_eq!(peak, 8, "{events:?}");
    let ninth = events.iter().position(|e| e.contains("start 8"));
    let first_end = events.iter().position(|e| e.contains("end "));
    assert!(first_end < ninth, "{events:?}");
}

#[test]
fn run_refuses_the_agent_start_past_its_total() {
    let p = prepared();
    for (entry, total) in [
        ("default_agents", 64),
        ("default_agents_parallel", 64),
        ("lower_agents", 2),
    ] {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        for index in 0..total {
            host.op("agents.spawn", Ok(Value::text(&format!("task-{index}"))));
        }
        let settled = ratio::interp::to_json_text(&p, &run(&p, entry, &host));
        assert!(
            settled.contains(r#""which":"agents""#),
            "{entry}: {settled}"
        );
        let started = host
            .operations()
            .iter()
            .filter(|op| &*op.builtin == "agents.spawn")
            .count();
        assert_eq!(started, total, "{entry}");
    }
}

#[test]
fn lenses_receive_batches_and_one_arbiter_receives_disagreements() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let verdicts = run(&p, "verification", &host);
    let shown = ratio::interp::to_json_text(&p, &verdicts);
    assert_eq!(
        shown,
        r#"[{"accepted":true,"item":"accept"},{"accepted":true,"item":"split"},{"accepted":false,"item":"reject"}]"#
    );
    let events = event_payloads(&p, &host);
    assert_eq!(events.len(), 3);
    for expected in ["lens A saw 3", "lens B saw 3", "arbiter saw 1"] {
        assert!(events.iter().any(|e| e.contains(expected)), "{events:?}");
    }
}

#[test]
fn scores_are_ranked_by_medians_in_code() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let ranked = run(&p, "scores", &host);
    assert_eq!(
        ratio::interp::to_json_text(&p, &ranked),
        r#"[{"item":"A","score":0.5},{"item":"B","score":0.3}]"#
    );
}

#[test]
fn the_completeness_critic_receives_coverage_and_titles_then_uses_verification() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let findings = run(&p, "coverage", &host);
    assert_eq!(ratio::interp::to_json_text(&p, &findings), r#"["split"]"#);
    let events = event_payloads(&p, &host);
    assert_eq!(events.len(), 4);
    for expected in [
        "coverage-note and existing-title",
        "lens A saw 2",
        "lens B saw 2",
        "arbiter saw 1",
    ] {
        assert!(events.iter().any(|e| e.contains(expected)), "{events:?}");
    }
}

#[test]
fn sweep_calls_each_mode_once_and_deduplicates_by_key() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let findings = run(&p, "modes", &host);
    assert_eq!(
        ratio::interp::to_json_text(&p, &findings),
        r#"["documentation","shared","tests"]"#
    );
    let events = event_payloads(&p, &host);
    assert_eq!(events.len(), 2);
}

fn event_payloads(p: &Prepared, host: &ScriptedHost) -> Vec<String> {
    host.events()
        .iter()
        .map(|event| {
            let (_, value) = event
                .args
                .iter()
                .find(|(name, _)| &**name == "data")
                .unwrap();
            ratio::interp::to_json_text(p, value)
        })
        .collect()
}

#[test]
fn the_agent_budget_is_shared_by_parallel_branches_and_cannot_be_widened() {
    let p = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    for id in ["first", "second"] {
        host.op("agents.spawn_as", Ok(Value::text(id)));
        host.op(
            "agents.join_as",
            Ok(Value::json_from_str(r#"{"title":"ok"}"#, ratio::Labels::NONE).unwrap()),
        );
    }
    host.load(&p);
    let eval = ratio::evaluate_with(
        Arc::clone(&p),
        p.find_root("main.ratio", "capped").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    let Outcome::Returned(settled) = ratio::block_on(eval).outcome else {
        panic!("the workflow settles the budget error at its branch barrier")
    };
    let settled = ratio::interp::to_json_text(&p, &settled);
    assert!(settled.contains(r#""which":"agents""#), "{settled}");
    assert_eq!(
        host.operations()
            .iter()
            .filter(|op| &*op.builtin == "agents.spawn_as")
            .count(),
        2
    );
}
