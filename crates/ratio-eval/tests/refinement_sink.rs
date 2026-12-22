//! A streaming turn must record private intent before launching the effect.

mod support;

#[allow(
    dead_code,
    reason = "this fixture uses a subset of the shared test helpers"
)]
#[path = "support/refinement.rs"]
mod refinement;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::commitments::refinement::{BEGIN, COMMIT};
use ratio_eval::host::ToolClass;
use ratio_eval::scripted::Behaviour;
use ratio_eval::tape::{
    RecordMode, RecordOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Finished, Labels, Outcome, Prepared, Value};

use refinement::{CITATION, RefinementHost, Seen, scope, start};

const KEY: [u8; 32] = [7; 32];
const PROGRAM: &str = r#"
enum Mode { Fast, Careful }
type Decisions = { count: Int, mode: Mode }

fn main() -> { count: Locked<Int>, mode: Locked<Mode> } {
  model.generate_as::<Decisions>(
    prompt { instruct "Choose a deployment plan." },
    opts: { decoding: prompted, thinking: { effort: high, budget_tokens: 512 } },
    refine: {
      mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
      count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } }
    }
  )
}
"#;
const REPLACE: &str = r#"{"count":4,"mode":{"supersede_value":"careful","basis":["tool:report"]}}"#;
const REPLACED: &str = r#"{
    "count":{"kind":"kept","value":4},
    "mode":{"kind":"superseded","value":"careful","basis":["tool:report"]}
}"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Append {
    Header,
    Begin,
    Admit,
    Commit,
}

