use std::collections::BTreeSet;

use ratio_check::report::ChangeNotice;
use ratio_eval::trusted_patch::{Candidate, PatchOp, Proposal, propose_patch};
use ratio_names::{MemoryRegistry, PackageId, PackageName, RelPath, Source};

fn propose(op: PatchOp<'_>) -> Candidate {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let source = br#"meta { version: "1.0.0" }
fn work() -> Str { "old instructions" }
fn count() -> Int { 1 }"#;
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.to_vec());

    propose_patch(
        &registry,
        &MemoryRegistry::new(),
        &Proposal {
            name: "user:app",
            base_version: "1.0.0",
            ops: &[op],
        },
        &BTreeSet::new(),
        |_| true,
    )
    .unwrap()
}

#[test]
fn instruction_change_leads_the_check_summary() {
    let candidate = propose(PatchOp {
        at: "fn work",
        replace: r#"fn work() -> Str { "updated instructions" }"#,
    });

    let first = candidate.check_summary().next().unwrap();
    assert_eq!(first, ChangeNotice::InstructionTextChanged);
    assert_eq!(first.message(), "instruction text changed");
}

#[test]
fn check_summary_omits_notice_when_instruction_text_is_unchanged() {
    let candidate = propose(PatchOp {
        at: "fn count",
        replace: "fn count() -> Int { 2 }",
    });

    assert!(
        !candidate
            .check_summary()
            .any(|notice| notice == ChangeNotice::InstructionTextChanged)
    );
}
