use std::collections::BTreeSet;

use ratio_eval::trusted_patch::{PatchOp, Proposal, Refusal, propose_patch};
use ratio_names::{Loaded, MemoryRegistry, PackageId, PackageName, RelPath, Source};
use ratio_syntax::ast::ItemKind;

fn registry(with_verify_step: bool) -> MemoryRegistry {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let verify_step = if with_verify_step {
        "harness verify() -> Bool { add(1, 1) == 2 }\n"
    } else {
        ""
    };
    let source = format!(
        "meta {{ version: \"1.0.0\" }}\nfn add(a: Int, b: Int) -> Int {{ a + b }}\n{verify_step}"
    );
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.into_bytes());
    registry
}

fn has_verify_step(loaded: &Loaded) -> bool {
    let Some(entry) = loaded.entry.and_then(|id| loaded.module(id)) else {
        return false;
    };
    entry.ast.items.iter().any(|item| {
        matches!(&item.kind, ItemKind::Harness(harness) if harness.name.name == "verify" && !harness.tool)
    })
}

fn propose_with_required_verify(registry: &MemoryRegistry) -> Result<String, Refusal> {
    let replacement = "fn add(a: Int, b: Int) -> Int { a + b + 0 }";
    let candidate = propose_patch(
        registry,
        &MemoryRegistry::new(),
        &Proposal {
            name: "user:app",
            base_version: "1.0.0",
            ops: &[PatchOp {
                at: "fn add",
                replace: replacement,
            }],
        },
        &BTreeSet::new(),
        has_verify_step,
    )?;
    Ok(candidate.source)
}

#[test]
fn caller_canary_accepts_preserved_verify_step_and_refuses_its_removal() {
    let accepted = propose_with_required_verify(&registry(true)).unwrap();
    assert!(accepted.contains("harness verify()"));
    assert!(accepted.contains("a + b + 0"));

    assert_eq!(
        propose_with_required_verify(&registry(false)).unwrap_err(),
        Refusal::Canary,
    );
}