impl Append {
    fn matches(self, line: &str) -> bool {
        match self {
            Self::Header => line.starts_with(r#"{"tape":"#),
            Self::Begin => is_issue(line, BEGIN),
            Self::Admit => line.starts_with(r#"{"seq":"#) && line.contains(r#""ev":"admit""#),
            Self::Commit => is_issue(line, COMMIT),
        }
    }
}

fn is_issue(line: &str, builtin: &str) -> bool {
    line.starts_with(r#"{"seq":"#)
        && line.contains(r#""ev":"issue""#)
        && line.contains(&format!(r#""b":"{builtin}""#))
}

#[derive(Default)]
struct Sink {
    attempts: Mutex<Vec<String>>,
    reject: Option<Append>,
}

impl Sink {
    fn rejecting(append: Append) -> Self {
        Self {
            reject: Some(append),
            ..Self::default()
        }
    }

    fn assert_stopped_at(&self, append: Append) {
        let attempts = self.attempts.lock().expect("sink attempts");
        let (last, before) = attempts.split_last().expect("a final append");
        assert!(append.matches(last), "unexpected final append: {last}");
        assert!(
            before.iter().all(|line| !append.matches(line)),
            "the sink retried {append:?}"
        );
    }
}

impl TapeSink for Sink {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.attempts
            .lock()
            .expect("sink attempts")
            .push(line.to_owned());
        if self.reject.is_some_and(|append| append.matches(line)) {
            return Err(TapeError("fixture refused the append".into()));
        }
        Ok(())
    }
}

struct NoResolution;

impl Resolver for NoResolution {}

fn refinement_host(program: &Prepared) -> Arc<RefinementHost> {
    let host = RefinementHost::new(program, scope(), CITATION);
    host.scripted.reply(REPLACE, Labels::NONE);
    host
}

fn run(program: &Arc<Prepared>, host: &RefinementHost, tape: &Arc<TapeHost>) -> Finished {
    let evaluation = start(program, "main", host, tape, CancelToken::new());
    support::with_timeout(move || ratio_eval::block_on(evaluation))
}

fn private_calls(host: &RefinementHost) -> Vec<Append> {
    host.seen()
        .into_iter()
        .filter_map(|event| match event {
            Seen::Begin(_) => Some(Append::Begin),
            Seen::Locked(_) => Some(Append::Admit),
            Seen::Commit(_) => Some(Append::Commit),
            Seen::Free(_) | Seen::VerifyBegin(_) | Seen::VerifyCommit(_) => None,
        })
        .collect()
}

fn assert_launch_failed(program: &Prepared, finished: &Finished) {
    let Outcome::Raised(error) = &finished.outcome else {
        panic!("expected a blocked private launch");
    };
    assert_eq!(error.kind(program), "Unsupported", "{error:?}");
}

fn assert_returned(program: &Prepared, finished: &Finished, expected: &str) {
    let Outcome::Returned(value) = &finished.outcome else {
        panic!("expected a return, got {:?}", finished.outcome);
    };
    assert_eq!(
        support::normal(&ratio_eval::to_json_text(program, value)),
        support::normal(expected)
    );
}

#[test]
fn rejected_append_stops_each_private_stage_before_launch() {
    let program = support::prepared(PROGRAM);
    let cases: [(Append, usize, &[Append]); 4] = [
        (Append::Header, 0, &[]),
        (Append::Begin, 0, &[]),
        (Append::Admit, 1, &[Append::Begin]),
        (Append::Commit, 1, &[Append::Begin, Append::Admit]),
    ];
    for (rejected, expected_attempts, expected_calls) in cases {
        let host = refinement_host(&program);
        let initial = host.store().journal().len();
        let sink = Arc::new(Sink::rejecting(rejected));
        let tape = Arc::new(TapeHost::record_to(
            host.clone(),
            RecordOptions::new(KEY).expect("a key"),
            sink.clone(),
        ));

        let finished = run(&program, &host, &tape);

        sink.assert_stopped_at(rejected);
        assert!(!tape.resumable());
        assert_eq!(host.private_attempts(), expected_attempts, "{rejected:?}");
        assert_eq!(
            private_calls(&host).as_slice(),
            expected_calls,
            "{rejected:?}"
        );
        assert_eq!(host.store().journal().len(), initial, "{rejected:?}");
        assert_launch_failed(&program, &finished);
    }
}

#[test]
fn truncated_stream_stops_private_launch() {
    let program = support::prepared(PROGRAM);
    let host = refinement_host(&program);
    let initial = host.store().journal().len();
    let sink = Arc::new(Sink::default());
    let tape = Arc::new(TapeHost::record_to(
        host.clone(),
        RecordOptions::new(KEY).expect("a key").limit(0),
        sink.clone(),
    ));

    let finished = run(&program, &host, &tape);

    assert!(tape.truncated());
    sink.assert_stopped_at(Append::Header);
    assert!(!tape.resumable());
    assert_eq!(host.private_attempts(), 0);
    assert_eq!(host.seen(), [] as [Seen; 0]);
    assert_eq!(host.store().journal().len(), initial);
    assert_launch_failed(&program, &finished);
}

#[test]
fn resumed_stream_rejects_a_fresh_begin_if_its_issue_cannot_be_stored() {
    let program = support::prepared(PROGRAM);
    let original = refinement_host(&program);
    let baseline = Arc::new(Sink::default());
    let recorder = Arc::new(TapeHost::record_to(
        original.clone(),
        RecordOptions::new(KEY).expect("a key"),
        baseline.clone(),
    ));
    let finished = run(&program, &original, &recorder);
    assert_returned(&program, &finished, REPLACED);
    assert_eq!(original.private_attempts(), 2);
    let lines = baseline.attempts.lock().expect("sink attempts");
    let begin = lines
        .iter()
        .position(|line| Append::Begin.matches(line))
        .expect("recorded BEGIN issue");
    let prefix = lines[..begin].join("\n");
    drop(lines);
    let host = refinement_host(&program);
    let initial = host.store().journal().len();
    let sink = Arc::new(Sink::rejecting(Append::Begin));
    let tape = Arc::new(
        TapeHost::resume(
            host.clone(),
            &prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            sink.clone(),
            Arc::new(NoResolution),
        )
        .expect("the pre-BEGIN prefix stages"),
    );
    assert!(!tape.live());
    assert_eq!(tape.open_calls(), [] as [String; 0]);

    let failed = run(&program, &host, &tape);

    assert!(tape.live());
    assert_eq!(tape.divergence(), None);
    sink.assert_stopped_at(Append::Begin);
    assert!(!tape.resumable());
    assert_eq!(host.private_attempts(), 0);
    assert_eq!(host.seen(), [] as [Seen; 0]);
    assert_eq!(host.store().journal().len(), initial);
    assert_launch_failed(&program, &failed);
}

#[test]
fn in_memory_refinement_still_launches_once_per_stage() {
    let program = support::prepared(PROGRAM);
    let host = refinement_host(&program);
    let initial = host.store().journal().len();

    let (finished, _) = refinement::record(&program, "main", &host);

    assert_returned(&program, &finished, REPLACED);
    assert_eq!(host.private_attempts(), 2);
    assert_eq!(
        private_calls(&host),
        [Append::Begin, Append::Admit, Append::Commit]
    );
    assert_eq!(host.store().journal().len(), initial + 2);
}

#[test]
fn ordinary_tool_still_runs_when_its_admission_append_fails() {
    let program = support::prepared(
        r#"
fn main() -> Str {
  tools.read_file("before")
  "done"
}
"#,
    );
    let host = RefinementHost::new(&program, scope(), CITATION);
    host.scripted.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text("text")),
    );
    let sink = Arc::new(Sink::rejecting(Append::Admit));
    let tape = Arc::new(TapeHost::record_to(
        host.clone(),
        RecordOptions::new(KEY).expect("a key"),
        sink.clone(),
    ));

    let finished = run(&program, &host, &tape);

    assert_returned(&program, &finished, r#""done""#);
    sink.assert_stopped_at(Append::Admit);
    assert!(!tape.resumable());
    assert_eq!(host.private_attempts(), 0);
    assert_eq!(host.scripted.seen().len(), 1);
    let recording = tape.tape();
    assert!(recording.lines().any(|line| line.starts_with(r#"{"e":"#)));
    assert!(
        recording
            .lines()
            .last()
            .is_some_and(|line| line.starts_with(r#"{"end":"#))
    );
}
