//! R-27 T8 cuts while a cache waiter joins, leaves, or becomes the producer.

#[path = "resume_cache_cuts/host.rs"]
mod host;
mod support;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use host::CacheHost;
use ratio_eval::control::SessionStore;
use ratio_eval::frame::FrameCtx;
use ratio_eval::host::{EffectKey, Host, ToolInvocation, ToolOutcome};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [17; 32];
const CACHE_EVENTS: [(&str, usize); 3] =
    [("cache_wait", 2), ("cache_leave", 1), ("cache_promote", 1)];

const SOURCE: &str = r#"
fn produce(i: Int) -> Int {
  cached("shared", || {
    if i == 0 { time.sleep(4s); raise fail("first", "synthetic producer failure") }
    i + 10
  })
}

fn branch(i: Int) -> Int {
  if i == 0 {
    try { produce(i) } catch e { -1 }
  } else {
    time.sleep(1s)
    if i == 2 { with timeout 2s { produce(i) } else { -2 } }
    else { produce(i) }
  }
}

fn main() -> [Int] {
  let _ = tools.read_file("before-cache")
  let result = par_map([0, 1, 2], |i: Int| branch(i), limit: 3)
  let _ = tools.read_file("after-cache")
  result
}
"#;

#[derive(Clone)]
struct Line {
    text: String,
    elapsed: Duration,
    starts: Vec<EffectKey>,
}

struct Journal {
    host: Arc<CacheHost>,
    elapsed_before: Duration,
    previous_starts: Vec<EffectKey>,
    lines: Mutex<Vec<Line>>,
}

impl Journal {
    fn new(host: &Arc<CacheHost>, prefix: &[Line]) -> Self {
        let last = prefix.last();
        Self {
            host: Arc::clone(host),
            elapsed_before: last.map_or(Duration::ZERO, |line| line.elapsed),
            previous_starts: last.map_or_else(Vec::new, |line| line.starts.clone()),
            lines: Mutex::new(prefix.to_vec()),
        }
    }

    fn lines(&self) -> Vec<Line> {
        self.lines.lock().expect("journal").clone()
    }
}

impl TapeSink for Journal {
    fn append(&self, text: &str) -> Result<(), TapeError> {
        let mut starts = self.previous_starts.clone();
        starts.extend(self.host.starts());
        self.lines.lock().expect("journal").push(Line {
            text: text.to_owned(),
            elapsed: self.elapsed_before + self.host.elapsed(),
            starts,
        });
        Ok(())
    }
}

struct PriorStarts(Vec<EffectKey>);

impl Resolver for PriorStarts {
    fn tool(&self, _: &FrameCtx, key: &EffectKey, _: &ToolInvocation) -> Resolution<ToolOutcome> {
        if self.0.contains(key) {
            Resolution::Unknown
        } else {
            Resolution::Reissue
        }
    }
}

