//! `meta.harness` over the packages a host declares when it prepares a turn.

use std::sync::{Arc, Mutex};

use ratio::frame::{FrameCtx, Scope};
use ratio::interp::Labels;
use ratio::interp::host::{Host, HostError};
use ratio::interp::scripted::ScriptedHost;
use ratio::interp::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio::interp::{self, CancelToken, Limits, Outcome, Prepared, Value};
use ratio::names::{Area, Limits as LoadLimits, Loader, PackageName, PluginName};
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

const CALLER: &str = r#"
fn ask() -> Untrusted<Str> {
  let h = meta.harness::<harness(Untrusted<Str>) -> Untrusted<Str>>("chosen")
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
    let is_std = source == Source::Std;
    let qualified = match &source {
        Source::Authored(_) => format!("authored:session/{name}"),
        Source::Plugin(plugin) => format!("plugin:{plugin}/{name}"),
        other => format!("{other}:{name}"),
    };
    let mut registry = MemoryRegistry::new();
    let id = PackageId::new(source, PackageName::parse(name).unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&id, path.clone());
    registry.add_file(&id, path, text.as_bytes().to_vec());
    let empty = MemoryRegistry::new();
    let name = QualifiedName::parse(&qualified).unwrap();
    // The loader reads `std` packages from its built-in registry.
    if is_std {
        return Loader::new(&empty, &registry).load(&name);
    }
    Loader::new(&registry, &empty).load(&name)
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

/// A host that answers `meta.harness` with its own `NotFound`, without the next-turn note.
fn not_found_host(p: &Arc<Prepared>) -> Arc<ScriptedHost> {
    let live = host(p, None);
    live.operation_handler(|_, op| {
        (&*op.builtin == "meta.harness").then(|| {
            Err(HostError::NotFound {
                message: "no such harness".to_owned(),
            })
        })
    });
    live
}

fn record_on(p: &Arc<Prepared>, live: &Arc<ScriptedHost>) -> (String, String) {
    let tape = Arc::new(TapeHost::record(
        Arc::clone(live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let out = run(p, "ask", live, Some(&tape));
    (out, tape.tape())
}

#[test]
fn a_refused_load_replays_and_resumes_with_the_same_message() {
    let p = program();
    let absent = host(&p, Some(choice(CHOSEN, "absent")));
    for live in [absent, not_found_host(&p)] {
        let (out, text) = record_on(&p, &live);
        assert!(out.starts_with("raise NotFound"), "{out}");
        assert_eq!(replay(&p, &text).as_ref(), Some(&out), "replay");
        assert_eq!(resume(&p, &text, None).as_ref(), Some(&out), "resume");
    }
}

/// A tape of 0.11 holds a host's `NotFound` without the next-turn note, which only a live
/// answer is given. A resume shows it: a replay would also compare the edited tape's reply digest.
#[test]
fn a_taped_not_found_without_the_note_is_not_rewritten() {
    let p = program();
    let (out, text) = record_on(&p, &not_found_host(&p));
    assert!(out.contains(NEXT_TURN), "{out}");
    let note = "; a package written during this turn is available from the next turn";
    let old = text.replace(note, "");
    assert_ne!(old, text);
    let plain = "raise NotFound no such harness";
    assert_eq!(resume(&p, &old, None).as_deref(), Some(plain), "resume");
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

/// A caller of `source` loading `target` of `target_source` with `meta.harness`.
fn load_across(source: Source, target_source: Source, target: &str) -> (Arc<Prepared>, String) {
    let caller = load(source, "app", CALLER);
    let package = load(target_source, "candidate", CANDIDATE);
    let p =
        prepare_with_host_packages(&caller, &[&package], LoadLimits::default()).expect("prepares");
    let out = run(
        &p,
        "ask",
        &host(&p, Some(choice(target, "candidate"))),
        None,
    );
    (p, out)
}

#[test]
fn meta_harness_follows_the_import_rule_of_the_calling_package() {
    let plugin = Source::Plugin(PluginName::parse("acme").unwrap());
    let refused_loads = [
        (SESSION, Source::User, "user:candidate"),
        (Source::Project, Source::User, "user:candidate"),
        (plugin.clone(), Source::User, "user:candidate"),
        (Source::Project, SESSION, CHOSEN),
        (plugin, SESSION, CHOSEN),
    ];
    for (caller, target_source, target) in refused_loads {
        let (_, out) = load_across(caller.clone(), target_source, target);
        assert!(
            out.starts_with("raise Denied"),
            "{caller} -> {target}: {out}"
        );
    }
    for caller in [SESSION, Source::User, Source::Std] {
        let (_, out) = load_across(caller.clone(), SESSION, CHOSEN);
        assert_eq!(out, "\"ran:in\"", "{caller}");
    }
}

#[test]
fn a_user_caller_replays_and_resumes_an_authored_load() {
    let p = program();
    let text = record(&p);
    assert_eq!(replay(&p, &text).as_deref(), Some("\"ran:in\""));
    assert_eq!(resume(&p, &text, None).as_deref(), Some("\"ran:in\""));
}

/// A tape of an authored load, edited to name a user package. A `user` caller may make that
/// load, so the edited tape replays; an `authored` caller may not, so the recorded answer is
/// refused and the run does not return the harness's result.
#[test]
fn an_authored_caller_may_not_load_a_user_package_live_or_from_a_tape() {
    let own = load(SESSION, "candidate", CANDIDATE);
    let theirs = load(Source::User, "theirs", CANDIDATE);
    for (source, may) in [(Source::User, true), (SESSION, false)] {
        let caller = load(source, "app", CALLER);
        let p = prepare_with_host_packages(&caller, &[&own, &theirs], LoadLimits::default())
            .expect("prepares");
        let live = host(&p, Some(choice("user:theirs", "candidate")));
        let out = run(&p, "ask", &live, None);
        assert_eq!(out.starts_with("raise Denied"), !may, "{out}");

        let hex = |name: &str| ratio::checker::hex(&p.closure_hash(name).expect("a hash"));
        let text = record(&p);
        let edited = text
            .replace(CHOSEN, "user:theirs")
            .replace(&hex(CHOSEN), &hex("user:theirs"));
        assert_ne!(edited, text);
        for out in [replay(&p, &edited), resume(&p, &edited, None)] {
            if may {
                assert_eq!(out.as_deref(), Some("\"ran:in\""));
            } else {
                assert!(
                    out.as_deref().is_some_and(|o| o.starts_with("raise ")),
                    "{out:?}"
                );
            }
        }
    }
}

#[test]
fn a_replay_and_a_resume_refuse_a_load_the_caller_may_not_make() {
    let (allowed, _) = load_across(Source::User, Source::User, "user:candidate");
    let live = host(&allowed, Some(choice("user:candidate", "candidate")));
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    assert_eq!(run(&allowed, "ask", &live, Some(&tape)), "\"ran:in\"");
    // The same tape against the same call site in a project package.
    let (denied, _) = load_across(Source::Project, Source::User, "user:candidate");
    for out in [
        replay(&denied, &tape.tape()),
        resume(&denied, &tape.tape(), None),
    ] {
        assert!(refused(out.as_deref()), "{out:?}");
        assert_ne!(out.as_deref(), Some("\"ran:in\""));
    }
}

#[test]
fn a_labelled_answer_is_refused() {
    let p = program();
    let labelled = choice(CHOSEN, "candidate").with_labels(Labels::source(0));
    let out = run(&p, "ask", &host(&p, Some(labelled)), None);
    assert!(out.starts_with("raise Invalid"), "{out}");
}

const FALLBACK: &str = r#"
fn ask() -> Untrusted<Str> {
  try {
    let h = meta.harness::<harness(Untrusted<Str>) -> Untrusted<Str>>("chosen")
    h("in")
  } catch e {
    "fallback"
  }
}
"#;

const CATCH_HARNESS_ERROR: &str = r#"
fn ask() -> Untrusted<Str> {
  try {
    let h = meta.harness::<harness(Untrusted<Str>) -> Untrusted<Str>>("candidate")
    h("in")
  } catch e {
    "caught"
  }
}
"#;

/// Runs an entry and captures the public ledger context delivered with its host operation.
fn run_with_ledger(p: &Arc<Prepared>, answer: Option<Value>, refuse: bool) -> (String, FrameCtx) {
    let live = host(p, None);
    let observed = Arc::new(Mutex::new(None));
    let capture = Arc::clone(&observed);
    let response = answer;
    live.operation_handler(move |frame, op| {
        if &*op.builtin != "meta.harness" {
            return None;
        }
        *capture.lock().expect("ledger observation lock") = Some(frame.clone());
        if refuse {
            Some(Err(HostError::NotFound {
                message: "host refused harness request".to_owned(),
            }))
        } else {
            response.clone().map(Ok)
        }
    });
    let entry = p.find_root("main.ratio", "ask").expect("an entry");
    let effects: Arc<dyn Host> = Arc::clone(&live) as Arc<dyn Host>;
    let eval = interp::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &live.session(),
        effects,
    )
    .expect("starts");
    let out = match &interp::block_on(eval).outcome {
        Outcome::Returned(value) => interp::to_json_text(p, value),
        Outcome::Raised(error) => {
            format!(
                "raise {} {}",
                error.kind(p),
                error.message().unwrap_or_default()
            )
        }
    };
    let frame = observed
        .lock()
        .expect("ledger observation lock")
        .clone()
        .expect("meta.harness reached the host");
    (out, frame)
}

fn catch_program() -> Arc<Prepared> {
    let caller = load(Source::User, "app", CATCH_HARNESS_ERROR);
    let package = load(SESSION, "candidate", CANDIDATE);
    prepare_with_host_packages(&caller, &[&package], LoadLimits::default()).expect("prepares")
}

#[test]
fn invalid_unknown_and_refused_harness_requests_are_catchable_without_model_or_tool_cost() {
    let p = catch_program();
    for (answer, refuse) in [
        (Some(Value::text("candidate")), false),
        (Some(choice(CHOSEN, "absent")), false),
        (None, true),
    ] {
        let (out, frame) = run_with_ledger(&p, answer, refuse);
        assert_eq!(out, "\"caught\"");
        let spent = frame.ledgers.spent(frame.node);
        assert_eq!(
            (
                spent.tokens,
                spent.cost,
                spent.model_calls,
                spent.tool_calls
            ),
            (0, 0, 0, 0),
            "caught harness lookup errors must have no model or tool cost"
        );
    }
}

#[test]
fn a_recorded_load_of_a_package_no_longer_declared_is_not_caught() {
    let user = load(Source::User, "app", FALLBACK);
    let package = load(SESSION, "candidate", CANDIDATE);
    let p =
        prepare_with_host_packages(&user, &[&package], LoadLimits::default()).expect("prepares");
    let text = record(&p);
    // The prefix of a process that stopped right after the accepted answer.
    let hex = ratio::checker::hex(&p.closure_hash(CHOSEN).expect("a hash"));
    let answer = text
        .lines()
        .position(|line| line.contains(&hex) && line.contains("\"closure\""))
        .expect("the answer line");
    let prefix = text.lines().take(answer + 1).collect::<Vec<_>>().join("\n");

    let without = prepare_with_host_packages(&user, &[], LoadLimits::default()).expect("prepares");
    for out in [replay(&without, &text), resume(&without, &prefix, None)] {
        let out = out.expect("the tape loads");
        assert!(out.starts_with("raise "), "{out}");
        assert!(out.contains("not declared in this program"), "{out}");
    }
}
