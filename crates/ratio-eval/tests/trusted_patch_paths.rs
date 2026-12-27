use std::collections::BTreeSet;

use ratio_eval::trusted_patch::{Candidate, PatchOp, Proposal, Refusal, propose_patch};
use ratio_names::{MemoryRegistry, PackageId, PackageName, RelPath, Source};

const BASE: &str = r#"meta { version: "1.0.0" }
const COPIES = 1
fn prepare(page: Untrusted<Str>) -> Untrusted<Str> { page }
fn reviewed(page: Untrusted<Str>) -> Str {
  trust(prepare(page), because: "published style guide")
}
fn copies() -> Int { COPIES }
"#;

fn propose(at: &str, replace: &str) -> Result<Candidate, Refusal> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, BASE.as_bytes().to_vec());

    propose_patch(
        &registry,
        &MemoryRegistry::new(),
        &Proposal {
            name: "user:app",
            base_version: "1.0.0",
            ops: &[PatchOp { at, replace }],
        },
        &BTreeSet::new(),
        |_| true,
    )
}

#[test]
fn moving_helper_call_on_trusted_input_path_is_refused() {
    let replacement = r#"fn reviewed(page: Untrusted<Str>) -> Str {
  let prepared = prepare(page)
  trust(prepared, because: "published style guide")
}"#;

    assert_eq!(
        propose("fn reviewed", replacement).unwrap_err(),
        Refusal::TrustBoundary,
    );
}

#[test]
fn growing_an_unrelated_constant_before_the_trusted_input_path_is_accepted() {
    let candidate = propose("const COPIES", "const COPIES = 12").unwrap();

    assert!(candidate.source.contains("const COPIES = 12"));
    assert!(candidate.source.contains("trust(prepare(page),"));
}
