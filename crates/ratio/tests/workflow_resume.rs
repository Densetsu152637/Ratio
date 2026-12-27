use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio::frame::{FrameCtx, Scope};
use ratio::host::{EffectKey, Operation};
use ratio::tape::{RecordMode, RecordOptions, ReplayOptions, Resolution, Tape, TapeError};
use ratio::{
    CancelToken, Labels, Limits, Outcome, Prepared, Resolver, ResumeOptions, ScriptedHost,
    TapeHost, TapeSink, Value,
};

const KEY: [u8; 32] = [23; 32];
const SPAWN: &str = "agents.spawn_as";
const JOIN: &str = "agents.join_as";
const FINISHED: &str = "task-finished";
const RUNNING: &str = "task-running";
const UNTOUCHED: &str = "task-untouched";
const SOURCE: &str = r#"
import std:workflow

type Report = { title: Str, count: Int }

fn inspect(label: Str) -> Untrusted<Report> {
  workflow.agent({run: "resume", phase: "review", label, profile: "critic"}, |opts| {
    let task = agents.spawn_as::<Report>(label, opts: opts)
    agents.join_as::<Report>(task)
  })
}

fn main() -> [Untrusted<Report>] {
  let finished = inspect("finished")
  let running = inspect("running")
  let untouched = inspect("untouched")
  [finished, running, untouched]
}
"#;

struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct NoInterruptedOperations;

impl Resolver for NoInterruptedOperations {
    fn operation(&self, _: &FrameCtx, key: &EffectKey, op: &Operation) -> Resolution<Value> {
        panic!(
            "the prefix contains no unresolved operation: {key} {}",
            op.builtin
        );
    }
}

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

fn host(spawns: &[&str], reports: &[(&str, i64)]) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    for id in spawns {
        host.op(SPAWN, Ok(Value::text(id)));
    }
    for (title, count) in reports {
        let json = format!(r#"{{"title":"{title}","count":{count}}}"#);
        host.op(JOIN, Ok(Value::json_from_str(&json, Labels::NONE).unwrap()));
    }
    host
}

fn assert_reports(
    program: &Arc<Prepared>,
    host: &ScriptedHost,
    tape: &Arc<TapeHost>,
    expected: &[(&str, i64)],
) {
    host.load(program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", "main").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        tape.clone(),
    )
    .expect("workflow starts")
    .with_tape(tape.clone());
    let reports = match ratio::block_on(evaluation).outcome {
        Outcome::Returned(value) => value.elements().expect("typed workflow reports"),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    };
    assert_eq!(reports.len(), expected.len());
    for (report, &(title, count)) in reports.iter().zip(expected) {
        assert_eq!(report.field("title").unwrap().as_text(), Some(title));
        assert_eq!(report.field("count").unwrap().as_int(), Some(count));
    }
}

fn assert_operations(host: &ScriptedHost, expected: &[(&str, &str, &str)]) {
    let operations = host.operations();
    assert_eq!(operations.len(), expected.len(), "{operations:?}");
    for (operation, &(builtin, arg, text)) in operations.iter().zip(expected) {
        assert_eq!(&*operation.builtin, builtin);
        let (_, value) = operation
            .args
            .iter()
            .find(|(name, _)| &**name == arg)
            .expect("recorded host argument");
        assert_eq!(value.as_text(), Some(text), "{builtin} {arg}");
    }
}

#[test]
fn resume_reuses_finished_report_and_joins_the_recorded_running_task() {
    let program = prepared();
    let original_reports = [
        ("finished", 1),
        ("fixture-running", 2),
        ("fixture-untouched", 3),
    ];
    let original = host(&[FINISHED, RUNNING, UNTOUCHED], &original_reports);
    let recording = Arc::new(TapeHost::record(
        original.clone(),
        RecordOptions::new(KEY).unwrap().mode(RecordMode::Full),
    ));
    assert_reports(&program, &original, &recording, &original_reports);
    let original_operations = [
        (SPAWN, "brief", "finished"),
        (JOIN, "task", FINISHED),
        (SPAWN, "brief", "running"),
        (JOIN, "task", RUNNING),
        (SPAWN, "brief", "untouched"),
        (JOIN, "task", UNTOUCHED),
    ];
    assert_operations(&original, &original_operations);
    assert_eq!(original.events().len(), 6);

    // Keep the finished join and the second spawn's task ID, before its join is issued.
    let recorded = recording.tape();
    let lines: Vec<_> = recorded.lines().collect();
    let cut = lines
        .iter()
        .position(|line| line.starts_with(r#"{"e":"#) && line.contains(RUNNING))
        .expect("the second spawn wrote its task ID");
    let prefix = &lines[..=cut];
    let issued: Vec<_> = prefix
        .iter()
        .filter(|line| line.contains(r#""ev":"issue""#))
        .filter_map(|line| line.split_once(r#""b":""#))
        .map(|(_, builtin)| builtin.split_once('"').unwrap().0)
        .collect();
    assert_eq!(issued, [SPAWN, JOIN, SPAWN]);

    let journal = Arc::new(Journal(Mutex::new(
        prefix.iter().map(|line| (*line).to_owned()).collect(),
    )));
    let resumed_reports = [("finished", 1), ("running", 20), ("untouched", 30)];
    let resumed_host = host(&[UNTOUCHED], &resumed_reports[1..]);
    let resumed = Arc::new(
        TapeHost::resume(
            resumed_host.clone(),
            &prefix.join("\n"),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Full,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            journal.clone(),
            Arc::new(NoInterruptedOperations),
        )
        .expect("the recording can resume after the second spawn answer"),
    );
    assert_eq!(resumed.open_calls().len(), 0);
    assert_reports(&program, &resumed_host, &resumed, &resumed_reports);
    assert!(resumed.live());
    assert!(resumed.divergence().is_none());
    assert_operations(&resumed_host, &original_operations[3..]);
    assert_eq!(resumed.suppressed().len(), 3);
    assert_eq!(resumed_host.events().len(), 3);

    let completed = journal.0.lock().unwrap().join("\n");
    let replay_host = host(&[], &[]);
    let replay = Arc::new(
        TapeHost::replay(
            replay_host.clone(),
            &completed,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("the joined tape loads for strict replay"),
    );
    assert_reports(&program, &replay_host, &replay, &resumed_reports);
    assert!(replay.divergence().is_none());
    assert_operations(&replay_host, &[]);
    assert_eq!(replay.suppressed().len(), 6);
    assert_eq!(replay_host.events().len(), 0);
}
