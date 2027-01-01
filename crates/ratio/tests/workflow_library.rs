use std::collections::BTreeSet;

use ratio::{
    Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    WorkflowCatalog, WorkflowContract, WorkflowExport, WorkflowKind, WorkflowLibrary,
    WorkflowLibraryError,
};

const TASK: &str = r#"
@task
pub harness shared(task: TaskInput) -> Report
  with { context: main }
{
  let conv = context.main()
  context.append_task(conv, task)
  { text: "ok", ok: true, unfinished: false }
}

@turn
pub harness on_turn(turn: Turn) -> Reply
  with { context: main }
{
  let conv = context.main()
  context.append_turn(conv, turn)
  { text: "ready", status: ReplyStatus.done }
}

pub fn verify(report: Report) -> Bool { report.ok }
"#;

fn source_package(name: &str) -> PackageId {
    PackageId::new(Source::User, PackageName::parse(name).unwrap())
}

fn program() -> ratio::ir::Program {
    let app = source_package("app");
    let first = source_package("first");
    let second = source_package("second");
    let mut registry = MemoryRegistry::new();
    for (package, path, text) in [
        (
            &app,
            "main.ratio",
            "import user:first\nimport user:second\n",
        ),
        (&first, "main.ratio", TASK),
        (&second, "main.ratio", TASK),
    ] {
        let path = RelPath::parse(path).unwrap();
        if package == &app {
            registry.set_entry(package, path.clone());
        }
        registry.add_file(package, path, text.as_bytes().to_vec());
    }
    let loaded = Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::lower(&loaded, &checked).unwrap()
}

fn export(kind: WorkflowKind, name: &str, path: &str) -> WorkflowExport {
    WorkflowExport {
        kind,
        name: name.to_owned(),
        path: path.to_owned(),
        contract: WorkflowContract {
            input: [1; 32],
            output: [2; 32],
            errors: vec!["Invalid".to_owned()],
            capabilities: vec!["model".to_owned()],
        },
    }
}

fn library(program: &ratio::ir::Program, source: &str) -> WorkflowLibrary {
    let package = program
        .packages
        .iter()
        .find(|item| item.name == source)
        .unwrap();
    WorkflowLibrary::new(
        source,
        "1.0.0",
        package.closure_hash,
        vec![
            export(WorkflowKind::Task, "shared", "main.ratio"),
            export(WorkflowKind::Turn, "on_turn", "main.ratio"),
            export(WorkflowKind::Verify, "verify", "main.ratio"),
        ],
    )
    .unwrap()
}

#[test]
fn same_name_resolves_by_source_and_pinned_manifest_and_package() {
    let program = program();
    let libraries = [
        library(&program, "user:first"),
        library(&program, "user:second"),
    ];
    let catalog = WorkflowCatalog::checked(&program, &libraries).unwrap();
    let first = catalog
        .resolve(
            "user:first",
            "1.0.0",
            libraries[0].digest(),
            WorkflowKind::Task,
            "shared",
        )
        .unwrap();
    let second = catalog
        .resolve(
            "user:second",
            "1.0.0",
            libraries[1].digest(),
            WorkflowKind::Task,
            "shared",
        )
        .unwrap();
    assert_ne!(first.entry(), second.entry());
    assert_eq!(first.library().source(), "user:first");
    assert_eq!(second.library().source(), "user:second");
    for (kind, name) in [
        (WorkflowKind::Turn, "on_turn"),
        (WorkflowKind::Verify, "verify"),
    ] {
        assert!(
            catalog
                .resolve("user:first", "1.0.0", libraries[0].digest(), kind, name)
                .is_ok()
        );
    }
}

#[test]
fn call_contract_preflights_and_validates_results() {
    let program = program();
    let libraries = [library(&program, "user:first")];
    let catalog = WorkflowCatalog::checked(&program, &libraries).unwrap();
    let resolved = catalog
        .resolve(
            "user:first",
            "1.0.0",
            libraries[0].digest(),
            WorkflowKind::Task,
            "shared",
        )
        .unwrap();
    let mut capabilities = BTreeSet::new();
    assert_eq!(
        resolved.preflight([1; 32], &capabilities),
        Err(WorkflowLibraryError::Capability)
    );
    capabilities.insert("model".to_owned());
    assert_eq!(
        resolved.preflight([9; 32], &capabilities),
        Err(WorkflowLibraryError::Contract)
    );
    assert_eq!(resolved.preflight([1; 32], &capabilities), Ok(()));
    assert_eq!(resolved.validate_result(Ok([2; 32])), Ok(()));
    assert_eq!(resolved.validate_result(Err("Invalid")), Ok(()));
    assert_eq!(
        resolved.validate_result(Err("Denied")),
        Err(WorkflowLibraryError::UndeclaredError)
    );
}

#[test]
fn rejects_empty_duplicate_stale_and_unresolved_exports() {
    let program = program();
    assert_eq!(
        WorkflowLibrary::new("user:first", "1.0.0", [1; 32], vec![]).unwrap_err(),
        WorkflowLibraryError::Empty
    );
    let package = program
        .packages
        .iter()
        .find(|item| item.name == "user:first")
        .unwrap();
    let duplicate = vec![export(WorkflowKind::Task, "shared", "main.ratio"); 2];
    assert_eq!(
        WorkflowLibrary::new("user:first", "1.0.0", package.closure_hash, duplicate).unwrap_err(),
        WorkflowLibraryError::Duplicate
    );
    let old = library(&program, "user:first");
    let stale =
        WorkflowLibrary::new("user:first", "1.0.0", [7; 32], old.exports().to_vec()).unwrap();
    assert_eq!(
        WorkflowCatalog::checked(&program, &[stale]).err(),
        Some(WorkflowLibraryError::PackagePin)
    );
    let absent = WorkflowLibrary::new(
        "user:first",
        "1.0.0",
        package.closure_hash,
        vec![export(WorkflowKind::Turn, "shared", "main.ratio")],
    )
    .unwrap();
    assert_eq!(
        WorkflowCatalog::checked(&program, &[absent]).err(),
        Some(WorkflowLibraryError::Missing)
    );
}