fn text(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn is_event(line: &Line, kind: &str) -> bool {
    line.text
        .strip_prefix(r#"{"seq":"#)
        .and_then(|text| text.split_once(r#","ev":""#))
        .and_then(|(_, tail)| tail.split_once('"'))
        .is_some_and(|(event, _)| event == kind)
}

fn cut_after_last(lines: &[Line], kind: &str) -> usize {
    lines
        .iter()
        .rposition(|line| is_event(line, kind))
        .unwrap_or_else(|| panic!("journal must record {kind}"))
        + 1
}

fn assert_cache_events(lines: &[Line]) {
    for (kind, count) in CACHE_EVENTS {
        assert_eq!(
            lines.iter().filter(|line| is_event(line, kind)).count(),
            count,
            "{kind} must occur exactly {count} times"
        );
    }
    assert!(cut_after_last(lines, "cache_wait") < cut_after_last(lines, "cache_leave"));
    assert!(cut_after_last(lines, "cache_leave") < cut_after_last(lines, "cache_promote"));
}

fn assert_result(program: &Arc<Prepared>, host: &CacheHost, tape: &Arc<TapeHost>) {
    assert_eq!(tape.divergence(), None, "before evaluation");
    let mut evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.scripted.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>)
    .with_store(Arc::new(SessionStore::new(KEY).expect("session store")));

    // The early producer sleeps for four virtual seconds. At one second the
    // two waiters arrive, and at three seconds one leaves on its own timeout.
    let mut context = Context::from_waker(Waker::noop());
    for _ in 0..20 {
        if let Poll::Ready(finished) = Pin::new(&mut evaluation).poll(&mut context) {
            assert_eq!(tape.divergence(), None, "after evaluation");
            let Outcome::Returned(value) = finished.outcome else {
                panic!("cache fixture did not return")
            };
            assert_eq!(ratio_eval::to_json_text(program, &value), "[-1,11,-2]");
            return;
        }
        host.tick();
    }
    panic!("cache fixture stalled after 20 virtual seconds");
}

fn record(program: &Arc<Prepared>) -> Vec<Line> {
    let host = CacheHost::new(program);
    let journal = Arc::new(Journal::new(&host, &[]));
    let tape = Arc::new(TapeHost::record_to(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new(KEY)
            .expect("recording key")
            .mode(RecordMode::Full),
        Arc::clone(&journal) as Arc<dyn TapeSink>,
    ));
    assert_result(program, &host, &tape);
    let starts = host.starts();
    assert_eq!(starts.len(), 2);
    assert_ne!(starts[0], starts[1]);

    let lines = journal.lines();
    let end = lines.last().expect("recorded terminal line");
    assert!(end.text.starts_with(r#"{"end":"#));
    assert_eq!(end.starts, starts);
    assert_cache_events(&lines);
    lines
}

fn resume(program: &Arc<Prepared>, prefix: &[Line], seed: u64) -> Vec<Line> {
    let cut = prefix.last().expect("cut includes cache event");
    assert_eq!(cut.starts.len(), 1, "only the pre-cache read has started");
    let host = CacheHost::new(program);
    let journal = Arc::new(Journal::new(&host, prefix));
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&host) as Arc<dyn Host>,
            &text(prefix),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Full,
                since_start: cut.elapsed,
                limit: None,
                permute: Some(seed),
            },
            Arc::clone(&journal) as Arc<dyn TapeSink>,
            Arc::new(PriorStarts(cut.starts.clone())),
        )
        .expect("cache cut is a valid unfinished prefix"),
    );
    assert!(!tape.live(), "before evaluation");
    assert_result(program, &host, &tape);
    assert!(tape.live(), "evaluation crossed the resume barrier");
    assert!(tape.resumable(), "sink accepted the continuation");

    let joined = journal.lines();
    assert_eq!(text(&joined[..prefix.len()]), text(prefix));
    assert!(is_event(&joined[prefix.len()], "resume"));
    let starts = host.starts();
    assert_eq!(starts.len(), 1, "only the suffix read starts");
    assert!(!cut.starts.contains(&starts[0]), "a prefix read restarted");
    joined
}

fn verify_join(
    program: &Arc<Prepared>,
    recorded: &[Line],
    joined: &[Line],
    markers: usize,
    seed: u64,
) {
    assert_cache_events(joined);
    assert_eq!(
        joined
            .iter()
            .filter(|line| is_event(line, "resume"))
            .count(),
        markers
    );
    let end = joined.last().expect("joined terminal line");
    let original_end = recorded.last().expect("recorded terminal line");
    assert_eq!(end.text, original_end.text, "terminal digest");
    assert_eq!(end.starts, original_end.starts, "same typed effects");

    let host = CacheHost::new(program);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&host) as Arc<dyn Host>,
            &text(joined),
            ReplayOptions {
                redaction_key: Some(KEY),
                permute: Some(seed),
                ..ReplayOptions::default()
            },
        )
        .expect("joined journal parses"),
    );
    // The two divergence checks include Complete verification and runtime replay.
    assert_result(program, &host, &replay);
    assert_eq!(host.starts().len(), 0, "full replay started a live read");
}

#[test]
fn a_wait_can_resume_and_the_appended_promotion_can_resume_again() {
    let program = support::prepared(SOURCE);
    let recorded = record(&program);
    let wait = cut_after_last(&recorded, "cache_wait");
    let joined = resume(&program, &recorded[..wait], 3);
    verify_join(&program, &recorded, &joined, 1, 17);

    let promotion = cut_after_last(&joined, "cache_promote");
    assert!(
        promotion > wait + 1,
        "second cut includes new cache material"
    );
    let again = resume(&program, &joined[..promotion], 17);
    verify_join(&program, &recorded, &again, 2, 3);
}

#[test]
fn a_cancelled_waiter_stays_absent_after_its_leave_cut() {
    let program = support::prepared(SOURCE);
    let recorded = record(&program);
    let leave = cut_after_last(&recorded, "cache_leave");
    let joined = resume(&program, &recorded[..leave], 5);
    verify_join(&program, &recorded, &joined, 1, 19);
}

#[test]
fn a_promoted_waiter_finishes_after_its_promotion_cut() {
    let program = support::prepared(SOURCE);
    let recorded = record(&program);
    let promotion = cut_after_last(&recorded, "cache_promote");
    let joined = resume(&program, &recorded[..promotion], 7);
    verify_join(&program, &recorded, &joined, 1, 23);
}
