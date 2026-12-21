//! Both branch replies are durable at the cut, but neither branch has recorded its steps.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::Scope;
use ratio_eval::host::{Host, ToolClass};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [19; 32];
const SOURCE: &str = r#"
fn main() -> [Int] {
  par_map([0, 1], |branch: Int| {
    let _ = tools.read_file("branch-{branch}")
    branch
  })
}
"#;

struct Continuation;

impl Resolver for Continuation {}

impl TapeSink for Continuation {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new(
        "turn",
        Scope {
            width: 2,
            ..Scope::session()
        },
    ));
    host.tool(
        "read_file",
        ToolClass::abort(true),
        Behaviour::Reply(Value::text("contents")),
    );
    host
}

fn evaluate(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) {
    host.load(program);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    match support::with_timeout(move || ratio_eval::block_on(eval)).outcome {
        Outcome::Returned(value) => assert_eq!(ratio_eval::to_json_text(program, &value), "[0,1]"),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn two_reply_prefix(recording: &str) -> String {
    let lines: Vec<_> = recording.lines().collect();
    let (second, _) = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("{\"e\":"))
        .nth(1)
        .expect("both parallel reads answered");
    let prefix = &lines[..=second];
    assert!(
        prefix.iter().all(|line| !line.contains("\"ev\":\"steps\"")),
        "the second answer must precede both branch step totals"
    );
    prefix.join("\n")
}

fn resume(program: &Arc<Prepared>, prefix: &str, seed: u64) -> String {
    let host = host();
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&host) as Arc<dyn Host>,
            prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::from_millis(1),
                limit: None,
                permute: Some(seed),
            },
            Arc::new(Continuation),
            Arc::new(Continuation),
        )
        .expect("both replies form a valid resume prefix"),
    );
    assert_eq!(tape.open_calls(), [] as [String; 0]);
    evaluate(program, &host, &tape);
    assert!(tape.live(), "permutation {seed} crossed the barrier");
    assert!(host.seen().is_empty(), "neither read should run again");
    let joined = tape.tape();
    let continuation = joined.strip_prefix(prefix).expect("prefix retained");
    assert_eq!(continuation.matches("\"ev\":\"resume\"").count(), 1);
    assert_eq!(continuation.matches("\"ev\":\"steps\"").count(), 2);
    joined
}

fn stable_lines(tape: &str) -> Vec<&str> {
    // The switch records actual elapsed time. Retain the sequence and every other field in order.
    tape.lines()
        .map(|line| {
            if line.contains("\"ev\":\"resume\"") {
                line.split_once(",\"us\":").expect("resume elapsed time").0
            } else {
                line
            }
        })
        .collect()
}

#[test]
fn two_durable_replies_join_in_the_same_order_under_permuted_replay() {
    let program = support::prepared(SOURCE);
    let original = host();
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    evaluate(&program, &original, &recording);
    assert_eq!(original.seen().len(), 2);
    let prefix = two_reply_prefix(&recording.tape());

    let reference = resume(&program, &prefix, 1);
    // Replay forces the seed odd.
    for seed in (3..=33).step_by(2) {
        let joined = resume(&program, &prefix, seed);
        assert_eq!(
            stable_lines(&joined),
            stable_lines(&reference),
            "seed {seed}"
        );
    }

    let host = host();
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&host) as Arc<dyn Host>,
            &reference,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined journal verifies"),
    );
    evaluate(&program, &host, &replay);
    assert!(host.seen().is_empty());
}
