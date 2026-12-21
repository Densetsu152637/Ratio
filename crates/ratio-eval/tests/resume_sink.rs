//! The resume barrier must make its activation writes durable before releasing live effects.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::frame::Scope;
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    Event, RecordMode, RecordOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Finished, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [7; 32];
const PROGRAM: &str = r#"
fn main() -> Str {
  tools.read_file("before")
  session.emit("progress", json.parse("1"))
  tools.read_file("after")
  "done"
}
"#;

#[derive(Default)]
struct Journal {
    attempts: Mutex<Vec<String>>,
    fail_at: Option<usize>,
}

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        assert!(!line.contains('\n'));
        let mut attempts = self.attempts.lock().unwrap();
        let index = attempts.len();
        attempts.push(line.to_owned());
        if self.fail_at == Some(index) {
            return Err(TapeError("resume fixture refused the append".into()));
        }
        Ok(())
    }
}

struct Reissue;

impl Resolver for Reissue {}

fn scripted_host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.tool(
        "read_file",
        ratio_eval::host::ToolClass::abort(false),
        Behaviour::Reply(Value::text("text")),
    );
    host
}

fn evaluate(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> Finished {
    host.load(program);
    let entry = program.find("main.ratio", "main").expect("fixture entry");
    let evaluation = ratio_eval::evaluate_with(
        program.clone(),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        tape.clone(),
    )
    .expect("fixture starts")
    .with_tape(tape.clone());
    support::with_timeout(move || ratio_eval::block_on(evaluation))
}

fn assert_done(program: &Prepared, finished: &Finished) {
    match &finished.outcome {
        Outcome::Returned(value) => {
            assert_eq!(ratio_eval::to_json_text(program, value), "\"done\"");
        }
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn fixture() -> (Arc<Prepared>, String) {
    let program = support::prepared(PROGRAM);
    let host = scripted_host();
    let tape = Arc::new(TapeHost::record(
        host.clone(),
        RecordOptions::new(KEY).expect("nonzero redaction key"),
    ));
    assert_done(&program, &evaluate(&program, &host, &tape));
    let recording = tape.tape();
    let lines: Vec<_> = recording.lines().collect();
    let entry = lines
        .iter()
        .position(|line| line.starts_with("{\"e\":"))
        .expect("recorded tool answer");
    (program, lines[..=entry].join("\n"))
}

fn stage(prefix: &str, host: &Arc<ScriptedHost>, journal: &Arc<Journal>) -> Arc<TapeHost> {
    let tape = TapeHost::resume(
        host.clone(),
        prefix,
        ResumeOptions {
            redaction_key: KEY,
            mode: RecordMode::Default,
            since_start: Duration::ZERO,
            limit: None,
            permute: None,
        },
        journal.clone(),
        Arc::new(Reissue),
    )
    .expect("valid recorded prefix");
    assert!(!tape.live());
    assert_eq!(
        journal.attempts.lock().unwrap().as_slice(),
        &[] as &[String],
    );
    Arc::new(tape)
}

fn sequence(line: &str) -> Option<u64> {
    let (number, _) = line.strip_prefix("{\"seq\":")?.split_once(',')?;
    Some(number.parse().expect("event sequence number"))
}

fn assert_no_effects(host: &ScriptedHost) {
    assert!(host.seen().is_empty(), "a tool call escaped replay");
    assert!(host.events().is_empty(), "an emit escaped replay");
    assert!(host.operations().is_empty(), "an operation escaped replay");
    assert!(host.model_calls().is_empty(), "a model call escaped replay");
}

fn assert_replay_error(program: &Prepared, finished: &Finished) {
    let Outcome::Raised(error) = &finished.outcome else {
        panic!("resume should have failed");
    };
    assert_eq!(error.kind(program), "Replay", "{:?}", error.message());
}

#[test]
fn unreached_prefix_leaves_sink_and_host_untouched() {
    let (program, prefix) = fixture();
    let sequence = prefix.lines().filter_map(sequence).next_back().unwrap() + 1;
    let unreachable =
        format!(r#"{{"seq":{sequence},"ev":"issue","key":"turn/e999#0","b":"agents.spawn"}}"#);
    let host = scripted_host();
    let journal = Arc::new(Journal::default());
    let tape = stage(&format!("{prefix}\n{unreachable}"), &host, &journal);
    assert_replay_error(&program, &evaluate(&program, &host, &tape));
    assert!(!tape.live());
    assert_no_effects(&host);
    assert_eq!(
        journal.attempts.lock().unwrap().as_slice(),
        &[] as &[String],
    );
}

#[test]
fn failed_activation_append_retires_the_resume_without_live_effects() {
    let (program, prefix) = fixture();
    let last_prefix_sequence = prefix.lines().filter_map(sequence).next_back().unwrap();
    for fail_at in [0, 1] {
        let host = scripted_host();
        let journal = Arc::new(Journal {
            fail_at: Some(fail_at),
            ..Journal::default()
        });
        let tape = stage(&prefix, &host, &journal);
        if fail_at == 1 {
            // Model a branch that finished during replay, without depending on poll order.
            tape.record(Event::Steps {
                branch: "turn/c0#0.b0".into(),
                steps: 1,
            });
            assert_eq!(
                journal.attempts.lock().unwrap().as_slice(),
                &[] as &[String],
            );
        }
        assert_replay_error(&program, &evaluate(&program, &host, &tape));
        assert!(!tape.live());
        assert_no_effects(&host);
        assert!(
            Tape::switch_live(tape.as_ref()).is_err(),
            "a failed switch was retried"
        );

        let attempts = journal.attempts.lock().unwrap();
        assert_eq!(attempts.len(), fail_at + 1);
        assert!(attempts[0].contains("\"ev\":\"resume\""));
        if fail_at == 1 {
            assert!(attempts[1].contains("\"ev\":\"steps\""));
        }
        let sequences: Vec<_> = attempts.iter().filter_map(|line| sequence(line)).collect();
        let expected: Vec<_> = (last_prefix_sequence + 1..).take(fail_at + 1).collect();
        assert_eq!(sequences, expected);
    }
}

#[test]
fn successful_resume_activates_once_and_continues_sequence() {
    let (program, prefix) = fixture();
    let host = scripted_host();
    let journal = Arc::new(Journal::default());
    let tape = stage(&prefix, &host, &journal);
    assert_done(&program, &evaluate(&program, &host, &tape));
    assert!(tape.live());
    let calls = host.seen();
    assert_eq!(calls.len(), 1, "only the tool after the cut runs live");
    assert_eq!(
        ratio_eval::to_json_text(&program, &calls[0].args[0].1),
        "\"after\""
    );
    assert_eq!(host.events().len(), 1);
    assert!(Tape::switch_live(tape.as_ref()).is_err(), "activated twice");

    let attempts = journal.attempts.lock().unwrap();
    assert!(attempts[0].contains("\"ev\":\"resume\""));
    assert_eq!(
        attempts
            .iter()
            .filter(|line| line.contains("\"ev\":\"resume\""))
            .count(),
        1
    );
    let sequences: Vec<_> = prefix
        .lines()
        .chain(attempts.iter().map(String::as_str))
        .filter_map(sequence)
        .collect();
    let expected: Vec<_> = (1_u64..).take(sequences.len()).collect();
    assert_eq!(sequences, expected);
}
