use std::collections::BTreeSet;

use ratio_eval::trusted_patch::{MAX_PATCH_BYTES, PatchOp, Proposal, Refusal, propose_patch};
use ratio_names::{MemoryRegistry, PackageId, PackageName, RelPath, Source};

fn registry(source: &str) -> MemoryRegistry {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.as_bytes().to_vec());
    registry
}

#[test]
fn replacement_is_rechecked_and_requires_canary() {
    let base = registry("meta { version: \"1.0.0\" }\nfn work() -> Str { \"old\" }");
    let run = |replacement: &str, verdict| {
        propose_patch(
            &base,
            &MemoryRegistry::new(),
            &Proposal {
                name: "user:app",
                base_version: "1.0.0",
                ops: &[PatchOp {
                    at: "fn work",
                    replace: replacement,
                }],
            },
            &BTreeSet::new(),
            |_| verdict,
        )
    };

    let valid = "fn work() -> Str { \"updated instructions\" }";
    let candidate = run(valid, true).unwrap();
    let parsed = ratio_syntax::parse(&candidate.source);
    assert!(parsed.is_clean());
    assert_eq!(parsed.module.to_source(), candidate.source);
    assert_eq!(
        candidate.instruction_warning(),
        Some("instruction text changed")
    );
    assert_eq!(run(valid, false).unwrap_err(), Refusal::Canary);
    assert_eq!(
        run("fn work() -> Str { 5 }", true).unwrap_err(),
        Refusal::Check
    );
    assert_eq!(
        run(&" ".repeat(MAX_PATCH_BYTES + 1), true).unwrap_err(),
        Refusal::TooLarge
    );
}

#[test]
fn trust_site_keeps_its_input_dependencies() {
    let base = registry(
        r#"meta { version: "1.0.0" }
fn prepare(page: Untrusted<Str>) -> Untrusted<Str> { page }
fn reviewed(page: Untrusted<Str>) -> Str {
  trust(prepare(page), because: "published style guide")
}
fn work() -> Int { 1 }
"#,
    );
    let run = |at: &str, replace: &str| {
        propose_patch(
            &base,
            &MemoryRegistry::new(),
            &Proposal {
                name: "user:app",
                base_version: "1.0.0",
                ops: &[PatchOp { at, replace }],
            },
            &BTreeSet::new(),
            |_| true,
        )
    };

    assert!(run("fn work", "fn work() -> Int { 2 }").is_ok());
    assert_eq!(
        run(
            "fn prepare",
            "fn prepare(page: Untrusted<Str>) -> Untrusted<Str> { let prepared = page\n prepared }",
        )
        .unwrap_err(),
        Refusal::TrustBoundary,
    );
}

#[test]
fn inline_frame_budget_compares_constant_values_at_the_same_site() {
    let base = registry(
        r#"meta { version: "1.0.0" }
const CAP = 80
fn work() -> Int { with { budget: { tokens: CAP } } { 1 } }
"#,
    );
    let run = |replace: &str| {
        propose_patch(
            &base,
            &MemoryRegistry::new(),
            &Proposal {
                name: "user:app",
                base_version: "1.0.0",
                ops: &[PatchOp {
                    at: "const CAP",
                    replace,
                }],
            },
            &BTreeSet::new(),
            |_| true,
        )
    };
    assert!(run("const CAP = 60").is_ok());
    assert_eq!(
        run("const CAP = 100").unwrap_err(),
        Refusal::WidenedConfiguration
    );
}
