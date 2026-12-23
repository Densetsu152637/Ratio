//! The native pinned evaluation call uses the operation guard and effect tape.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{CancelOutcome, EffectKey, HostError, OpFamily, Operation};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const BUILTIN: &str = "meta.evaluate";
const KEY: [u8; 32] = [7; 32];
const SOURCE: &str = "fn main(candidate: Int) -> Untrusted<Str> { meta.evaluate(candidate) }\n";
const RECORDED: &str = r#"{"held_out_cases":3}"#;
const LIVE: &str = r#"{"held_out_cases":1}"#;

fn host(reply: &str) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.op(BUILTIN, Ok(Value::text(reply)));
    host
}

fn run(
    program: &Arc<Prepared>,
    host: &ScriptedHost,
    tape: &Arc<TapeHost>,
    candidate: i64,
) -> Outcome {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        vec![Value::int(candidate)],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        tape.clone(),
    )
    .expect("starts")
    .with_tape(tape.clone());
    support::with_timeout(move || ratio_eval::block_on(evaluation)).outcome
}

fn recorded(program: &Arc<Prepared>) -> String {
    let host = host(RECORDED);
    let tape = Arc::new(TapeHost::record(
        host.clone(),
        RecordOptions::new(KEY).unwrap(),
    ));
    assert_reply(run(program, &host, &tape, 23), RECORDED);
    let operations = host.operations();
    let [operation] = operations.as_slice() else {
        panic!("expected one native evaluation operation");
    };
    assert_request(operation);
    tape.tape()
}

fn assert_request(operation: &Operation) {
    assert_eq!(operation.family, OpFamily::Meta);
    assert_eq!(&*operation.builtin, BUILTIN);
    assert!(!operation.secret);
    assert_eq!(operation.rendered.len(), 0);
    let [(name, candidate)] = operation.args.as_slice() else {
        panic!("the evaluation operation must carry only the candidate");
    };
    assert_eq!(&**name, "candidate");
    assert_eq!(candidate.as_int(), Some(23));
}

fn assert_reply(outcome: Outcome, reply: &str) {
    let Outcome::Returned(value) = outcome else {
        panic!("expected the aggregate reply");
    };
    assert_eq!(value.as_text(), Some(reply));
}

struct Journal {
    fail_issue: bool,
}

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        if self.fail_issue && line.contains(r#""ev":"issue""#) {
            return Err(TapeError("fixture could not append the issue".to_owned()));
        }
        Ok(())
    }
}

struct EvaluateResolver {
    result: Resolution<Value>,
    calls: AtomicUsize,
}

impl Resolver for EvaluateResolver {
    fn operation(&self, _: &FrameCtx, _: &EffectKey, op: &Operation) -> Resolution<Value> {
        assert_request(op);
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.result.clone()
    }
}

