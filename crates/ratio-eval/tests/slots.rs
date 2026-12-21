//! R-HL/R3: selected implementations run through the hosted child harness path.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::FrameOutcome;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, SlotSelectionError};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

const SOURCE: &str = r#"
meta { canary: "verify" }
protocol Verifier { harness verify(input: Str) -> Str }
harness std_verify(input: Str) -> Str { "default" }
pub harness alternate(input: Str) -> Str { "alternate" }
pub harness wrong(input: Int) -> Str { "wrong" }
slot verify: protocol Verifier = std_verify
fn main() -> Untrusted<Str> { verify("input") }
"#;

fn run(program: &Arc<Prepared>) -> String {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    match run_hosted(program, &host) {
        Outcome::Returned(value) => ratio_eval::to_json_text(program, &value),
        Outcome::Raised(error) => panic!("delegation failed: {}", error.kind(program)),
    }
}

fn run_hosted(program: &Arc<Prepared>, host: &Arc<ScriptedHost>) -> Outcome {
    host.load(program);
    let session = host.session();
    let entry = program.find("main.ratio", "main").unwrap();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(program),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(host) as Arc<dyn ratio_eval::host::Host>,
    )
    .unwrap();
    ratio_eval::block_on(eval).outcome
}

#[test]
fn the_host_can_select_only_a_checked_implementation() {
    let mut program = support::prepared(SOURCE);
    assert_eq!(run(&program), r#""default""#);
    let slot = ("user:app", "main.ratio", "verify");
    assert_eq!(
        Arc::get_mut(&mut program)
            .unwrap()
            .select_slot(slot, ("user:app", "main.ratio", "wrong")),
        Err(SlotSelectionError::IncompatibleHarness)
    );
    assert_eq!(run(&program), r#""default""#);
    Arc::get_mut(&mut program)
        .unwrap()
        .select_slot(slot, ("user:app", "main.ratio", "alternate"))
        .unwrap();
    assert_eq!(run(&program), r#""alternate""#);
}

#[test]
fn a_slot_result_cannot_be_returned_as_trusted_text() {
    let source = SOURCE.replace("-> Untrusted<Str> { verify", "-> Str { verify");
    let loaded = support::load_files(&[("main.ratio", &source)]);
    assert!(loaded.is_clean());
    let checked = ratio_check::check(&loaded);
    assert!(
        checked
            .diagnostics
            .iter()
            .any(|d| d.code == ratio_check::Code::Untrusted),
        "{:?}",
        checked.diagnostics
    );
}

fn authored_candidate_program() -> Arc<Prepared> {
    let mut registry = MemoryRegistry::new();
    let path = RelPath::parse("main.ratio").unwrap();
    let root = SOURCE.replacen(
        "\nprotocol Verifier",
        "\nimport user:alternate as candidate\nprotocol Verifier",
        1,
    );
    let authored = r#"
pub harness authored_verify(input: Str) -> Str with { context: fresh } {
  if input == "input" {
    return "authored"
  }
  "wrong input"
}

pub harness authored_failure(input: Str) -> Str with { context: fresh } {
  raise fail("private authored tag", input)
}
"#;
    for (source, name, text) in [
        (Source::User, "app", root.as_str()),
        (Source::User, "alternate", authored),
    ] {
        let id = PackageId::new(source, PackageName::parse(name).unwrap());
        registry.set_entry(&id, path.clone());
        registry.add_file(&id, path.clone(), text.as_bytes().to_vec());
    }
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(
        loaded.is_clean(),
        "{:?} {:?}",
        loaded.diagnostics,
        loaded.modules.iter().map(|m| &m.syntax).collect::<Vec<_>>()
    );
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    let mut program = ratio_ir::lower(&loaded, &checked).unwrap();
    // A user package cannot import authored source. Simulate a candidate admitted by the
    // host and exercise the evaluator's source-tier boundary independently of import policy.
    program
        .packages
        .iter_mut()
        .find(|package| package.name == "user:alternate")
        .unwrap()
        .authored = true;
    ratio_eval::prepare(&program).unwrap()
}

#[test]
fn authored_substitution_returns_through_the_child_frame() {
    let mut program = authored_candidate_program();
    let slot = ("user:app", "main.ratio", "verify");
    Arc::get_mut(&mut program)
        .unwrap()
        .select_slot(slot, ("user:alternate", "main.ratio", "authored_verify"))
        .unwrap();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Returned(value) = run_hosted(&program, &host) else {
        panic!("authored implementation did not return");
    };
    assert_eq!(ratio_eval::to_json_text(&program, &value), r#""authored""#);
    assert!(
        host.opened()
            .iter()
            .any(|path| path.starts_with("turn/authored_verify@"))
    );
    assert!(host.closed().iter().any(|(path, outcome)| {
        path.starts_with("turn/authored_verify@") && matches!(outcome, FrameOutcome::Returned)
    }));

    Arc::get_mut(&mut program)
        .unwrap()
        .select_slot(slot, ("user:alternate", "main.ratio", "authored_failure"))
        .unwrap();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Outcome::Raised(error) = run_hosted(&program, &host) else {
        panic!("authored implementation did not raise");
    };
    assert_eq!(error.kind(&program), "User");
    let kind = ratio_eval::to_json_text(&program, &error.value().field("kind").unwrap());
    assert!(kind.contains(r#""authored""#), "{kind}");
    assert!(!kind.contains("private authored tag"), "{kind}");
    assert!(host.closed().iter().any(|(path, outcome)| {
        path.starts_with("turn/authored_failure@") && matches!(outcome, FrameOutcome::Raised)
    }));
}

#[test]
fn a_slot_requires_a_canary_and_a_result_that_can_be_tainted() {
    let missing = SOURCE.replace("meta { canary: \"verify\" }", "");
    let boolean = r#"
meta { canary: "verify" }
protocol Verifier { harness verify(input: Str) -> Bool }
harness std_verify(input: Str) -> Bool { true }
slot verify: protocol Verifier = std_verify
"#;
    for (source, expected) in [
        (missing.as_str(), ratio_check::Code::Canary),
        (boolean, ratio_check::Code::Slot),
    ] {
        let loaded = support::load_files(&[("main.ratio", source)]);
        assert!(loaded.is_clean());
        let checked = ratio_check::check(&loaded);
        assert!(
            checked.diagnostics.iter().any(|d| d.code == expected),
            "{:?}",
            checked.diagnostics
        );
    }
}
