//! Resume real S9 journal cuts through the evaluator and scripted host.

mod support;

#[path = "support/refinement.rs"]
mod refinement;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::commitments::refinement::{BEGIN, COMMIT};
use ratio_eval::frame::FrameCtx;
use ratio_eval::host::{EffectKey, Host, ModelRequest, ModelResponse, Operation};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Finished, Labels, Outcome, Prepared, Value};

use refinement::{CITATION, RefinementHost, Seen, scope, start};

const KEY: [u8; 32] = [7; 32];
const ENTRY: &str = "main";
const LOCKED: &str = "model.generate_refined";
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
const KEEP: &str = r#"{"count":4,"mode":"fast"}"#;
const REPLACE: &str = r#"{"count":4,"mode":{"supersede_value":"careful","basis":["tool:report"]}}"#;
const KEPT: &str = r#"{"count":{"kind":"kept","value":4},"mode":{"kind":"kept","value":"fast"}}"#;
const REPLACED: &str = r#"{
    "count":{"kind":"kept","value":4},
    "mode":{"kind":"superseded","value":"careful","basis":["tool:report"]}
}"#;

#[derive(Default)]
struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().expect("journal lock").push(line.to_owned());
        Ok(())
    }
}

struct NoPrivateResolution;

impl Resolver for NoPrivateResolution {
    fn generate(
        &self,
        _: &FrameCtx,
        key: &EffectKey,
        _: &ModelRequest,
    ) -> Resolution<ModelResponse> {
        panic!("resolver was asked to recover locked generation at {key}");
    }

    fn operation(&self, _: &FrameCtx, key: &EffectKey, _: &Operation) -> Resolution<Value> {
        panic!("resolver was asked to recover a private operation at {key}");
    }
}

struct Boundary {
    key: EffectKey,
    builtin: &'static str,
    issue: usize,
    entry: usize,
}

