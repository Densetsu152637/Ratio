//! `meta.harness` over the packages a host declares when it prepares a turn.

use std::sync::Arc;

use ratio::frame::Scope;
use ratio::interp::host::Host;
use ratio::interp::scripted::ScriptedHost;
use ratio::interp::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio::interp::{self, CancelToken, Limits, Outcome, Prepared, Value};
use ratio::names::{Area, Limits as LoadLimits, Loader, PackageName};
use ratio::{
    Loaded, MemoryRegistry, PackageId, QualifiedName, RelPath, SlotAdmissionError, Source,
    prepare_with_host_packages,
};

const SESSION: Source = Source::Authored(Area::Session);
const NEXT_TURN: &str = "available from the next turn";

const USER: &str = r#"
fn run(name: Str) -> Untrusted<Str> {
  let h = meta.harness::<harness(Untrusted<Str>) -> Untrusted<Str>>(name)
  h("in")
}
fn ask() -> Untrusted<Str> { run("candidate") }
fn ask_trusted() -> Str {
  let h = meta.harness::<harness(Untrusted<Str>) -> Str>("critics.strict")
  h("in")
}
"#;

const CANDIDATE: &str = r#"
pub harness candidate(input: Untrusted<Str>) -> Untrusted<Str> { "ran:{input}" }
harness hidden(input: Untrusted<Str>) -> Untrusted<Str> { input }
"#;

const PLAIN: &str = r#"
pub harness candidate(input: Untrusted<Str>) -> Str { "plain" }
"#;

fn load(source: Source, name: &str, text: &str) -> Loaded {
    let mut registry = MemoryRegistry::new();
    let id = PackageId::new(source.clone(), PackageName::parse(name).unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&id, path.clone());
    registry.add_file(&id, path, text.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let qualified = match source {
        Source::Authored(_) => format!("authored:session/{name}"),
        other => format!("{other}:{name}"),
    };
    Loader::new(&registry, &builtin).load(&QualifiedName::parse(&qualified).unwrap())
}

fn prepare(packages: &[&Loaded]) -> Result<Arc<Prepared>, SlotAdmissionError> {
    let user = load(Source::User, "app", USER);
    prepare_with_host_packages(&user, packages, LoadLimits::default())
}

fn program() -> Arc<Prepared> {
    prepare(&[&load(SESSION, "candidate", CANDIDATE)]).expect("prepares")
}

fn choice(package: &str, harness: &str) -> Value {
    Value::record(vec![
        ("package", Value::text(package)),
        ("harness", Value::text(harness)),
    ])
    .unwrap()
}

fn host(p: &Arc<Prepared>, answer: Option<Value>) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(p);
    if let Some(answer) = answer {
        host.op("meta.harness", Ok(answer));
    }
    host
}

