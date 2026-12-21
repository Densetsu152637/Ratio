//! T7: downtime advances resume deadlines without replaying completed waits.

mod support;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, Resolver, ResumeError, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Evaluation, Finished, Limits, Outcome, Prepared};

const REDACTION_KEY: [u8; 32] = [7; 32];

struct Sink;
impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct NoJournal;
impl Resolver for NoJournal {}

fn start(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> Evaluation {
    host.load(program);
    ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").unwrap(),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .unwrap()
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>)
}

fn poll(evaluation: &mut Evaluation) -> Poll<Finished> {
    Pin::new(evaluation).poll(&mut Context::from_waker(Waker::noop()))
}

fn record(host: &Arc<ScriptedHost>) -> Arc<TapeHost> {
    Arc::new(TapeHost::record(
        Arc::clone(host) as Arc<dyn Host>,
        RecordOptions::new(REDACTION_KEY).unwrap(),
    ))
}

fn resume(
    host: &Arc<ScriptedHost>,
    prefix: &str,
    since_start: Duration,
) -> Result<Arc<TapeHost>, ResumeError> {
    TapeHost::resume(
        Arc::clone(host) as Arc<dyn Host>,
        prefix,
        ResumeOptions {
            redaction_key: REDACTION_KEY,
            mode: RecordMode::Default,
            since_start,
            limit: None,
            permute: None,
        },
        Arc::new(Sink),
        Arc::new(NoJournal),
    )
    .map(Arc::new)
}

fn events<'a>(tape: &'a str, kind: &str) -> impl Iterator<Item = &'a str> {
    let tag = format!("\"ev\":\"{kind}\"");
    tape.lines().filter(move |line| line.contains(&tag))
}

#[test]
fn an_open_sleep_counts_downtime_and_keeps_clock_readings_on_the_correct_side() {
    let program = support::prepared(
        r"
fn main() -> (Int, Int) {
  let first = time.now()
  time.sleep(60s)
  (first.micros, time.now().micros)
}
",
    );
    let before = Arc::new(ScriptedHost::new("turn", Scope::session()));
    before.frozen_timer();
    let baseline = before.wall_clock().utc_micros;
    let recording = record(&before);
    let mut original = start(&program, &before, &recording);
    assert!(poll(&mut original).is_pending());
    let prefix = recording.tape();
    assert_eq!(events(&prefix, "clock").count(), 1);
    assert_eq!(events(&prefix, "sleep").count(), 1);
    drop(original);

    let short_after = Arc::new(ScriptedHost::new("turn", Scope::session()));
    short_after.frozen_timer();
    let short = resume(&short_after, &prefix, Duration::from_secs(30)).unwrap();
    let mut still_sleeping = start(&program, &short_after, &short);
    assert!(poll(&mut still_sleeping).is_pending());
    assert!(short.live());
    drop(still_sleeping);

    let after = Arc::new(ScriptedHost::new("turn", Scope::session()));
    after.frozen_timer();
    for _ in 0..4 {
        let _ = after.wall_clock();
    }

    let downtime = Duration::from_secs(90);
    let before_resume = Instant::now();
    let resumed = resume(&after, &prefix, downtime).unwrap();
    let mut evaluation = start(&program, &after, &resumed);
    let Poll::Ready(finished) = poll(&mut evaluation) else {
        panic!("the sleep ended during downtime");
    };
    let Outcome::Returned(result) = finished.outcome else {
        panic!("the continuation did not return");
    };
    let first = baseline + 1000;
    let live_clock = after.wall_clock().utc_micros - 1000;
    assert_eq!(
        ratio_eval::to_json_text(&program, &result),
        format!("[{},{}]", first, live_clock)
    );
    assert_ne!(first, live_clock);
    let joined = resumed.tape();
    assert_eq!(events(&joined, "sleep").count(), 1, "{joined}");
    let mut markers = events(&joined, "resume");
    let marker = markers.next().expect("one resume marker");
    assert!(markers.next().is_none(), "{joined}");
    let elapsed_us: u128 = marker
        .split_once("\"us\":")
        .expect("resume marker carries elapsed microseconds")
        .1
        .split([',', '}'])
        .next()
        .unwrap()
        .parse()
        .expect("elapsed time is an integer");
    let upper_bound = downtime.saturating_add(before_resume.elapsed());
    assert!(
        (downtime.as_micros()..=upper_bound.as_micros()).contains(&elapsed_us),
        "{marker}"
    );
}

#[test]
fn a_sleep_with_later_prefix_progress_is_not_waited_for_again() {
    let program = support::prepared(
        r"
fn main() -> Int {
  time.sleep(60s)
  time.now().micros
}
",
    );
    let before = Arc::new(ScriptedHost::new("turn", Scope::session()));
    before.instant_timer();
    let recording = record(&before);
    let mut original = start(&program, &before, &recording);
    let Poll::Ready(recorded) = poll(&mut original) else {
        panic!("the scripted timer should finish immediately");
    };
    let Outcome::Returned(recorded) = recorded.outcome else {
        panic!("the recording did not return");
    };
    let tape = recording.tape();
    let prefix = tape
        .lines()
        .take_while(|line| !line.starts_with("{\"end\":"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(events(&prefix, "clock").count(), 1);

    let after = Arc::new(ScriptedHost::new("turn", Scope::session()));
    after.frozen_timer();
    let resumed = resume(&after, &prefix, Duration::ZERO).unwrap();
    let mut evaluation = start(&program, &after, &resumed);
    let Poll::Ready(finished) = poll(&mut evaluation) else {
        panic!("the recorded clock reading proves progress beyond the sleep");
    };
    let Outcome::Returned(result) = finished.outcome else {
        panic!("the resumed program did not return");
    };
    assert_eq!(
        ratio_eval::to_json_text(&program, &result),
        ratio_eval::to_json_text(&program, &recorded)
    );
    assert_eq!(events(&resumed.tape(), "sleep").count(), 1);
}

#[test]
fn a_recorded_timeout_expires_at_the_switch_and_a_root_cap_refuses_preflight() {
    let program = support::prepared(
        r"
fn main() -> Int {
  timeout(30s, || { time.sleep(120s); 1 })
}
",
    );
    let mut scope = Scope::session();
    scope.budget.wall = Some(90_000_000);
    let before = Arc::new(ScriptedHost::new("turn", scope.clone()));
    before.frozen_timer();
    let recording = record(&before);
    let mut original = start(&program, &before, &recording);
    assert!(poll(&mut original).is_pending());
    let prefix = recording.tape();
    assert_eq!(events(&prefix, "timer").count(), 1);
    assert_eq!(events(&prefix, "sleep").count(), 1);
    drop(original);

    let after = Arc::new(ScriptedHost::new("turn", scope));
    after.frozen_timer();
    let wall = Duration::from_secs(90);
    assert_eq!(
        resume(&after, &prefix, wall).unwrap_err(),
        ResumeError::TimeRanOut { wall, origin: wall }
    );

    let resumed = resume(&after, &prefix, Duration::from_secs(45)).unwrap();
    let mut evaluation = start(&program, &after, &resumed);
    let Poll::Ready(finished) = poll(&mut evaluation) else {
        panic!("the timeout expired during downtime");
    };
    assert!(matches!(finished.outcome, Outcome::Raised(_)));
    let joined = resumed.tape();
    assert_eq!(events(&joined, "timer").count(), 1, "{joined}");
    assert_eq!(events(&joined, "timeout").count(), 1, "{joined}");
}