impl Boundary {
    fn locate(lines: &[String], key: &EffectKey, builtin: &'static str, event: &str) -> Self {
        let name = key.to_string();
        let issue = lines
            .iter()
            .position(|line| has_event(line, event, &name))
            .unwrap_or_else(|| panic!("missing {event} for {builtin} at {key}"));
        if event == "issue" {
            assert_eq!(field(&lines[issue], "b"), Some(builtin));
        }
        let prefix = format!(r#"{{"e":"{name}","#);
        let entry = lines
            .iter()
            .position(|line| line.starts_with(&prefix))
            .unwrap_or_else(|| panic!("missing answer for {builtin} at {key}"));
        assert!(issue < entry);
        Self {
            key: key.clone(),
            builtin,
            issue,
            entry,
        }
    }
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let marker = format!(r#""{name}":""#);
    line.split_once(&marker)?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

fn has_event(line: &str, event: &str, key: &str) -> bool {
    line.starts_with(r#"{"seq":"#)
        && field(line, "ev") == Some(event)
        && field(line, "key") == Some(key)
}

fn run(program: &Arc<Prepared>, host: &RefinementHost, tape: &Arc<TapeHost>) -> Finished {
    let eval = start(program, ENTRY, host, tape, CancelToken::new());
    support::with_timeout(move || ratio_eval::block_on(eval))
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

fn assert_interrupted(program: &Prepared, finished: &Finished, boundary: &Boundary) {
    let Outcome::Raised(error) = &finished.outcome else {
        panic!("{} was issued, with its answer missing", boundary.builtin);
    };
    assert_eq!(error.kind(program), "ToolFailed", "{error:?}");
    let data = error.value().field("data").expect("interruption data");
    assert_eq!(
        data.field("interrupted").and_then(|v| v.as_bool()),
        Some(true)
    );
    let builtin = data.field("builtin").expect("interrupted builtin");
    assert_eq!(builtin.as_text(), Some(boundary.builtin));
}

fn record_fixture(
    program: &Arc<Prepared>,
    host: &Arc<RefinementHost>,
    reply: &str,
    expected: &str,
) -> Vec<String> {
    host.scripted.reply(reply, Labels::NONE);
    let sink = Arc::new(Journal::default());
    let tape = Arc::new(TapeHost::record_to(
        Arc::clone(host) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("a key"),
        Arc::clone(&sink) as Arc<dyn TapeSink>,
    ));
    assert_returned(program, &run(program, host, &tape), expected);
    let lines = sink.0.lock().expect("journal lock").clone();
    assert!(
        lines
            .last()
            .is_some_and(|line| line.starts_with(r#"{"end":"#))
    );
    lines
}

fn written_turn(program: &Arc<Prepared>) -> (Arc<RefinementHost>, Vec<String>, [Boundary; 3]) {
    let host = RefinementHost::new(program, scope(), CITATION);
    let lines = record_fixture(program, &host, REPLACE, REPLACED);
    assert_eq!(host.private_attempts(), 2);
    let seen = host.seen();
    let [
        Seen::Begin(begin),
        Seen::VerifyBegin(_),
        Seen::Locked(locked),
        Seen::Commit(commit),
        Seen::VerifyCommit(_),
    ] = seen.as_slice()
    else {
        panic!("expected BEGIN, locked generation and COMMIT: {seen:?}");
    };
    let begin = Boundary::locate(&lines, begin, BEGIN, "issue");
    let locked = Boundary::locate(&lines, locked, LOCKED, "admit");
    let commit = Boundary::locate(&lines, commit, COMMIT, "issue");
    assert!(begin.entry < locked.issue && locked.entry < commit.issue);
    (host, lines, [begin, locked, commit])
}

fn begin_only(program: &Arc<Prepared>, revision: u64) -> Arc<RefinementHost> {
    // The same frame and selections produce the BEGIN receipt without a COMMIT receipt.
    let host = RefinementHost::with_tool_revision(program, scope(), CITATION, revision);
    host.scripted.reply(KEEP, Labels::NONE);
    let (finished, _) = refinement::record(program, ENTRY, &host);
    assert_returned(program, &finished, KEPT);
    assert_eq!(host.private_attempts(), 1);
    host
}

fn stage(host: &Arc<RefinementHost>, prefix: &str) -> (Arc<TapeHost>, Arc<Journal>) {
    let sink = Arc::new(Journal::default());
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
            Arc::clone(&sink) as Arc<dyn TapeSink>,
            Arc::new(NoPrivateResolution),
        )
        .expect("exact journal cut stages"),
    );
    assert!(!tape.live());
    assert!(sink.0.lock().expect("journal lock").is_empty());
    (tape, sink)
}

fn resume_prefix(
    program: &Arc<Prepared>,
    host: &Arc<RefinementHost>,
    prefix: &[String],
    open_key: Option<&EffectKey>,
) -> (Finished, String) {
    let text = prefix.join("\n");
    let (tape, sink) = stage(host, &text);
    assert_eq!(
        tape.open_calls(),
        open_key
            .into_iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    let finished = run(program, host, &tape);
    assert_eq!(tape.divergence(), None);
    assert!(tape.live());
    let appended = sink.0.lock().expect("journal lock");
    assert_eq!(field(&appended[0], "ev"), Some("resume"));
    assert!(tape.tape().starts_with(&format!("{text}\n")));
    (finished, appended.join("\n"))
}

fn assert_verification_only(events: &[Seen]) {
    assert!(
        events
            .iter()
            .all(|event| matches!(event, Seen::VerifyBegin(_) | Seen::VerifyCommit(_))),
        "{events:?}"
    );
}

#[test]
fn before_issue_each_stage_runs_once_and_uses_the_normal_private_path() {
    let program = support::prepared(PROGRAM);
    let (_, lines, [begin, locked, commit]) = written_turn(&program);
    let calls = [
        Seen::Begin(begin.key.clone()),
        Seen::Locked(locked.key.clone()),
        Seen::Commit(commit.key.clone()),
    ];
    let cuts = [
        (&begin, RefinementHost::new(&program, scope(), CITATION), 2),
        (&locked, begin_only(&program, 1), 1),
        (&commit, begin_only(&program, 1), 1),
    ];
    for (index, (boundary, host, expected_attempts)) in cuts.into_iter().enumerate() {
        host.scripted.reply(REPLACE, Labels::NONE);
        let seen = host.seen().len();
        let initial = host.store().journal().len();
        let attempts = host.private_attempts();
        let (finished, _) = resume_prefix(&program, &host, &lines[..boundary.issue], None);
        assert_returned(&program, &finished, REPLACED);
        assert_eq!(host.private_attempts(), attempts + expected_attempts);
        let events = host.seen();
        let issued: Vec<_> = events[seen..]
            .iter()
            .filter(|event| {
                matches!(event, Seen::Begin(_) | Seen::Locked(_) | Seen::Commit(_))
            })
            .cloned()
            .collect();
        assert_eq!(issued, calls[index..]);
        assert_eq!(host.store().journal().len(), initial + 2);
    }
}

#[test]
fn issued_effects_fail_closed_and_the_error_replays() {
    let program = support::prepared(PROGRAM);
    let (_, lines, boundaries) = written_turn(&program);
    for boundary in &boundaries {
        let host = if boundary.builtin == BEGIN {
            RefinementHost::new(&program, scope(), CITATION)
        } else {
            begin_only(&program, 1)
        };
        let seen = host.seen().len();
        let initial = host.store().journal().len();
        let attempts = host.private_attempts();
        let prefix = &lines[..=boundary.issue];
        let (finished, appended) = resume_prefix(&program, &host, prefix, Some(&boundary.key));
        assert_interrupted(&program, &finished, boundary);
        assert_eq!(host.private_attempts(), attempts);
        let failure: Vec<_> = appended
            .lines()
            .filter(|line| has_event(line, "interrupted", &boundary.key.to_string()))
            .collect();
        assert_eq!(failure.len(), 1, "{appended}");
        assert_eq!(field(failure[0], "how"), Some("failed"));
        assert_verification_only(&host.seen()[seen..]);

        let text = format!("{}\n{appended}", prefix.join("\n"));
        let (played, tape) = refinement::replay(
            &program,
            ENTRY,
            &host,
            &text,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        );
        assert_interrupted(&program, &played, boundary);
        assert_eq!(host.private_attempts(), attempts);
        assert_eq!(tape.divergence(), None);
        assert_verification_only(&host.seen()[seen..]);
        assert_eq!(host.store().journal().len(), initial);
    }
}

#[test]
fn completed_commit_resumes_only_with_its_authoritative_receipt() {
    let program = support::prepared(PROGRAM);
    let (original, lines, [begin, _, commit]) = written_turn(&program);
    let prefix = &lines[..=commit.entry];
    let seen = original.seen().len();
    let initial = original.store().journal().len();
    let attempts = original.private_attempts();
    let (finished, _) = resume_prefix(&program, &original, prefix, None);
    assert_returned(&program, &finished, REPLACED);
    assert_eq!(original.private_attempts(), attempts);
    let trace = original.seen();
    assert!(trace[seen..].contains(&Seen::VerifyBegin(begin.key)));
    assert!(trace[seen..].contains(&Seen::VerifyCommit(commit.key)));
    assert_verification_only(&trace[seen..]);
    assert_eq!(original.store().journal().len(), initial);

    let wrong_turn = original.another_turn(&program);
    assert_rejected_prefix(
        &program,
        &wrong_turn,
        &lines[..=begin.entry],
        "unverified begin receipt",
    );
    let without_commit = begin_only(&program, 1);
    assert_rejected_prefix(
        &program,
        &without_commit,
        prefix,
        "unverified commit receipt",
    );
}

#[test]
fn locked_answer_from_a_different_evidence_revision_cannot_resume() {
    let program = support::prepared(PROGRAM);
    let (_, lines, [_, locked, _]) = written_turn(&program);
    let different = begin_only(&program, 2);
    assert_rejected_prefix(
        &program,
        &different,
        &lines[..=locked.entry],
        "differs from the tape's",
    );
}

fn assert_rejected_prefix(
    program: &Arc<Prepared>,
    host: &Arc<RefinementHost>,
    prefix: &[String],
    reason: &str,
) {
    let initial = host.store().journal().len();
    let seen = host.seen().len();
    let attempts = host.private_attempts();
    let (tape, sink) = stage(host, &prefix.join("\n"));
    let finished = run(program, host, &tape);
    let Outcome::Raised(error) = finished.outcome else {
        panic!("a mismatched result must fail before the staged switch");
    };
    assert_eq!(error.kind(program), "Replay", "{error:?}");
    assert_eq!(host.private_attempts(), attempts);
    assert!(
        tape.divergence().is_some_and(|why| why.contains(reason)),
        "{error:?}"
    );
    assert!(!tape.live());
    assert!(sink.0.lock().expect("journal lock").is_empty());
    assert_verification_only(&host.seen()[seen..]);
    assert_eq!(host.store().journal().len(), initial);
}
