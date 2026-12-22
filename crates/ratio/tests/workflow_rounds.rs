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

fn rounds(cap: Int) -> [Int] {
  workflow.loop_until_dry::<[Int]>([], |i, previous| {
    let _ = tools.read_file("round-{i}")
    {state: previous + [i], added: if i == 2 { 1 } else { 0 }}
  }, max_rounds: cap, dry_after: 2)
}
"#;

struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct DefaultResolver;
impl Resolver for DefaultResolver {}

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

fn run(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>, cap: i64) -> String {
    host.load(program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", "rounds").unwrap(),
        vec![Value::int(cap)],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        tape.clone(),
    )
    .expect("round workflow starts")
    .with_tape(tape.clone());
    match ratio::block_on(evaluation).outcome {
        Outcome::Returned(value) => ratio::interp::to_json_text(program, &value),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn paths(host: &ScriptedHost) -> Vec<String> {
    host.seen()
        .iter()
        .map(|call| call.args[0].1.as_text().expect("round path").to_owned())
        .collect()
}

#[test]
fn rounds_stop_at_the_cap_before_reaching_the_dry_streak() {
    let program = prepared();
    let inner = host();
    let tape = Arc::new(TapeHost::record(
        inner.clone(),
        RecordOptions::new(KEY).unwrap(),
    ));
    assert_eq!(run(&program, &inner, &tape, 3), "[1,2,3]");
    assert_eq!(paths(&inner), ["round-1", "round-2", "round-3"]);
}

#[test]
fn resumed_rounds_reuse_answers_and_finish_the_dry_streak() {
    let program = prepared();
    let inner = host();
    let recording = Arc::new(TapeHost::record(
        inner.clone(),
        RecordOptions::new(KEY).unwrap(),
    ));
    let cap = 8;
    let expected = "[1,2,3,4]";
    assert_eq!(run(&program, &inner, &recording, cap), expected);
    assert_eq!(paths(&inner), ["round-1", "round-2", "round-3", "round-4"]);

    // Cut just after the third round's answer, before the round that completes the streak.
    let recorded = recording.tape();
    let lines: Vec<_> = recorded.lines().collect();
    let third_answer = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.starts_with("{\"e\":"))
        .nth(2)
        .expect("third round has a recorded answer")
        .0;
    let prefix = &lines[..=third_answer];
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
            Arc::new(DefaultResolver),
        )
        .expect("recorded round prefix can resume"),
    );

    assert_eq!(run(&program, &resumed_host, &resumed, cap), expected);
    assert_eq!(paths(&resumed_host), ["round-4"]);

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
        .expect("completed journal can replay"),
    );
    assert_eq!(run(&program, &replay_host, &replay, cap), expected);
    assert!(replay.divergence().is_none());
    assert!(replay_host.seen().is_empty());
}
