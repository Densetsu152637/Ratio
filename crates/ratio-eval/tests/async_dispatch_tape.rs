//! Regression guard: the opt-in async contract leaves ordinary version 10 tapes readable.

#[path = "support/async_host.rs"]
mod async_host;
mod support;

use std::future::Future;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [12; 32];

const ASYNC_SOURCE: &str = r#"
fn run() -> Int {
  let conv = context.main()
  let receipt = tools.start(conv, [{ id: "A", name: "fast", arguments: "{}" }])
  let page = tools.take(receipt.run, 0, limit: 128)
  let delivered = tools.deliver(conv, receipt.run, page.completions)
  delivered.delivered
}
"#;

const ASYNC_AWAIT_SOURCE: &str = r#"
fn run() -> Int {
  let conv = context.main()
  let receipt = tools.start(conv, [{ id: "A", name: "slow", arguments: "{}" }])
  let page = tools.await_next(receipt.run, 0)
  let delivered = tools.deliver(conv, receipt.run, page.completions)
  delivered.delivered
}
"#;

const QUEUED_START_SOURCE: &str = r#"
fn run(calls: [ToolCall]) -> Int {
  let receipt = tools.start(context.main(), calls)
  receipt.accepted.len()
}
"#;

struct WakeCount(std::sync::atomic::AtomicUsize);
impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

fn host() -> Arc<ScriptedHost> {
    Arc::new(ScriptedHost::new("turn", Scope::session()))
}

fn run(program: &Arc<Prepared>, host: &Arc<ScriptedHost>, tape: &Arc<TapeHost>) -> Outcome {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("main entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("evaluation starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(evaluation).outcome
}

#[test]
fn ordinary_v10_tape_replays_without_async_capability_or_live_operations() {
    let program = support::prepared("fn main() -> Untrusted<Str> { memory.environment() }");
    let original = host();
    original.op(
        "memory.environment",
        Ok(Value::text("recorded environment")),
    );
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));

    assert!(
        matches!(run(&program, &original, &recording), Outcome::Returned(value)
        if value.as_text() == Some("recorded environment"))
    );
    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(text.contains(r#""ev":"issue""#));

    let fresh = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&fresh) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("v10 tape loads"),
    );
    assert!(
        matches!(run(&program, &fresh, &replay), Outcome::Returned(value)
        if value.as_text() == Some("recorded environment"))
    );
    assert_eq!(replay.divergence(), None);
    assert!(
        fresh.operations().is_empty(),
        "replay must not launch live operations"
    );
}
#[test]
fn async_start_take_delivery_replay_uses_tape_without_live_tool_operations() {
    let program = support::prepared(ASYNC_SOURCE);
    let fixture = async_host::AsyncHost::new();
    let host = fixture.host_for(&program);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    let recorded = run_async(&program, &recording, &host.scripted().session());
    assert!(matches!(recorded, Outcome::Returned(value) if value.as_int() == Some(1)));
    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(text.contains(r#""ev":"issue""#));
    assert_eq!(fixture.starts().len(), 1);
    assert_eq!(
        fixture
            .deliveries()
            .iter()
            .map(|receipt| receipt.delivered)
            .sum::<u64>(),
        1
    );

    let fresh = async_host::AsyncHost::new();
    let fresh_host = fresh.host_for(&program);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&fresh_host) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("async v10 tape loads"),
    );
    let replayed = run_async(&program, &replay, &fresh_host.scripted().session());
    assert!(matches!(replayed, Outcome::Returned(value) if value.as_int() == Some(1)));
    assert_eq!(replay.divergence(), None);
    assert!(
        fresh.starts().is_empty(),
        "replay must not start live tools"
    );
    assert!(
        fresh.deliveries().is_empty(),
        "replay must not write live notices"
    );
}

#[test]
fn async_await_next_is_recorded_and_replayed_without_live_wait_dispatch() {
    let program = support::prepared(ASYNC_AWAIT_SOURCE);
    let fixture = async_host::AsyncHost::new();
    fixture.hold("A");
    let host = fixture.host_for(&program);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    let session = host.scripted().session();
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(&program),
        program.find("main.ratio", "run").expect("await tape entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&recording) as Arc<dyn Host>,
    )
    .expect("recorded await starts")
    .with_tape(Arc::clone(&recording) as Arc<dyn Tape>);
    let mut evaluation = Box::pin(evaluation);
    let wake = Waker::from(Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0))));
    let mut context = Context::from_waker(&wake);
    assert!(matches!(
        evaluation.as_mut().poll(&mut context),
        Poll::Pending
    ));
    assert_eq!(fixture.starts().len(), 1);
    assert_eq!(
        fixture.await_wake_count(),
        0,
        "the recorded await is waiting on the held ticket"
    );
    let ticket = fixture.starts()[0].accepted[0].clone();
    assert!(fixture.release(&ticket));
    assert_eq!(fixture.await_wake_count(), 1);
    assert!(
        matches!(ratio_eval::block_on(evaluation).outcome, Outcome::Returned(value) if value.as_int() == Some(1))
    );

    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(
        text.contains("tools.await_next"),
        "the tape contains the awaited host operation"
    );

    let fresh = async_host::AsyncHost::new();
    fresh.hold("A");
    let fresh_host = fresh.host_for(&program);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&fresh_host) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("await v10 tape loads"),
    );
    let fresh_session = fresh_host.scripted().session();
    let replay_evaluation = ratio_eval::evaluate_with(
        Arc::clone(&program),
        program.find("main.ratio", "run").expect("await tape entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &fresh_session,
        Arc::clone(&replay) as Arc<dyn Host>,
    )
    .expect("replayed await starts")
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let mut replay_evaluation = Box::pin(replay_evaluation);
    let replay_wake = Waker::from(Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0))));
    let mut replay_context = Context::from_waker(&replay_wake);
    let Poll::Ready(replayed) = replay_evaluation.as_mut().poll(&mut replay_context) else {
        panic!("tape replay resolves await_next without dispatching a live wait");
    };
    assert!(matches!(replayed.outcome, Outcome::Returned(value) if value.as_int() == Some(1)));
    assert_eq!(replay.divergence(), None);
    assert!(
        fresh.starts().is_empty(),
        "replay must not start a live tool"
    );
    assert_eq!(
        fresh.await_wake_count(),
        0,
        "replay must not dispatch a live await_next"
    );
    assert!(
        fresh.deliveries().is_empty(),
        "replay must not write live notices"
    );
}

