use std::sync::Arc;

use ratio::frame::{Folder, Location, Mode, Paths, Scope, Sees, SeesItem, ToolPat, ToolSet};
use ratio::{CancelToken, Limits, Outcome, Prepared, ScriptedHost, Value};

const SOURCE: &str = r#"
import std:workflow

type Review = { title: Str }

fn inspect(label: Str) -> Untrusted<Review> {
  workflow.agent({
    run: "guard", phase: "exercise", label, profile: "critic", access: read,
  }, |opts| agents.delegate_as::<Review>("review the example", opts: opts))
}

fn in_run<T>(body: fn() -> T) -> T {
  workflow.run({
    tools: ["spawn_agent", "await_tasks"],
    permissions: { mode: plan, paths: ["/work/docs"], location: local },
    sees: { agents: false, secrets: false },
  }, || {
    workflow.phase("guard", "exercise")
    body()
  })
}

fn branches() -> [Result<Int>] {
  in_run(|| workflow.parallel([
    || {
      let _ = inspect("branch one")
      1
    },
    || {
      let _ = inspect("branch two")
      2
    },
  ]))
}

fn stages() -> [Result<Int>] {
  in_run(|| workflow.pipeline([1, 2], [
    |item| {
      let _ = inspect("first {item}")
      item
    },
    |item| {
      let _ = inspect("second {item}")
      item + 10
    },
  ]))
}

fn rounds() -> Int {
  in_run(|| workflow.loop_until_dry::<Int>(0, |index, previous| {
    let _ = inspect("round {index}")
    { state: previous + 1, added: 0 }
  }, max_rounds: 3, dry_after: 2))
}

fn accept_lens(items: [Str]) -> [Bool] {
  let _ = inspect("accept lens")
  [item == "split" for item in items]
}

fn reject_lens(items: [Str]) -> [Bool] {
  let _ = inspect("reject lens")
  [item != "split" for item in items]
}

fn arbiter(items: [workflow.Disagreement<Str>]) -> [Bool] {
  let _ = inspect("arbiter")
  [entry.item == "split" for entry in items]
}

fn verification() -> [workflow.Verdict<Str>] {
  in_run(|| workflow.adversarial_verify(["split"], [accept_lens, reject_lens], arbiter))
}

fn panel() -> [workflow.Ranked<Str>] {
  in_run(|| workflow.judge_panel(["candidate"], [
    |items| {
      let _ = inspect("first judge")
      [0.25]
    },
    |items| {
      let _ = inspect("second judge")
      [0.75]
    },
  ]))
}

fn completeness() -> [Str] {
  in_run(|| workflow.completeness_critic(["coverage"], ["title"], |notes, titles| {
    let _ = inspect("critic")
    if notes[0] == "coverage" and titles[0] == "title" { ["split"] } else { [] }
  }, [accept_lens, reject_lens], arbiter))
}

fn sweep() -> [Str] {
  in_run(|| workflow.multi_modal_sweep(["documentation", "tests"], |mode| {
    let _ = inspect("sweep {mode}")
    [mode]
  }, |finding| {
    workflow.log("guard", "key {finding}")
    "shared"
  }))
}
"#;

struct Case {
    entry: &'static str,
    answer: &'static str,
    reports: &'static [&'static str],
    logs: &'static [&'static str],
}

const CASES: &[Case] = &[
    Case {
        entry: "branches",
        answer: r#"[{"kind":"ok","value":1},{"kind":"ok","value":2}]"#,
        reports: &["branch one", "branch two"],
        logs: &[],
    },
    Case {
        entry: "stages",
        answer: r#"[{"kind":"ok","value":11},{"kind":"ok","value":12}]"#,
        reports: &["first 1", "first 2", "second 1", "second 2"],
        logs: &[],
    },
    Case {
        entry: "rounds",
        answer: "2",
        reports: &["round 1", "round 2"],
        logs: &[],
    },
    Case {
        entry: "verification",
        answer: r#"[{"accepted":true,"item":"split"}]"#,
        reports: &["accept lens", "arbiter", "reject lens"],
        logs: &[],
    },
    Case {
        entry: "panel",
        answer: r#"[{"item":"candidate","score":0.5}]"#,
        reports: &["first judge", "second judge"],
        logs: &[],
    },
    Case {
        entry: "completeness",
        answer: r#"["split"]"#,
        reports: &["accept lens", "arbiter", "critic", "reject lens"],
        logs: &[],
    },
    Case {
        entry: "sweep",
        answer: r#"["documentation"]"#,
        reports: &["sweep documentation", "sweep tests"],
        logs: &["key documentation", "key tests"],
    },
];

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

