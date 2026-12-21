use std::collections::BTreeSet;

use ratio_eval::trusted_patch::{PatchOp, Proposal, Refusal, propose_patch};
use ratio_names::{Loaded, MemoryRegistry, PackageId, PackageName, RelPath, Source};
use ratio_syntax::ast::{Expr, ExprKind, ItemKind, Module, StmtKind};

fn registry() -> MemoryRegistry {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let path = RelPath::parse("main.ratio").unwrap();
    let source = r#"meta { version: "1.0.0" }
fn verify() -> Int { 0 }
fn work() -> Int { verify() + 1 }
"#;
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, source.as_bytes().to_vec());
    registry
}

fn is_verify_call(expr: &Expr) -> bool {
    match &expr.kind {
        ExprKind::Call { callee, args, .. } => {
            args.is_empty()
                && matches!(&callee.kind, ExprKind::Name(name) if name.name == "verify")
        }
        ExprKind::Binary { lhs, rhs, .. } => is_verify_call(lhs) || is_verify_call(rhs),
        _ => false,
    }
}

fn has_function(module: &Module, name: &str) -> bool {
    module
        .items
        .iter()
        .any(|item| matches!(&item.kind, ItemKind::Fn(function) if function.name.name == name))
}

fn work_calls_verify(module: &Module) -> bool {
    module.items.iter().any(|item| {
        matches!(&item.kind, ItemKind::Fn(function) if function.name.name == "work"
            && function.body.stmts.iter().any(|stmt| {
                matches!(&stmt.kind, StmtKind::Expr(expr) if is_verify_call(expr))
            }))
    })
}

fn canary_requires_work_verify(loaded: &Loaded) -> bool {
    loaded
        .entry
        .and_then(|id| loaded.module(id))
        .is_some_and(|entry| work_calls_verify(&entry.ast))
}

fn propose_work(registry: &MemoryRegistry, replacement: &str) -> Result<String, Refusal> {
    let candidate = propose_patch(
        registry,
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
        canary_requires_work_verify,
    )?;
    Ok(candidate.source)
}

#[test]
fn caller_canary_admits_work_that_keeps_its_verify_call() {
    let base = registry();

    let accepted = propose_work(&base, "fn work() -> Int { verify() + 1 }").unwrap();
    let accepted_module = ratio_syntax::parse(&accepted);
    assert!(accepted_module.is_clean());
    assert!(has_function(&accepted_module.module, "verify"));
    assert!(work_calls_verify(&accepted_module.module));

    assert_eq!(
        propose_work(&base, "fn work() -> Int { 0 + 1 }").unwrap_err(),
        Refusal::Canary,
    );
}
