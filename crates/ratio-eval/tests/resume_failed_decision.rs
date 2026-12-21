//! A durable interruption decision survives another cut before its answer entry.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{EffectKey, Host, ToolClass, ToolInvocation, ToolOutcome};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [7; 32];

struct Sink;

impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct Unknown;

impl Resolver for Unknown {}

#[derive(Default)]
struct LateAnswer(AtomicUsize);

impl Resolver for LateAnswer {
    fn tool(&self, _: &FrameCtx, _: &EffectKey, _: &ToolInvocation) -> Resolution<ToolOutcome> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Resolution::Answer(Ok(ToolOutcome {
            value: Value::text("late success"),
        }))
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.tool(
        "read_file",
        ToolClass::abort(true),
        Behaviour::Reply(Value::text("original success")),
    );
    host
}

fn run(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> Outcome {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(evaluation)).outcome
}

fn resume(host: &Arc<ScriptedHost>, prefix: &str, resolver: Arc<dyn Resolver>) -> Arc<TapeHost> {
    Arc::new(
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
            resolver,
        )
        .expect("valid prefix"),
    )
}

fn prefix_through(tape: &str, event: impl Fn(&str) -> bool) -> String {
    let lines: Vec<_> = tape.lines().collect();
    let cut = lines
        .iter()
        .position(|line| event(line))
        .expect("cut event");
    lines[..=cut].join("\n")
}

fn interrupted_failure(program: &Prepared, outcome: Outcome) -> String {
    let Outcome::Raised(error) = outcome else {
        panic!("the interrupted call should fail");
    };
    assert_eq!(error.kind(program), "ToolFailed");
    let message = error.message().expect("failure message");
    assert!(
        message.contains("a restart interrupted this call"),
        "{message}"
    );
    ratio_eval::to_json_text(program, error.value())
}

#[test]
fn the_next_resume_keeps_a_durable_failed_decision_even_if_the_journal_now_answers() {
    let program = support::prepared(
        r#"
fn main() -> Str {
  tools.read_file("fixture")
  "done"
}
"#,
    );
    let original = host();
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).unwrap(),
    ));
    assert!(matches!(
        run(&program, &original, &recording),
        Outcome::Returned(_)
    ));
    let first_cut = prefix_through(&recording.tape(), |line| line.contains("\"ev\":\"admit\""));

    let first_host = host();
    let first = resume(&first_host, &first_cut, Arc::new(Unknown));
    let expected = interrupted_failure(&program, run(&program, &first_host, &first));
    assert!(first_host.seen().is_empty());
    let second_cut = prefix_through(&first.tape(), |line| {
        line.contains("\"ev\":\"interrupted\"") && line.contains("\"how\":\"failed\"")
    });
    assert!(!second_cut.lines().any(|line| line.starts_with("{\"e\":")));

    let late = Arc::new(LateAnswer::default());
    let second_host = host();
    let second = resume(
        &second_host,
        &second_cut,
        Arc::clone(&late) as Arc<dyn Resolver>,
    );
    assert_eq!(
        interrupted_failure(&program, run(&program, &second_host, &second)),
        expected
    );
    assert_eq!(late.0.load(Ordering::Relaxed), 0);
    assert!(second_host.seen().is_empty());
    let joined = second.tape();
    assert_eq!(
        joined.matches("\"ev\":\"interrupted\"").count(),
        1,
        "{joined}"
    );

    let replay_host = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&replay_host) as Arc<dyn Host>,
            &joined,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined tape verifies"),
    );
    assert_eq!(
        interrupted_failure(&program, run(&program, &replay_host, &replay)),
        expected
    );
    assert!(replay.divergence().is_none());
    assert!(replay_host.seen().is_empty());
}