#[test]
fn queued_starts_across_owners_replay_without_live_tool_effects() {
    let program = support::prepared(QUEUED_START_SOURCE);
    let fixture = async_host::AsyncHost::new();
    let owner_a = Arc::clone(&fixture);
    let owner_b = owner_a.new_owner();
    let calls_a = tool_calls("owner-a", 200);
    let calls_b = tool_calls("owner-b", 100);
    for index in 0..200 {
        fixture.hold(&format!("owner-a-{index}"));
    }
    for index in 0..100 {
        fixture.hold(&format!("owner-b-{index}"));
    }

    let host_a = owner_a.host_for(&program);
    let host_b = owner_b.host_for(&program);
    let recording_a = Arc::new(TapeHost::record(
        Arc::clone(&host_a) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("owner A recording key"),
    ));
    let recording_b = Arc::new(TapeHost::record(
        Arc::clone(&host_b) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("owner B recording key"),
    ));
    assert!(matches!(
        run_async_with_calls(&program, &recording_a, &host_a.scripted().session(), calls_a.clone()),
        Outcome::Returned(value) if value.as_int() == Some(200)
    ));
    assert!(matches!(
        run_async_with_calls(&program, &recording_b, &host_b.scripted().session(), calls_b.clone()),
        Outcome::Returned(value) if value.as_int() == Some(100)
    ));
    assert_eq!(fixture.active_count(), 256);
    assert_eq!(fixture.queued_count(), 44);
    let tape_a = recording_a.tape();
    let tape_b = recording_b.tape();
    assert!(tape_a.starts_with(r#"{"tape":10,"#));
    assert!(tape_b.starts_with(r#"{"tape":10,"#));

    let fresh = async_host::AsyncHost::new();
    let fresh_a = Arc::clone(&fresh);
    let fresh_b = fresh_a.new_owner();
    let fresh_host_a = fresh_a.host_for(&program);
    let fresh_host_b = fresh_b.host_for(&program);
    let replay_a = Arc::new(
        TapeHost::replay(
            Arc::clone(&fresh_host_a) as Arc<dyn Host>,
            &tape_a,
            ReplayOptions::default(),
        )
        .expect("owner A queue tape loads"),
    );
    let replay_b = Arc::new(
        TapeHost::replay(
            Arc::clone(&fresh_host_b) as Arc<dyn Host>,
            &tape_b,
            ReplayOptions::default(),
        )
        .expect("owner B queue tape loads"),
    );
    assert!(matches!(
        run_async_with_calls(&program, &replay_a, &fresh_host_a.scripted().session(), calls_a),
        Outcome::Returned(value) if value.as_int() == Some(200)
    ));
    assert!(matches!(
        run_async_with_calls(&program, &replay_b, &fresh_host_b.scripted().session(), calls_b),
        Outcome::Returned(value) if value.as_int() == Some(100)
    ));
    assert_eq!(replay_a.divergence(), None);
    assert_eq!(replay_b.divergence(), None);
    assert!(
        fresh.starts().is_empty(),
        "tape replay does not start live tools"
    );
    assert_eq!(fresh.active_count(), 0);
    assert_eq!(fresh.queued_count(), 0);
}

fn tool_calls(prefix: &str, count: usize) -> Vec<Value> {
    (0..count)
        .map(|index| {
            Value::record(vec![
                ("id", Value::text(format!("{prefix}-{index}"))),
                ("name", Value::text("slow")),
                ("arguments", Value::text("{}")),
            ])
            .unwrap()
        })
        .collect()
}

fn run_async(
    program: &Arc<Prepared>,
    tape: &Arc<TapeHost>,
    session: &ratio_eval::frame::Session,
) -> Outcome {
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "run").expect("async tape entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        session,
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("async evaluation starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(evaluation).outcome
}

fn run_async_with_calls(
    program: &Arc<Prepared>,
    tape: &Arc<TapeHost>,
    session: &ratio_eval::frame::Session,
    calls: Vec<Value>,
) -> Outcome {
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program
            .find("main.ratio", "run")
            .expect("queued tape entry"),
        vec![Value::list(calls).expect("tool calls form a list")],
        Limits::default(),
        CancelToken::new(),
        session,
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("queued async evaluation starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(evaluation).outcome
}
