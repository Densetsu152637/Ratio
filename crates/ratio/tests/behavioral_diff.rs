//! Behavioral diff through the checked and lowered library path.

use ratio::behavioral_diff::{GroupKind, OverlayChange, OverlayTarget, Version, behavioral_diff, overlay_diff};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;

const SOURCE: &str = r#"
type Answer = { answer: Str }
prompt rules() {
  instruct "First instruction."
  note "First note."
}
harness run() -> () with { tools: [read_file], budget: { tokens: 1000 } } {
  let _ = model.generate(rules())
}
@invariant
fn protected() -> Int { 11 }
"#;

fn compile(source: &str) -> (Program, HarnessCheck) {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = ratio::MemoryRegistry::new();
    let loaded = ratio::Loader::new(&registry, &builtin)
        .load(&ratio::QualifiedName::parse("user:app").unwrap());
    let mut checked = ratio::check(&loaded);
    let summary = checked.harness_check(&loaded);
    assert!(summary.clean);
    let program = ratio::lower(&loaded, &checked).expect("a clean check lowers");
    (program, summary)
}

fn version(input: &(Program, HarnessCheck)) -> Version<'_> {
    Version {
        package: input.0.packages.iter().position(|package| package.name == "user:app").unwrap(),
        program: &input.0,
        summary: &input.1,
    }
}

#[test]
fn checked_patch_reports_all_groups_in_review_order() {
    let base = compile(SOURCE);
    let patched = compile(&SOURCE
        .replace("First instruction", "Second instruction")
        .replace("First note", "Second note")
        .replace("read_file", "grep")
        .replace("1000", "2000")
        .replace("model.generate", "model.generate_as::<Answer>")
        .replace("{ 11 }", "{ 12 }"));
    let diff = behavioral_diff(version(&base), version(&patched)).unwrap();
    let golden = [
        (GroupKind::InstructionText, "Second instruction."),
        (GroupKind::Effects, "model.generate_as"),
        (GroupKind::Tools, "grep"),
        (GroupKind::Prompts, "Second note."),
        (GroupKind::Budgets, "(int 2000)"),
        (GroupKind::ProtectedRegions, "main.ratio::protected"),
    ];
    for (group, (kind, added)) in diff.0.iter().zip(golden) {
        assert_eq!(group.kind, kind);
        assert!(!group.removed.is_empty(), "{kind:?}");
        assert!(group.added.iter().any(|value| value.text.contains(added)), "{group:?}");
        assert!(group.removed.iter().chain(&group.added).all(|value| value.untrusted));
    }
    assert!(diff.0[0].kind.flagged());
    assert!(diff.protected_regions_touched());
}

#[test]
fn review_ignores_whitespace() {
    let base = compile(SOURCE);
    let spaced = compile(&format!("\n {SOURCE}\n"));
    let diff = behavioral_diff(version(&base), version(&spaced)).unwrap();
    assert!(diff.is_empty());
    assert_eq!(diff.0[0].kind, GroupKind::InstructionText);
}

#[test]
fn overlay_values_are_tagged_and_equal_overrides_are_empty() {
    let base = compile(SOURCE);
    let diff = overlay_diff(version(&base), &[
        OverlayChange { name: "role", target: OverlayTarget::Instruction, before: "a", after: "b" },
        OverlayChange { name: "notes", target: OverlayTarget::Prompt, before: "a", after: "c" },
        OverlayChange { name: "tokens", target: OverlayTarget::Budget, before: "10", after: "10" },
    ]).unwrap();
    assert_eq!(diff.0[0].added[0].text, "role = b");
    assert!(diff.0[0].added[0].untrusted);
    assert_eq!(diff.0[3].added.len(), 2);
    assert!(diff.0[3].added.iter().all(|value| value.untrusted));
    assert!(diff.0[4].added.is_empty());
    assert!(!diff.protected_regions_touched());
}
