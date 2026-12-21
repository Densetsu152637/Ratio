//! Behavioral diff through the checked and lowered library path.

use ratio::behavioral_diff::{GroupKind, Version, behavioral_diff, overlay_diff};
use ratio::checker::HarnessCheck;
use ratio::ir::Program;
use ratio::overlay::Overlay;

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
        package: input
            .0
            .packages
            .iter()
            .position(|package| package.name == "user:app")
            .unwrap(),
        program: &input.0,
        summary: &input.1,
    }
}

#[test]
fn checked_patch_reports_all_groups_in_review_order() {
    let base = compile(SOURCE);
    let patched = compile(
        &SOURCE
            .replace("First instruction", "Second instruction")
            .replace("First note", "Second note")
            .replace("read_file", "grep")
            .replace("1000", "2000")
            .replace("model.generate", "model.generate_as::<Answer>")
            .replace("{ 11 }", "{ 12 }"),
    );
    let diff = behavioral_diff(version(&base), version(&patched)).unwrap();
    let golden = [
        (GroupKind::InstructionText, "Second instruction."),
        (GroupKind::Effects, "model.generate_as"),
        (GroupKind::Tools, "grep"),
        (GroupKind::Prompts, "Second note."),
        (GroupKind::Budgets, "(int 2000)"),
        (GroupKind::ProtectedRegions, "main.ratio::protected"),
    ];
    for (group, (kind, added)) in diff.groups.iter().zip(golden) {
        assert_eq!(group.kind, kind);
        assert!(!group.removed.is_empty(), "{kind:?}");
        assert!(
            group.added.iter().any(|value| value.text.contains(added)),
            "{group:?}"
        );
        assert!(
            group
                .removed
                .iter()
                .chain(&group.added)
                .all(|value| value.untrusted)
        );
    }
    assert!(diff.groups[0].kind.flagged());
    assert!(diff.protected_regions_touched());
}

#[test]
fn review_ignores_whitespace() {
    let base = compile(SOURCE);
    let spaced = compile(&format!("\n {SOURCE}\n"));
    let diff = behavioral_diff(version(&base), version(&spaced)).unwrap();
    assert!(diff.is_empty());
    assert_eq!(diff.groups[0].kind, GroupKind::InstructionText);
}

#[test]
fn review_reports_an_effect_change_without_other_edits() {
    let base = compile(SOURCE);
    let patched = compile(&SOURCE.replace("model.generate", "model.generate_as::<Answer>"));
    let diff = behavioral_diff(version(&base), version(&patched)).unwrap();
    let effects = &diff.groups[1];
    assert_eq!(effects.kind, GroupKind::Effects);
    assert!(
        effects
            .removed
            .iter()
            .any(|value| value.text == "model.generate")
    );
    assert!(
        effects
            .added
            .iter()
            .any(|value| value.text == "model.generate_as")
    );
    assert!(!diff.is_empty());
    assert!(!diff.protected_regions_touched());
}

const TUNED: &str = r#"
meta { canary: "suite" }
tune(evolvable) STEPS: Int in -10..=60 = -2
tune(evolvable) STYLE: Str in ["brief", "full"] = "brief"
prompt request() {
  instruct "Summarize the input."
  data STYLE as "style"
}
"#;

fn overlay(base: &(Program, HarnessCheck), values: &str) -> Overlay {
    let version = version(base);
    let package = &version.program.packages[version.package];
    let document = format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{values}}}"#,
        package.closure_hash_hex(),
    );
    Overlay::load(version.program, &document).unwrap()
}

#[test]
fn overlay_review_reads_values_and_prompt_uses_from_the_checked_base() {
    let base = compile(TUNED);
    let checked_overlay = overlay(&base, r#"{"STEPS":17,"STYLE":"full"}"#);
    let diff = overlay_diff(version(&base), &checked_overlay).unwrap();

    assert_eq!(diff.groups[0].kind, GroupKind::InstructionText);
    assert_eq!(
        diff.groups[0].added,
        [] as [ratio::behavioral_diff::UntrustedText; 0]
    );
    assert_eq!(diff.groups[3].added[0].text, r#"STYLE = "full""#);
    assert!(diff.groups[3].added[0].untrusted);
    assert_eq!(
        diff.groups[4].added,
        [] as [ratio::behavioral_diff::UntrustedText; 0]
    );
    assert!(!diff.protected_regions_touched());

    assert_eq!(diff.tuning.len(), 2);
    assert_eq!(diff.tuning[0].name.text, "STEPS");
    assert_eq!(diff.tuning[0].before.text, "-2");
    assert_eq!(diff.tuning[0].after.text, "17");
    for change in diff.tuning {
        assert!(change.name.untrusted && change.before.untrusted && change.after.untrusted);
    }
}

#[test]
fn equal_values_give_an_empty_overlay_review_and_a_different_closure_is_rejected() {
    let base = compile(TUNED);
    let checked_overlay = overlay(&base, r#"{"STEPS":-2,"STYLE":"brief"}"#);
    assert!(
        overlay_diff(version(&base), &checked_overlay)
            .unwrap()
            .is_empty()
    );

    let updated = compile(&TUNED.replace("Summarize", "Review"));
    assert!(overlay_diff(version(&updated), &checked_overlay).is_none());
}

const TYPED_TUNES: &str = r#"
meta { canary: "suite" }
enum Method { quick, thorough }
tune(evolvable) METHOD: Method in [quick, thorough] = quick
tune(evolvable) ORDER: [Method] in [[quick, thorough], [thorough, quick]] = [quick, thorough]
tune(evolvable) LABELS: [Str] in [[], ["first", "second"]] = []
tune(evolvable) COUNTS: [Int] in [[-1], [2, 3]] = [-1]
"#;

#[test]
fn typed_overlay_review_compares_enum_and_ordered_list_defaults() {
    let base = compile(TYPED_TUNES);
    let defaults = overlay(
        &base,
        r#"{"METHOD":"quick","ORDER":["quick","thorough"],"LABELS":[],"COUNTS":[-1]}"#,
    );
    assert!(overlay_diff(version(&base), &defaults).unwrap().is_empty());

    let changed = overlay(
        &base,
        r#"{"METHOD":"thorough","ORDER":["thorough","quick"],"LABELS":["first","second"],"COUNTS":[2,3]}"#,
    );
    let diff = overlay_diff(version(&base), &changed).unwrap();
    let values: Vec<_> = diff
        .tuning
        .iter()
        .map(|change| {
            (
                change.name.text.as_str(),
                change.before.text.as_str(),
                change.after.text.as_str(),
            )
        })
        .collect();
    assert_eq!(
        values,
        [
            ("COUNTS", "[-1]", "[2, 3]"),
            ("LABELS", "[]", r#"["first", "second"]"#),
            ("METHOD", r#""quick""#, r#""thorough""#),
            (
                "ORDER",
                r#"["quick", "thorough"]"#,
                r#"["thorough", "quick"]"#
            ),
        ]
    );
}
