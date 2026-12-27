//! A staged resume authenticates a discarded COMMIT receipt even though its branch lost.

mod support;

#[path = "support/refinement.rs"]
#[allow(
    dead_code,
    reason = "this target uses only the relevant refinement helpers"
)]
mod refinement;

#[path = "refinement_cancel_resume/pending_commit.rs"]
mod pending_commit;

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Waker};
use std::time::Duration;

use ratio_eval::frame::FrameCtx;
use ratio_eval::host::{EffectKey, Host, Operation, ToolClass};
use ratio_eval::scripted::Behaviour;
use ratio_eval::tape::{
    RecordMode, RecordOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Finished, Labels, Outcome, Prepared, Value};

use pending_commit::PendingCommit;
use refinement::{CITATION, RefinementHost, Seen, record, scope, start};

const KEY: [u8; 32] = [7; 32];
const PROGRAM: &str = r#"
enum Mode { Fast, Careful }
type Decisions = { count: Int, mode: Mode }

fn main() -> Str {
  race {
    {
      let _ = model.generate_as::<Decisions>(
        prompt { instruct "Choose a deployment plan." },
        refine: {
          mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
          count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } }
        }
      )
      "refined"
    };
    { tools.read_file("winner"); "winner" }
  }
}
"#;
const REPLACE: &str = r#"{"count":4,"mode":{"supersede_value":"careful","basis":["tool:report"]}}"#;
const KEEP: &str = r#"{"count":4,"mode":"fast"}"#;

struct Sink;
impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct NoResolution;
impl Resolver for NoResolution {
    fn operation(&self, _: &FrameCtx, _: &EffectKey, _: &Operation) -> Resolution<Value> {
        panic!("the history of a private COMMIT must not reach the generic resolver")
    }
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_once(&format!("\"{name}\":\""))?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

fn effect_events<'a>(tape: &'a str, key: &'a str, event: &'a str) -> impl Iterator<Item = &'a str> {
    tape.lines()
        .filter(move |line| field(line, "ev") == Some(event) && field(line, "key") == Some(key))
}

fn assert_returned(finished: &Finished, expected: &str) {
    assert!(
        matches!(&finished.outcome, Outcome::Returned(value) if value.as_text() == Some(expected)),
        "expected {expected}: {finished:?}"
    );
}

struct Recorded {
    host: Arc<RefinementHost>,
    tape: String,
    commit: String,
    initial_rows: usize,
}

fn record_cancelled_commit(program: &Arc<Prepared>) -> Recorded {
    let host = RefinementHost::new(program, scope(), CITATION);
    let initial_rows = host.store().journal().len();
    host.scripted.reply(REPLACE, Labels::NONE).tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Approval(Value::text("go")),
    );
    let tape = Arc::new(TapeHost::record(
        Arc::new(PendingCommit(Arc::clone(&host))),
        RecordOptions::new(KEY).expect("redaction key"),
    ));
    let mut evaluation = start(program, "main", &host, &tape, CancelToken::new());
    assert!(
        Pin::new(&mut evaluation)
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );

    let trace = host.seen();
    let [
        Seen::Begin(_),
        Seen::VerifyBegin(_),
        Seen::Locked(_),
        Seen::Commit(commit),
    ] = trace.as_slice()
    else {
        panic!("expected a durable COMMIT with its receipt still pending: {trace:?}");
    };
    assert_eq!(
        host.private_attempts(),
        2,
        "one BEGIN and one COMMIT were issued"
    );
    assert_eq!(host.store().journal().len(), initial_rows + 2);
    let pending = host.scripted.pending_approvals();
    let [(_, winner)] = pending.as_slice() else {
        panic!("expected one scripted gate for the winning branch");
    };
    assert!(winner.answer(true, false));
    let finished = support::with_timeout(move || ratio_eval::block_on(evaluation));
    assert_returned(&finished, "winner");
    assert!(host.seen().contains(&Seen::VerifyCommit(commit.clone())));

    Recorded {
        host,
        tape: tape.tape(),
        commit: commit.to_string(),
        initial_rows,
    }
}

impl Recorded {
    fn prefixes(&self) -> [String; 2] {
        let lines: Vec<_> = self.tape.lines().collect();
        let receipt = lines
            .iter()
            .position(|line| field(line, "e") == Some(self.commit.as_str()))
            .expect("the discarded COMMIT receipt is on tape");
        let ended = effect_events(&self.tape, &self.commit, "ended")
            .next()
            .expect("the COMMIT drained");
        assert_eq!(field(ended, "outcome"), Some("drained"));
        assert!(field(ended, "digest").is_some(), "{ended}");
        assert_eq!(lines[receipt + 1], ended);
        [
            lines[..=receipt].join("\n"),
            lines[..=receipt + 1].join("\n"),
        ]
    }
}