/// The result as text, or `raise <kind> <message>`.
fn run(
    p: &Arc<Prepared>,
    entry: &str,
    host: &Arc<ScriptedHost>,
    tape: Option<&Arc<TapeHost>>,
) -> String {
    let entry = p.find_root("main.ratio", entry).expect("an entry");
    let effects: Arc<dyn Host> = match tape {
        Some(tape) => Arc::clone(tape) as Arc<dyn Host>,
        None => Arc::clone(host) as Arc<dyn Host>,
    };
    let mut eval = interp::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        effects,
    )
    .expect("starts");
    if let Some(tape) = tape {
        eval = eval.with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    }
    match &interp::block_on(eval).outcome {
        Outcome::Returned(v) => interp::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

fn answered(entry: &str, answer: Option<Value>) -> String {
    let p = program();
    run(&p, entry, &host(&p, answer), None)
}

const CHOSEN: &str = "authored:session/candidate";

#[test]
fn a_declared_harness_is_loaded_and_run() {
    assert_eq!(
        answered("ask", Some(choice(CHOSEN, "candidate"))),
        "\"ran:in\""
    );
}

#[test]
fn an_undeclared_package_is_not_found_until_the_next_turn() {
    let out = answered(
        "ask",
        Some(choice("authored:session/written_now", "candidate")),
    );
    assert!(out.starts_with("raise NotFound"), "{out}");
    assert!(out.contains(NEXT_TURN), "{out}");
}

#[test]
fn a_missing_or_private_harness_is_not_found() {
    for harness in ["hidden", "absent"] {
        let out = answered("ask", Some(choice(CHOSEN, harness)));
        assert!(out.starts_with("raise NotFound"), "{out}");
    }
}

#[test]
fn a_wrong_type_and_a_refusing_host_are_errors() {
    let out = answered("ask", Some(Value::text("candidate")));
    assert!(out.starts_with("raise Invalid"), "{out}");
    let out = answered("ask", None);
    assert!(out.starts_with("raise "), "{out}");
}

#[test]
fn an_authored_or_project_harness_never_returns_trusted_text() {
    let out = answered("ask_trusted", Some(choice(CHOSEN, "candidate")));
    assert!(out.starts_with("raise Invalid"), "{out}");
    for (source, name, fits) in [
        (Source::Project, "project:candidate", false),
        (Source::User, "user:candidate", true),
    ] {
        let package = load(source, "candidate", PLAIN);
        let p = prepare(&[&package]).expect("prepares");
        let out = run(
            &p,
            "ask_trusted",
            &host(&p, Some(choice(name, "candidate"))),
            None,
        );
        if fits {
            assert_eq!(out, "\"plain\"");
        } else {
            assert!(out.starts_with("raise Invalid"), "{out}");
        }
    }
}

#[test]
fn the_declared_packages_are_limited() {
    let one = load(SESSION, "candidate", CANDIDATE);
    let many = vec![&one; interp::MAX_DECLARED_PACKAGES + 1];
    assert!(matches!(
        prepare(&many),
        Err(SlotAdmissionError::Declare(
            interp::DeclareError::TooManyPackages
        ))
    ));
    let filler = format!("{CANDIDATE}//{}\n", "x".repeat(60 * 1024));
    let big: Vec<Loaded> = (0..5)
        .map(|i| load(SESSION, &format!("big{i}"), &filler))
        .collect();
    let big: Vec<&Loaded> = big.iter().collect();
    assert!(big.len() * filler.len() > interp::MAX_DECLARED_BYTES);
    assert!(matches!(
        prepare(&big),
        Err(SlotAdmissionError::PackagesTooLarge)
    ));
}

fn record(p: &Arc<Prepared>) -> String {
    let live = host(p, Some(choice(CHOSEN, "candidate")));
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    assert_eq!(run(p, "ask", &live, Some(&tape)), "\"ran:in\"");
    tape.tape()
}

/// Replays `text` on a host that is never asked. `None` when the tape does not load.
fn replay(p: &Arc<Prepared>, text: &str) -> Option<String> {
    let other = host(p, None);
    let tape = TapeHost::replay(
        Arc::clone(&other) as Arc<dyn Host>,
        text,
        ReplayOptions::default(),
    )
    .ok()?;
    Some(run(p, "ask", &other, Some(&Arc::new(tape))))
}

#[test]
fn a_replay_reproduces_the_load_and_refuses_a_changed_hash() {
    let p = program();
    let text = record(&p);
    let hash = p.closure_hash(CHOSEN).expect("a hash");
    let hex = ratio::checker::hex(&hash);
    assert!(text.contains(&hex), "the tape names the closure hash");
    assert_eq!(replay(&p, &text).as_deref(), Some("\"ran:in\""));

    let tampered = text.replace(&hex, &"0".repeat(64));
    let out = replay(&p, &tampered);
    assert!(
        out.as_ref().is_none_or(|o| o.starts_with("raise ")),
        "{out:?}"
    );

    let changed = CANDIDATE.replace("ran:", "changed:");
    let other = prepare(&[&load(SESSION, "candidate", &changed)]).expect("prepares");
    let out = replay(&other, &text);
    assert!(
        out.as_ref().is_none_or(|o| o.starts_with("raise ")),
        "{out:?}"
    );
}

struct Sink;

impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct Unused;

impl Resolver for Unused {}

/// Resumes from the lines of `text` before its end, on a host that answers `meta.harness` only
/// with `answer`.
fn resume(p: &Arc<Prepared>, text: &str, answer: Option<Value>) -> Option<String> {
    let prefix = text
        .lines()
        .take_while(|line| !line.starts_with("{\"end\":"))
        .collect::<Vec<_>>()
        .join("\n");
    let other = host(p, answer);
    let tape = TapeHost::resume(
        Arc::clone(&other) as Arc<dyn Host>,
        &prefix,
        ResumeOptions {
            redaction_key: [7; 32],
            mode: RecordMode::Default,
            since_start: std::time::Duration::ZERO,
            limit: None,
            permute: None,
        },
        Arc::new(Sink),
        Arc::new(Unused),
    )
    .ok()?;
    Some(run(p, "ask", &other, Some(&Arc::new(tape))))
}

fn refused(out: Option<&str>) -> bool {
    out.is_none_or(|o| o.starts_with("raise "))
}

#[test]
fn a_resume_takes_the_recorded_load_and_refuses_a_changed_package() {
    let p = program();
    let text = record(&p);
    assert_eq!(resume(&p, &text, None).as_deref(), Some("\"ran:in\""));

    let changed = CANDIDATE.replace("ran:", "changed:");
    let other = prepare(&[&load(SESSION, "candidate", &changed)]).expect("prepares");
    let out = resume(&other, &text, None);
    assert!(refused(out.as_deref()), "{out:?}");
}

#[test]
fn a_recorded_answer_without_its_closure_hash_is_refused() {
    let p = program();
    let text = record(&p);
    let hex = ratio::checker::hex(&p.closure_hash(CHOSEN).expect("a hash"));
    let without = text.replace(&format!("\"closure\":[\"s\",\"{hex}\"],"), "");
    assert_ne!(without, text);
    let changed = CANDIDATE.replace("ran:", "changed:");
    let other = prepare(&[&load(SESSION, "candidate", &changed)]).expect("prepares");
    for p in [&p, &other] {
        let out = replay(p, &without);
        assert!(refused(out.as_deref()), "replay: {out:?}");
        let out = resume(p, &without, None);
        assert!(refused(out.as_deref()), "resume: {out:?}");
    }
}
