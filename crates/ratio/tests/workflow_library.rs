use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ratio::frame::Scope;
use ratio::host::HostError;
use ratio::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio::{
    CancelToken, Host, Limits, Loader, MemoryRegistry, Outcome, PackageId, PackageName,
    QualifiedName, RelPath, ScriptedHost, Source, Value, WorkflowCatalog, WorkflowContract,
    WorkflowExport, WorkflowKind, WorkflowLibrary, WorkflowLibraryError, block_on,
};

const TASK: &str = r#"
@task
pub harness shared(task: TaskInput) -> Report
  with { context: main }
{
  trace.event("workflow.decision", { decision: "finish" })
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

fn export(
    program: &ratio::ir::Program,
    source: &str,
    kind: WorkflowKind,
    name: &str,
    path: &str,
) -> WorkflowExport {
    let module = program
        .modules
        .iter()
        .position(|module| module.package == source && module.path == path)
        .unwrap();
    let item = program.modules[module]
        .items
        .iter()
        .position(|item| item.as_ref().is_some_and(|item| item.name == name))
        .unwrap();
    let item_id = ratio::ir::ItemId {
        module: u32::try_from(module).unwrap(),
        item: u32::try_from(item).unwrap(),
    };
    let evidence = program
        .workflow_signatures
        .iter()
        .find(|signature| signature.item == item_id)
        .unwrap();
    WorkflowExport {
        kind,
        name: name.to_owned(),
        path: path.to_owned(),
        contract: WorkflowContract {
            input: evidence.input_digest.unwrap(),
            output: evidence.output_digest.unwrap(),
            errors: Vec::new(),
            capabilities: evidence.capabilities.clone(),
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
            export(program, source, WorkflowKind::Task, "shared", "main.ratio"),
            export(program, source, WorkflowKind::Turn, "on_turn", "main.ratio"),
            export(
                program,
                source,
                WorkflowKind::Verify,
                "verify",
                "main.ratio",
            ),
        ],
    )
    .unwrap()
}

fn task_args(prepared: &ratio::Prepared) -> Vec<Value> {
    vec![
        Value::record(vec![
            ("brief", Value::text("Review")),
            ("title", Value::text("Review")),
            (
                "access",
                prepared.enum_value("Access", "read", None).unwrap(),
            ),
            ("follow_up", Value::bool(false)),
            ("keys", Value::list(Vec::new()).unwrap()),
        ])
        .unwrap(),
    ]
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
fn pinned_export_replays_recorded_host_effect_once_and_keeps_output() {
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
    let prepared = Arc::new(ratio::prepare(&program).unwrap());
    let entry = resolved.entry();
    let calls = Arc::new(AtomicUsize::new(0));
    let host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    host.op("context.main", Ok(Value::int(5)));
    let recorded_calls = Arc::clone(&calls);
    host.operation_handler(move |_, _| {
        recorded_calls.fetch_add(1, Ordering::SeqCst);
        Some(Ok(Value::unit()))
    });
    host.load(&prepared);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new([19; 32]).unwrap(),
    ));
    let eval = ratio::evaluate_with(
        Arc::clone(&prepared),
        entry,
        task_args(&prepared),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&recording) as Arc<dyn Host>,
    )
    .unwrap()
    .with_tape(Arc::clone(&recording) as Arc<dyn Tape>);
    let first = block_on(eval).outcome;
    assert!(
        calls.load(Ordering::SeqCst) > 0,
        "the recording observed host effects"
    );

    let replay_calls = Arc::new(AtomicUsize::new(0));
    let replay_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    replay_host.op("context.main", Ok(Value::int(5)));
    let observed = Arc::clone(&replay_calls);
    replay_host.operation_handler(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Some(Ok(Value::unit()))
    });
    replay_host.load(&prepared);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&replay_host) as Arc<dyn Host>,
            &recording.tape(),
            ReplayOptions::default(),
        )
        .unwrap(),
    );
    let eval = ratio::evaluate_with(
        Arc::clone(&prepared),
        entry,
        task_args(&prepared),
        Limits::default(),
        CancelToken::new(),
        &replay_host.session(),
        Arc::clone(&replay) as Arc<dyn Host>,
    )
    .unwrap()
    .with_tape(Arc::clone(&replay) as Arc<dyn Tape>);
    let second = block_on(eval).outcome;
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
    assert_eq!(replay.divergence(), None);
    assert_eq!(
        replay_calls.load(Ordering::SeqCst),
        0,
        "replay consumes recorded observations"
    );
    assert!(matches!(first, Outcome::Returned(_)));

    let failing_calls = Arc::new(AtomicUsize::new(0));
    let failing_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    failing_host.op("context.main", Ok(Value::int(5)));
    failing_host.op(
        "context.append_task",
        Err(HostError::Invalid {
            message: "recorded host failure".to_owned(),
        }),
    );
    let observed = Arc::clone(&failing_calls);
    failing_host.operation_handler(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Some(Ok(Value::unit()))
    });
    failing_host.load(&prepared);
    let failure_recording = Arc::new(TapeHost::record(
        Arc::clone(&failing_host) as Arc<dyn Host>,
        RecordOptions::new([20; 32]).unwrap(),
    ));
    let failed = block_on(
        ratio::evaluate_with(
            Arc::clone(&prepared),
            entry,
            task_args(&prepared),
            Limits::default(),
            CancelToken::new(),
            &failing_host.session(),
            Arc::clone(&failure_recording) as Arc<dyn Host>,
        )
        .unwrap()
        .with_tape(Arc::clone(&failure_recording) as Arc<dyn Tape>),
    )
    .outcome;
    assert!(matches!(failed, Outcome::Raised(_)));
    assert!(failing_calls.load(Ordering::SeqCst) > 0);

    let failure_replay_calls = Arc::new(AtomicUsize::new(0));
    let failure_replay_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    failure_replay_host.op("context.main", Ok(Value::int(5)));
    failure_replay_host.op("context.append_task", Ok(Value::unit()));
    let observed = Arc::clone(&failure_replay_calls);
    failure_replay_host.operation_handler(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Some(Ok(Value::unit()))
    });
    failure_replay_host.load(&prepared);
    let failure_replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&failure_replay_host) as Arc<dyn Host>,
            &failure_recording.tape(),
            ReplayOptions::default(),
        )
        .unwrap(),
    );
    let replayed_failure = block_on(
        ratio::evaluate_with(
            Arc::clone(&prepared),
            entry,
            task_args(&prepared),
            Limits::default(),
            CancelToken::new(),
            &failure_replay_host.session(),
            Arc::clone(&failure_replay) as Arc<dyn Host>,
        )
        .unwrap()
        .with_tape(Arc::clone(&failure_replay) as Arc<dyn Tape>),
    )
    .outcome;
    assert!(matches!(replayed_failure, Outcome::Raised(_)));
    assert_eq!(format!("{failed:?}"), format!("{replayed_failure:?}"));
    assert_eq!(failure_replay.divergence(), None);
    assert_eq!(failure_replay_calls.load(Ordering::SeqCst), 0);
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
        resolved.preflight(resolved.export().contract.input, &capabilities),
        Err(WorkflowLibraryError::Capability)
    );
    capabilities.extend(resolved.export().contract.capabilities.iter().cloned());
    assert_eq!(
        resolved.preflight([9; 32], &capabilities),
        Err(WorkflowLibraryError::Contract)
    );
    assert_eq!(
        resolved.preflight(resolved.export().contract.input, &capabilities),
        Ok(())
    );
    assert_eq!(
        resolved.validate_result(Ok(resolved.export().contract.output)),
        Ok(())
    );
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
    let duplicate = vec![
        export(
            &program,
            "user:first",
            WorkflowKind::Task,
            "shared",
            "main.ratio"
        );
        2
    ];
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
        vec![export(
            &program,
            "user:first",
            WorkflowKind::Turn,
            "shared",
            "main.ratio",
        )],
    )
    .unwrap();
    assert_eq!(
        WorkflowCatalog::checked(&program, &[absent]).err(),
        Some(WorkflowLibraryError::Missing)
    );
    let mut overclaimed = export(
        &program,
        "user:first",
        WorkflowKind::Task,
        "shared",
        "main.ratio",
    );
    overclaimed.contract.capabilities.push("write".to_owned());
    let overclaimed = WorkflowLibrary::new(
        "user:first",
        "1.0.0",
        package.closure_hash,
        vec![overclaimed],
    )
    .unwrap();
    assert_eq!(
        WorkflowCatalog::checked(&program, &[overclaimed]).err(),
        Some(WorkflowLibraryError::Contract)
    );
}
