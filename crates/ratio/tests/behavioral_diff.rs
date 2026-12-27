//! Behavioral diff through the checked and lowered library path.

use ratio::behavioral_diff::{
    BehavioralDiff, GroupKind, UncoveredPart, Version, behavioral_diff, overlay_diff,
};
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
    assert!(summary.clean, "{source}: {:?}", checked.diagnostics);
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
    assert!(diff.is_empty(), "{diff:?}");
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

/// Compile a harness with this configuration, beside two prompts it can name.
fn configured(config: &str) -> (Program, HarnessCheck) {
    compile(&format!(
        r#"
prompt short_rules() {{ system "Be brief." }}
prompt long_rules() {{ system "Explain each step." }}
harness run() -> Int with {{ {config} }} {{ 1 }}
"#
    ))
}

#[test]
fn a_change_to_system_append_is_an_instruction_change() {
    let without = configured("context: main");
    let short = configured("context: main, system_append: short_rules()");
    let long = configured("context: main, system_append: long_rules()");
    // Each prompt is the same in every version, so only the field can report the change.
    for (before, after, removed, added) in [
        (&without, &short, None, Some("short_rules")),
        (&short, &long, Some("short_rules"), Some("long_rules")),
        (&long, &without, Some("long_rules"), None),
    ] {
        let diff = behavioral_diff(version(before), version(after)).unwrap();
        let group = &diff.groups[0];
        assert_eq!(group.kind, GroupKind::InstructionText);
        assert!(group.kind.flagged() && diff.instruction_text_changed());
        for (texts, expected) in [(&group.removed, removed), (&group.added, added)] {
            assert_eq!(texts.len(), usize::from(expected.is_some()));
            if let Some(expected) = expected {
                assert!(texts[0].text.contains("system_append"), "{texts:?}");
                assert!(texts[0].text.contains(expected), "{texts:?}");
            }
        }
    }
    let same = behavioral_diff(version(&short), version(&short)).unwrap();
    assert!(!same.instruction_text_changed());
}