fn run_case(program: &Arc<Prepared>, case: &Case) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.enable_scope_trace();
    for index in 0..case.reports.len() {
        host.op(
            "agents.spawn_as",
            Ok(Value::text(&format!("report-{index}"))),
        );
        host.op(
            "agents.join_as",
            Ok(Value::json_from_str(r#"{"title":"example"}"#, ratio::Labels::NONE).unwrap()),
        );
    }
    host.load(program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", case.entry).unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    match ratio::block_on(evaluation).outcome {
        Outcome::Returned(answer) => assert_eq!(
            ratio::interp::to_json_text(program, &answer),
            case.answer,
            "{}",
            case.entry,
        ),
        Outcome::Raised(error) => panic!(
            "{}: {}: {:?}",
            case.entry,
            error.kind(program),
            error.message()
        ),
    }
    host
}

fn assert_reached(program: &Prepared, case: &Case, host: &ScriptedHost) {
    let operations = host.operations();
    let mut titles: Vec<_> = operations
        .iter()
        .filter(|op| &*op.builtin == "agents.spawn_as")
        .map(|op| {
            op.args
                .iter()
                .find(|(name, _)| &**name == "opts")
                .unwrap()
                .1
                .field("title")
                .unwrap()
                .as_text()
                .unwrap()
                .to_owned()
        })
        .collect();
    titles.sort_unstable();
    let joins = operations
        .iter()
        .filter(|op| &*op.builtin == "agents.join_as")
        .count();
    assert_eq!(titles, case.reports, "{}", case.entry);
    assert_eq!(joins, case.reports.len(), "{}", case.entry);
    assert_eq!(operations.len(), 2 * case.reports.len(), "{}", case.entry);

    let events: Vec<_> = host
        .events()
        .iter()
        .map(|event| {
            let (_, data) = event
                .args
                .iter()
                .find(|(name, _)| &**name == "data")
                .unwrap();
            ratio::interp::to_json_text(program, data)
        })
        .collect();
    let delivered = |marker: &str| events.iter().filter(|event| event.contains(marker)).count();
    assert_eq!(delivered(r#""kind":"phase""#), 1, "{}", case.entry);
    assert_eq!(
        delivered(r#""kind":"agent_started""#),
        case.reports.len(),
        "{}",
        case.entry
    );
    assert_eq!(
        delivered(r#""status":"done""#),
        case.reports.len(),
        "{}",
        case.entry
    );
    for log in case.logs {
        assert_eq!(
            delivered(&format!(r#""text":"{log}""#)),
            1,
            "{}",
            case.entry
        );
    }
    assert_eq!(events.len(), 1 + 2 * case.reports.len() + case.logs.len());
}

fn assert_run_scope(scope: &Scope, context: &str) {
    let expected_tools =
        ToolSet::of(["spawn_agent", "await_tasks"].map(|tool| ToolPat::parse(tool).unwrap()));
    let expected_paths =
        Paths::Within([Folder::parse("/work/docs").unwrap()].into_iter().collect());
    let expected_sees = Sees::ALL.without(SeesItem::Agents).without(SeesItem::Secrets);
    assert_eq!(scope.tools, expected_tools, "{context}");
    assert_eq!(scope.paths, expected_paths, "{context}");
    assert_eq!(scope.mode, Mode::Plan, "{context}");
    assert_eq!(scope.sees, expected_sees, "{context}");
    assert_eq!(scope.location, Location::Local, "{context}");
}

fn assert_effect_scopes(case: &Case, host: &ScriptedHost) {
    let trace = host.scope_trace();
    // The deliberately narrower run is the first plan-mode frame in this session.
    let run = trace
        .iter()
        .find(|entry| entry.action == "open_frame" && entry.scope.mode == Mode::Plan)
        .unwrap_or_else(|| panic!("{}: the run frame was not opened", case.entry));
    assert_run_scope(&run.scope, case.entry);

    let effect_count = |action: &str| trace.iter().filter(|entry| entry.action == action).count();
    assert_eq!(
        effect_count("agents.spawn_as"),
        case.reports.len(),
        "{}",
        case.entry
    );
    assert_eq!(
        effect_count("agents.join_as"),
        case.reports.len(),
        "{}",
        case.entry
    );
    let events = host.events();
    assert_eq!(
        effect_count("session.emit"),
        events.len(),
        "{}",
        case.entry
    );
    for event in events {
        assert_eq!(&*event.key.frame, run.path.as_str(), "{}", case.entry);
    }
    for entry in trace.iter().filter(|entry| entry.action != "open_frame") {
        let context = format!("{}: {} at {}", case.entry, entry.action, entry.path);
        assert_eq!(entry.path, run.path, "{context}");
        assert_run_scope(&entry.scope, &context);
    }
}

#[test]
fn workflow_callbacks_reach_the_host_with_the_run_scope() {
    let program = prepared();
    for case in CASES {
        let host = run_case(&program, case);
        assert_reached(&program, case, &host);
        assert_effect_scopes(case, &host);
    }
}
