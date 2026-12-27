use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio::frame::Scope;
use ratio::host::ToolClass;
use ratio::scripted::Behaviour;
use ratio::tape::{RecordMode, RecordOptions, ReplayOptions, Tape, TapeError};
use ratio::{
    CancelToken, Limits, Outcome, Prepared, Resolver, ResumeOptions, ScriptedHost, TapeHost,
    TapeSink, Value,
};

const KEY: [u8; 32] = [7; 32];
const SOURCE: &str = r#"
import std:workflow

fn run_pipeline() -> [Result<Int>] {
  workflow.pipeline([1], [
    |value| {
      workflow.log("run", "stage one: {value}")
      tools.read_file("stage-one-{value}")
      value + 10
    },
    |value| {
      tools.read_file("stage-two-{value}")
      workflow.log("run", "stage two: {value}")
      value * 2
    },
  ])
}
"#;

struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct NoInFlightCalls;
impl Resolver for NoInFlightCalls {}

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let builtin = ratio::StdRegistry::embedded();
    let loaded = ratio::Loader::new(&registry, &builtin)
        .load(&ratio::QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text("synthetic content")),
    );
    host
}

fn run(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> String {
    host.load(program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", "run_pipeline").unwrap(),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        tape.clone(),
    )
    .expect("pipeline starts")
    .with_tape(tape.clone());
    match ratio::block_on(evaluation).outcome {
        Outcome::Returned(value) => ratio::interp::to_json_text(program, &value),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn paths(host: &ScriptedHost) -> Vec<String> {
    host.seen()
        .iter()
        .map(|call| call.args[0].1.as_text().expect("stage path").to_owned())
        .collect()
}

fn assert_logs(program: &Prepared, host: &ScriptedHost, expected: &[&str]) {
    let events = host.events();
    assert_eq!(events.len(), expected.len(), "{events:?}");
    for (event, &message) in events.iter().zip(expected) {
        let (_, data) = event
            .args
            .iter()
            .find(|(name, _)| &**name == "data")
            .expect("workflow log data");
        let payload = ratio::interp::to_json_text(program, data);
        assert!(payload.contains(message), "{payload}");
    }
}

#[test]
fn pipeline_resumes_after_a_committed_stage_without_redelivering_its_effects() {
    let program = prepared();
    let original_host = host();
    let recording = Arc::new(TapeHost::record(
        original_host.clone(),
        RecordOptions::new(KEY).unwrap(),
    ));
    let expected = r#"[{"kind":"ok","value":22}]"#;
    assert_eq!(run(&program, &original_host, &recording), expected);
    assert_eq!(paths(&original_host), ["stage-one-1", "stage-two-11"]);
    assert_logs(&program, &original_host, &["stage one: 1", "stage two: 11"]);

    // The first answer follows stage one's log and precedes stage two's issue.
    let recorded = recording.tape();
    let lines: Vec<_> = recorded.lines().collect();
    let first_answer = lines
        .iter()
        .position(|line| line.starts_with("{\"e\":"))
        .expect("stage one has a recorded answer");
    let prefix = &lines[..=first_answer];
    let journal = Arc::new(Journal(Mutex::new(
        prefix.iter().map(|line| (*line).to_owned()).collect(),
    )));
    let resumed_host = host();
    let resumed = Arc::new(
        TapeHost::resume(
            resumed_host.clone(),
            &prefix.join("\n"),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            journal.clone(),
            Arc::new(NoInFlightCalls),
        )
        .expect("pipeline prefix can resume"),
    );

    assert_eq!(resumed.open_calls().len(), 0);
    assert_eq!(run(&program, &resumed_host, &resumed), expected);
    assert_eq!(paths(&resumed_host), ["stage-two-11"]);
    assert_logs(&program, &resumed_host, &["stage two: 11"]);

    let joined = journal.0.lock().unwrap().join("\n");
    let replay_host = host();
    let replay = Arc::new(
        TapeHost::replay(
            replay_host.clone(),
            &joined,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined journal can replay"),
    );

    assert_eq!(run(&program, &replay_host, &replay), expected);
    assert!(replay.divergence().is_none());
    assert_eq!(replay_host.seen().len(), 0);
    assert_eq!(replay_host.events().len(), 0);
}
