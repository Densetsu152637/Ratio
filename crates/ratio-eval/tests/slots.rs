//! R-HL/R3: selected implementations run through the hosted child harness path.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, SlotSelectionError};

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
        host,
    )
    .unwrap();
    match ratio_eval::block_on(eval).outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(program, &value),
        Outcome::Raised(error) => panic!("delegation failed: {}", error.kind(program)),
    }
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
        checked.diagnostics.iter().any(|d| d.code == ratio_check::Code::Mismatch),
        "{:?}",
        checked.diagnostics
    );
}