fn resume(
    program: &Arc<Prepared>,
    prefix: &str,
    result: Resolution<Value>,
) -> (Outcome, usize, usize) {
    let host = host(LIVE);
    let resolver = Arc::new(EvaluateResolver {
        result,
        calls: AtomicUsize::new(0),
    });
    let tape = Arc::new(
        TapeHost::resume(
            host.clone(),
            prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(Journal { fail_issue: false }),
            resolver.clone(),
        )
        .expect("valid prefix"),
    );
    let outcome = run(program, &host, &tape, 23);
    let issues = tape
        .events()
        .iter()
        .filter(|event| event.contains(r#""ev":"issue""#))
        .count();
    assert_eq!(issues, 1, "evaluation must have exactly one issue");
    (
        outcome,
        host.ops_seen().len(),
        resolver.calls.load(Ordering::Relaxed),
    )
}

#[test]
fn nonpositive_handles_never_reach_the_host() {
    let program = support::prepared(SOURCE);
    for candidate in [0, -1] {
        let host = host(LIVE);
        let tape = Arc::new(TapeHost::record(
            host.clone(),
            RecordOptions::new(KEY).unwrap(),
        ));
        let Outcome::Raised(error) = run(&program, &host, &tape, candidate) else {
            panic!("a nonpositive candidate must be refused");
        };
        assert_eq!(error.kind(&program), "Invalid");
        assert!(host.ops_seen().is_empty());
    }
}

#[test]
fn replay_reads_the_recorded_result_and_never_falls_through_to_live_evaluation() {
    let program = support::prepared(SOURCE);
    let text = recorded(&program);
    let host = host(LIVE);
    let replay = Arc::new(
        TapeHost::replay(host.clone(), &text, ReplayOptions::default()).expect("valid recording"),
    );
    assert_reply(run(&program, &host, &replay, 23), RECORDED);
    assert!(host.ops_seen().is_empty());

    // A different positive ID does not match the recorded request, even at the same effect key.
    let replay = Arc::new(
        TapeHost::replay(
            host.clone(),
            &text,
            ReplayOptions {
                lenient: true,
                ..ReplayOptions::default()
            },
        )
        .expect("valid recording"),
    );
    assert!(matches!(
        run(&program, &host, &replay, 24),
        Outcome::Raised(_)
    ));
    assert!(host.ops_seen().is_empty());
}

#[test]
fn a_cancelled_evaluation_replays_with_the_same_outcome() {
    let program = support::prepared(SOURCE);
    let original = Arc::new(ScriptedHost::new("turn", Scope::session()));
    original.operation_handler(|_, _| Some(Err(HostError::Cancelled(CancelOutcome::Aborted))));
    let tape = Arc::new(TapeHost::record(
        original.clone(),
        RecordOptions::new(KEY).unwrap(),
    ));
    let live = run(&program, &original, &tape, 23);
    assert!(!matches!(live, Outcome::Returned(_)), "{live:?}");

    let host = host(LIVE);
    let replay = Arc::new(
        TapeHost::replay(host.clone(), &tape.tape(), ReplayOptions::default())
            .expect("valid recording"),
    );
    let replayed = run(&program, &host, &replay, 23);
    assert_eq!(format!("{replayed:?}"), format!("{live:?}"));
    assert!(host.ops_seen().is_empty());
}

#[test]
fn resume_only_launches_if_the_issue_was_absent() {
    let program = support::prepared(SOURCE);
    let text = recorded(&program);
    let lines: Vec<_> = text.lines().collect();
    let issue = lines
        .iter()
        .position(|line| line.contains(r#""ev":"issue""#))
        .expect("write-ahead issue");
    let answer = lines
        .iter()
        .position(|line| line.starts_with(r#"{"e":"#))
        .expect("recorded answer");
    assert!(issue < answer);

    let unissued = lines[..issue].join("\n");
    let (outcome, calls, queries) = resume(&program, &unissued, Resolution::Unknown);
    assert_reply(outcome, LIVE);
    assert_eq!((calls, queries), (1, 0));

    let issued = lines[..=issue].join("\n");
    for resolution in [Resolution::Unknown, Resolution::Reissue] {
        let (outcome, calls, queries) = resume(&program, &issued, resolution);
        let Outcome::Raised(error) = outcome else {
            panic!("an issued evaluation without a retained result fails closed");
        };
        assert_eq!(error.kind(&program), "ToolFailed");
        assert_eq!((calls, queries), (0, 1));
    }

    let (outcome, calls, queries) = resume(
        &program,
        &issued,
        Resolution::Answer(Ok(Value::text(RECORDED))),
    );
    assert_reply(outcome, RECORDED);
    assert_eq!((calls, queries), (0, 1));

    let answered = lines[..=answer].join("\n");
    let (outcome, calls, queries) = resume(&program, &answered, Resolution::Reissue);
    assert_reply(outcome, RECORDED);
    assert_eq!((calls, queries), (0, 0));

    let (outcome, calls, queries) = resume(&program, &text, Resolution::Reissue);
    assert_reply(outcome, RECORDED);
    assert_eq!((calls, queries), (0, 0));
}

#[test]
fn a_failed_durable_issue_never_reaches_the_host() {
    let program = support::prepared(SOURCE);
    let host = host(LIVE);
    let tape = Arc::new(TapeHost::record_to(
        host.clone(),
        RecordOptions::new(KEY).unwrap(),
        Arc::new(Journal { fail_issue: true }),
    ));
    let Outcome::Raised(error) = run(&program, &host, &tape, 23) else {
        panic!("a failed durable issue must refuse the evaluation");
    };
    assert_eq!(error.kind(&program), "Unsupported");
    assert!(!tape.resumable());
    assert!(host.ops_seen().is_empty());
}