fn resume_at(
    program: &Arc<Prepared>,
    host: &Arc<RefinementHost>,
    prefix: &str,
) -> (Finished, Arc<TapeHost>) {
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(host) as Arc<dyn Host>,
            prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(Sink),
            Arc::new(NoResolution),
        )
        .expect("the genuine journal prefix stages"),
    );
    assert!(!tape.live());
    let evaluation = start(program, "main", host, &tape, CancelToken::new());
    let finished = support::with_timeout(move || ratio_eval::block_on(evaluation));
    (finished, tape)
}

#[test]
fn resume_authenticates_cancelled_commit_and_settles_once() {
    let program = support::prepared(PROGRAM);
    let recorded = record_cancelled_commit(&program);

    for prefix in recorded.prefixes() {
        let before = recorded.host.seen().len();
        let attempts = recorded.host.private_attempts();
        let (finished, resumed) = resume_at(&program, &recorded.host, &prefix);
        assert_eq!(
            recorded.host.private_attempts(),
            attempts,
            "resume attempted a private host invocation"
        );
        assert_returned(&finished, "winner");
        assert_eq!(resumed.divergence(), None);
        assert!(resumed.live());
        assert_eq!(
            recorded.host.store().journal().len(),
            recorded.initial_rows + 2
        );
        assert_eq!(recorded.host.scripted.model_calls().len(), 1);
        assert_eq!(recorded.host.scripted.seen().len(), 1);

        let trace = recorded.host.seen();
        let mut verifications = trace[before..]
            .iter()
            .filter(|event| !matches!(event, Seen::VerifyBegin(_)));
        assert!(matches!(
            verifications.next(),
            Some(Seen::VerifyCommit(key)) if key.to_string() == recorded.commit
        ));
        assert_eq!(verifications.next(), None, "{trace:?}");
        let joined = resumed.tape();
        assert!(joined.starts_with(&prefix));
        assert_eq!(effect_events(&joined, &recorded.commit, "issue").count(), 1);
        let endings: Vec<_> = effect_events(&joined, &recorded.commit, "ended").collect();
        let [ended] = endings.as_slice() else {
            panic!("expected one COMMIT settlement: {endings:?}");
        };
        let original = effect_events(&recorded.tape, &recorded.commit, "ended")
            .next()
            .expect("original COMMIT settlement");
        assert_eq!(field(ended, "outcome"), Some("drained"));
        assert_eq!(field(ended, "digest"), field(original, "digest"));
        assert_eq!(
            joined
                .lines()
                .filter(|line| field(line, "e") == Some(recorded.commit.as_str()))
                .count(),
            1
        );
    }
}

#[test]
fn resume_rejects_cancelled_commit_without_its_journal_row() {
    let program = support::prepared(PROGRAM);
    let recorded = record_cancelled_commit(&program);
    let missing = RefinementHost::new(&program, scope(), CITATION);
    missing.scripted.reply(KEEP, Labels::NONE).tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Never,
    );
    // Seed this independent journal with the same BEGIN but only a kept decision.
    let (kept, _) = record(&program, "main", &missing);
    assert_returned(&kept, "refined");
    assert_eq!(missing.private_attempts(), 1, "only BEGIN was issued");
    assert_eq!(missing.store().journal().len(), recorded.initial_rows);
    let tool_count = missing.scripted.seen().len();

    for prefix in recorded.prefixes() {
        let before = missing.seen().len();
        let attempts = missing.private_attempts();
        let (finished, resumed) = resume_at(&program, &missing, &prefix);
        assert_eq!(
            missing.private_attempts(),
            attempts,
            "resume attempted a private host invocation without journal evidence"
        );
        let Outcome::Raised(error) = finished.outcome else {
            panic!("a missing COMMIT receipt was accepted");
        };
        assert_eq!(error.kind(&program), "Replay");
        let message = error.message().expect("receipt rejection explains why");
        assert!(message.contains("unverified commit receipt"), "{message}");
        assert!(!resumed.live());
        let trace = missing.seen();
        assert!(trace[before..].iter().any(|event| {
            matches!(event, Seen::VerifyCommit(key) if key.to_string() == recorded.commit)
        }));
        assert!(
            trace[before..]
                .iter()
                .all(|event| matches!(event, Seen::VerifyBegin(_) | Seen::VerifyCommit(_)))
        );
        assert_eq!(missing.store().journal().len(), recorded.initial_rows);
        assert_eq!(missing.scripted.model_calls().len(), 1);
        assert_eq!(missing.scripted.seen().len(), tool_count);
    }
}
