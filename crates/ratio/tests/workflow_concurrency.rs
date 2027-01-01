use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Wake, Waker};

use ratio::frame::Scope;
use ratio::{CancelToken, Limits, Outcome, Prepared, ScriptedHost};

const SOURCE: &str = r#"
import std:workflow

fn work(index: Int) -> Int {
  workflow.log("run", "start {index}")
  time.sleep(100ms)
  workflow.log("run", "end {index}")
  index
}

fn default_parallel() -> [Result<Int>] {
  workflow.parallel([
    || work(0), || work(1), || work(2), || work(3), || work(4),
    || work(5), || work(6), || work(7), || work(8), || work(9),
  ])
}

fn inherited_run_width() -> [Result<Int>] {
  workflow.run({}, || workflow.parallel([
    || work(0), || work(1), || work(2), || work(3), || work(4),
    || work(5), || work(6), || work(7), || work(8), || work(9),
  ], limit: 16))
}

fn narrow_parallel() -> [Result<Int>] {
  workflow.parallel([
    || work(0), || work(1), || work(2), || work(3), || work(4),
    || work(5), || work(6), || work(7), || work(8), || work(9),
  ], limit: 2)
}

fn empty_parallel() -> [Result<Int>] { workflow.parallel([]) }
fn empty_pipeline() -> [Result<Int>] { workflow.pipeline([], [|index| work(index)]) }
fn invalid_limit() -> [Result<Int>] {
  workflow.parallel([|| { workflow.log("run", "must not start"); 1 }], limit: 0)
}
"#;

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("workflow_width").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let loaded = ratio::Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&ratio::QualifiedName::parse("user:workflow_width").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn evaluate(
    program: &Arc<Prepared>,
    entry: &str,
    host: &Arc<ScriptedHost>,
    cancel: CancelToken,
) -> Outcome {
    host.load(program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", entry).unwrap(),
        vec![],
        Limits::default(),
        cancel,
        &host.session(),
        Arc::clone(host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    ratio::block_on(evaluation).outcome
}

fn event_payloads(program: &Prepared, host: &ScriptedHost) -> Vec<String> {
    host.events()
        .iter()
        .map(|event| {
            let (_, data) = event
                .args
                .iter()
                .find(|(name, _)| &**name == "data")
                .unwrap();
            ratio::interp::to_json_text(program, data)
        })
        .collect()
}

fn assert_all_start_before_end(events: &[String]) {
    let starts: Vec<_> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.contains("start "))
        .map(|(index, _)| index)
        .collect();
    let first_end = events
        .iter()
        .position(|event| event.contains("end "))
        .expect("each started branch eventually ends");
    assert_eq!(starts.len(), 10, "{events:?}");
    assert!(starts.iter().all(|index| *index < first_end), "{events:?}");
}

#[test]
fn omitted_parallel_limit_overlaps_more_than_four_branches_and_preserves_order() {
    let program = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Returned(result) =
        evaluate(&program, "default_parallel", &host, CancelToken::new())
    else {
        panic!("parallel should settle the branches")
    };
    assert_eq!(
        ratio::interp::to_json_text(&program, &result),
        r#"[{"kind":"ok","value":0},{"kind":"ok","value":1},{"kind":"ok","value":2},{"kind":"ok","value":3},{"kind":"ok","value":4},{"kind":"ok","value":5},{"kind":"ok","value":6},{"kind":"ok","value":7},{"kind":"ok","value":8},{"kind":"ok","value":9}]"#
    );
    assert_all_start_before_end(&event_payloads(&program, &host));
}

#[test]
fn omitted_run_width_inherits_the_session_width_above_the_old_eight_branch_cap() {
    let program = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Returned(_) = evaluate(&program, "inherited_run_width", &host, CancelToken::new())
    else {
        panic!("parallel should settle the branches")
    };
    assert_all_start_before_end(&event_payloads(&program, &host));
}

#[test]
fn explicit_parallel_limit_narrows_concurrency_without_reordering_results() {
    let program = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Returned(result) =
        evaluate(&program, "narrow_parallel", &host, CancelToken::new())
    else {
        panic!("parallel should settle the branches")
    };
    assert_eq!(
        ratio::interp::to_json_text(&program, &result),
        r#"[{"kind":"ok","value":0},{"kind":"ok","value":1},{"kind":"ok","value":2},{"kind":"ok","value":3},{"kind":"ok","value":4},{"kind":"ok","value":5},{"kind":"ok","value":6},{"kind":"ok","value":7},{"kind":"ok","value":8},{"kind":"ok","value":9}]"#
    );
    let events = event_payloads(&program, &host);
    let (mut running, mut peak) = (0_i32, 0_i32);
    for event in &events {
        running += if event.contains("start ") { 1 } else { -1 };
        peak = peak.max(running);
    }
    assert_eq!(peak, 2, "{events:?}");
}

#[test]
fn empty_inputs_return_empty_results_and_invalid_width_fails_before_branch_effects() {
    let program = prepared();
    for entry in ["empty_parallel", "empty_pipeline"] {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        let Outcome::Returned(value) = evaluate(&program, entry, &host, CancelToken::new()) else {
            panic!("{entry} should return an empty result")
        };
        assert_eq!(
            ratio::interp::to_json_text(&program, &value),
            "[]",
            "{entry}"
        );
        assert!(host.events().is_empty(), "{entry} started a callback");
        assert!(host.operations().is_empty(), "{entry} dispatched host work");
    }

    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Raised(error) = evaluate(&program, "invalid_limit", &host, CancelToken::new())
    else {
        panic!("zero width must be rejected")
    };
    assert_eq!(error.kind(&program), "Invalid");
    assert!(host.events().is_empty(), "invalid width ran its branch");
    assert!(
        host.operations().is_empty(),
        "invalid width dispatched work"
    );
}

struct NoopWake;

impl Wake for NoopWake {
    fn wake(self: Arc<Self>) {}
}

#[test]
fn cancellation_stops_sleeping_parallel_callbacks_before_their_completion_effects() {
    let program = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(&program);
    let cancel = CancelToken::new();
    let evaluation = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "default_parallel").unwrap(),
        vec![],
        Limits::default(),
        cancel.clone(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    let mut evaluation = Box::pin(evaluation);
    let waker = Waker::from(Arc::new(NoopWake));
    let mut context = Context::from_waker(&waker);
    assert!(evaluation.as_mut().poll(&mut context).is_pending());
    cancel.cancel();
    assert!(matches!(
        ratio::block_on(evaluation).outcome,
        Outcome::Raised(_)
    ));
    let events = event_payloads(&program, &host);
    assert!(
        events.iter().any(|event| event.contains("start ")),
        "{events:?}"
    );
    assert!(
        !events.iter().any(|event| event.contains("end ")),
        "{events:?}"
    );
}