/// Every configuration field with two configurations that differ in it, and the group that
/// reports the difference. `None` lists the field as one no group covers, which the diff then
/// lists as uncovered.
const CONFIGURATION: [(&str, &str, &str, Option<GroupKind>); 16] = [
    ("model", r#"model: "first""#, r#"model: "second""#, None),
    ("effort", "effort: low", "effort: high", None),
    (
        "thinking",
        "thinking: { budget_tokens: 1000 }",
        "thinking: { budget_tokens: 2000 }",
        Some(GroupKind::Budgets),
    ),
    (
        "sampling",
        "sampling: { temperature: 0.1 }",
        "sampling: { temperature: 0.7 }",
        None,
    ),
    (
        "tools",
        "tools: [read_file]",
        "tools: [grep]",
        Some(GroupKind::Tools),
    ),
    (
        "permissions",
        "permissions: { mode: plan }",
        "permissions: { mode: ask }",
        None,
    ),
    (
        "budget",
        "budget: { tokens: 1000 }",
        "budget: { tokens: 2000 }",
        Some(GroupKind::Budgets),
    ),
    (
        "limits",
        "limits: { width: 2 }",
        "limits: { width: 3 }",
        None,
    ),
    ("context", "context: fresh", "context: none", None),
    (
        "sees",
        "sees: { agents: true }",
        "sees: { agents: false }",
        None,
    ),
    (
        "system",
        "system: short_rules()",
        "system: long_rules()",
        Some(GroupKind::InstructionText),
    ),
    (
        "system_append",
        "context: main, system_append: short_rules()",
        "context: main, system_append: long_rules()",
        Some(GroupKind::InstructionText),
    ),
    ("title", r#"title: "First""#, r#"title: "Second""#, None),
    ("attended", "attended: true", "attended: false", None),
    (
        "commitments",
        r#"commitments: CommitmentView.Keys { keys: [KeyTarget.Key { name: "first.key" }] }"#,
        r#"commitments: CommitmentView.Keys { keys: [KeyTarget.Key { name: "second.key" }] }"#,
        None,
    ),
    ("max_agents", "max_agents: 1", "max_agents: 2", None),
];

/// The fields of the configuration record as the checker declares them.
fn declared_configuration() -> Vec<String> {
    use ratio::ast::{ItemKind, TypeKind};

    let prelude = ratio::parse(include_str!("../../ratio-check/src/std/prelude.ratio"));
    assert!(prelude.is_clean(), "{:?}", prelude.diagnostics);
    prelude
        .module
        .items
        .iter()
        .find_map(|item| match &item.kind {
            ItemKind::Type(decl) if decl.name.name == "HarnessConfig" => match &decl.ty.kind {
                TypeKind::Record(fields) => Some(fields),
                _ => None,
            },
            _ => None,
        })
        .expect("the prelude declares the configuration record")
        .iter()
        .map(|field| field.name.name.clone())
        .collect()
}

#[test]
fn every_configuration_field_is_covered_or_listed_as_not_covered() {
    let mut declared = declared_configuration();
    let mut listed: Vec<_> = CONFIGURATION
        .iter()
        .map(|(name, ..)| (*name).to_owned())
        .collect();
    // `sections` is written on an entry only, so it has its own case below.
    listed.push("sections".to_owned());
    declared.sort();
    listed.sort();
    assert_eq!(
        declared, listed,
        "add a new field to the diff, or to the list of fields it does not cover"
    );

    for (name, before, after, group) in CONFIGURATION {
        let (before, after) = (configured(before), configured(after));
        let diff = behavioral_diff(version(&before), version(&after)).unwrap();
        match group {
            Some(kind) => {
                let group = diff.groups.iter().find(|group| group.kind == kind).unwrap();
                assert!(!group.removed.is_empty(), "{name}: {diff:?}");
                assert!(!group.added.is_empty(), "{name}: {diff:?}");
            }
            None => assert!(
                diff.groups
                    .iter()
                    .all(|group| group.removed.is_empty() && group.added.is_empty()),
                "{name} is covered: {diff:?}"
            ),
        }
        let fields = uncovered_fields(&diff);
        // Every change needs a decision, shown or not: what says how far a program may go, and
        // a prompt given by a call.
        assert!(fields.contains(&name), "{name}: {diff:?}");
    }
}

fn uncovered_fields(diff: &BehavioralDiff) -> Vec<&str> {
    diff.uncovered
        .iter()
        .filter_map(|part| match &part.part {
            UncoveredPart::Configuration(field) => Some(field.as_str()),
            _ => None,
        })
        .collect()
}

/// An entry with this section policy, or with none.
fn entry(policy: &str) -> (Program, HarnessCheck) {
    compile(&format!(
        "@task\npub harness task(task: TaskInput) -> Report\n  with {{ context: main }}\n  \
         {policy}\n{{\n  context.append_task(context.main(), task)\n  \
         {{ text: \"appended\", ok: true }}\n}}\n"
    ))
}

#[test]
fn a_change_to_the_section_policy_alone_is_shown() {
    let none = entry("");
    let short = entry("context { manifest; turn }");
    let pins = entry("context { manifest; pins; turn }");
    let capped = entry("context { manifest; memories <= 100; turn }");
    let recapped = entry("context { manifest; memories <= 200; turn }");
    for (before, after) in [
        (&none, &short),
        (&short, &pins),
        (&pins, &short),
        (&short, &none),
        (&capped, &recapped),
    ] {
        let diff = behavioral_diff(version(before), version(after)).unwrap();
        let group = &diff.groups[0];
        assert!(diff.instruction_text_changed(), "{diff:?}");
        assert!(
            group
                .removed
                .iter()
                .chain(&group.added)
                .all(|text| text.text.contains("sections")),
            "{diff:?}"
        );
        // The policy caps what memories may take, so it is listed as well as shown.
        let listed: Vec<_> = diff.uncovered.iter().map(ToString::to_string).collect();
        assert_eq!(
            listed,
            ["widening: configuration `sections` of main.ratio::task"]
        );
    }
}

/// The parts `after` changes and no group shows, as the refusal names them.
fn uncovered(before: &str, after: &str) -> Vec<String> {
    let (before, after) = (compile(before), compile(after));
    let diff = behavioral_diff(version(&before), version(&after)).unwrap();
    diff.uncovered.iter().map(ToString::to_string).collect()
}

#[test]
fn a_change_no_group_shows_is_listed() {
    const BASE: &str = r#"
const LIMIT: Int = 1
prompt rules() { instruct "Be brief." }
fn helper() -> Int { LIMIT }
harness run() -> Int with { model: "first" } { helper() }
"#;
    for (old, new, expected) in [
        (
            "fn helper() -> Int { LIMIT }",
            "fn helper() -> Int { LIMIT + 1 }",
            "may widen: main.ratio::helper",
        ),
        (
            "LIMIT: Int = 1",
            "LIMIT: Int = 2",
            "may widen: main.ratio::LIMIT",
        ),
        (
            r#"model: "first""#,
            r#"model: "second""#,
            "widening: configuration `model` of main.ratio::run",
        ),
        (
            "harness run()",
            "fn extra() -> Int { 2 }\nharness run()",
            "may widen: main.ratio::extra",
        ),
    ] {
        assert_eq!(uncovered(BASE, &BASE.replace(old, new)), [expected]);
    }
    let prompt = BASE.replace("Be brief.", "Explain each step.");
    assert_eq!(uncovered(BASE, &prompt), [] as [String; 0]);
}

#[test]
fn a_covered_field_moved_between_configurations_is_not_hidden() {
    let source = |first: &str, second: &str| {
        format!(
            "prompt short_rules() {{ system \"Be brief.\" }}\n\
             fn one() -> Int {{ 1 }}\n\
             harness run() -> Int {{\n  let a = with {{ {first} }} {{ one() }}\n  \
             let b = with {{ {second} }} {{ one() }}\n  a + b\n}}\n"
        )
    };
    let field = "system: short_rules()";
    let (before, after) = (
        compile(&source(field, "title: \"a\"")),
        compile(&source("", &format!("title: \"a\", {field}"))),
    );
    let diff = behavioral_diff(version(&before), version(&after)).unwrap();
    assert!(!diff.is_empty(), "{diff:?}");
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
