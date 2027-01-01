use std::collections::BTreeSet;

use ratio::{
    Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    WorkflowCatalog, WorkflowKind, std_workflow_libraries,
};

fn checked_program(source: &str) -> ratio::ir::Program {
    let app = PackageId::new(Source::User, PackageName::parse("std_catalog").unwrap());
    let mut registry = MemoryRegistry::new();
    let entry = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&app, entry.clone());
    registry.add_file(&app, entry, source.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&QualifiedName::parse("user:std_catalog").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::lower(&loaded, &checked).unwrap()
}

#[test]
fn every_embedded_standard_package_has_pinned_named_exports() {
    let program = checked_program(concat!(
        "import std:default\n",
        "import std:consul_escalation\n",
        "import std:deliberation\n",
        "import std:plan_execute_verify\n",
        "import std:self_consistency\n",
        "import std:tdd_fix\n",
        "import std:workflow\n",
    ));
    let libraries = std_workflow_libraries(&program).unwrap();
    assert_eq!(libraries.len(), ratio::std_packages().len());
    assert_eq!(
        libraries
            .iter()
            .map(|library| library.source().to_owned())
            .collect::<BTreeSet<_>>(),
        ratio::std_packages()
            .iter()
            .map(|package| package.qualified_name())
            .collect::<BTreeSet<_>>()
    );

    let expected = [
        ("std:default", WorkflowKind::Task, "task"),
        ("std:default", WorkflowKind::Turn, "turn"),
        ("std:consul_escalation", WorkflowKind::Task, "task"),
        ("std:consul_escalation", WorkflowKind::Turn, "turn"),
        ("std:deliberation", WorkflowKind::Verify, "assess"),
        ("std:plan_execute_verify", WorkflowKind::Turn, "turn"),
        ("std:self_consistency", WorkflowKind::Task, "solve"),
        ("std:self_consistency", WorkflowKind::Turn, "turn"),
        ("std:tdd_fix", WorkflowKind::Task, "fix"),
        ("std:workflow", WorkflowKind::Verify, "agent_options"),
    ];
    let catalog = WorkflowCatalog::checked(&program, &libraries).unwrap();
    for (source, kind, name) in expected {
        let library = libraries
            .iter()
            .find(|library| library.source() == source)
            .unwrap();
        let resolved = catalog
            .resolve(source, library.version(), library.digest(), kind, name)
            .unwrap();
        assert_eq!(resolved.library().source(), source);
        assert_eq!(resolved.export().name, name);
        assert_eq!(resolved.export().kind, kind);
    }
}

#[test]
fn missing_embedded_package_returns_a_clear_error() {
    let program = checked_program("import std:default\n");
    assert_eq!(
        std_workflow_libraries(&program).unwrap_err(),
        ratio::WorkflowLibraryError::PackagePin
    );
}
