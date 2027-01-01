use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ratio::frame::{FrameOrigin, Scope};
use ratio::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio::{
    CancelToken, Host, Limits, Loader, MemoryRegistry, Outcome, PackageId, PackageName,
    QualifiedName, RelPath, ScriptedHost, Source, Value, WorkflowCatalog, WorkflowContract,
    WorkflowExport, WorkflowInvocation, WorkflowKind, WorkflowLibrary, WorkflowLibraryError,
    block_on,
};

const TASK: &str = concat!(
    include_str!("../../../conformance/workflow-library/task.ratio"),
    "\n",
    include_str!("../../../conformance/workflow-library/turn.ratio"),
    "\n",
    include_str!("../../../conformance/workflow-library/verify.ratio"),
    "\n",
    r#"
pub fn required(value: Int) -> Int { value }
pub fn defaulted(value: Int = 1) -> Int { value }
pub fn trusted_instructions() -> TrustedPrompt {
  prompt { system "Use the approved review rules." }
}
pub fn untrusted_instructions(text: Brief) -> Prompt { prompt { task text } }
pub fn same_prompt(a: Prompt, b: Prompt) -> Bool { a == b }
"#
);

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
        registry.set_entry(package, path.clone());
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
            required: evidence.required.clone(),
            output: evidence.output_digest.unwrap(),
            errors: evidence.errors.clone(),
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

fn returned_value(
    prepared: &Arc<ratio::Prepared>,
    host: &Arc<ScriptedHost>,
    entry: ratio::interp::Entry,
    args: Vec<Value>,
    expected: &str,
) -> Value {
    let outcome = ratio::block_on(
        ratio::evaluate_with(
            Arc::clone(prepared),
            entry,
            args,
            Limits::default(),
            CancelToken::new(),
            &host.session(),
            Arc::clone(host) as Arc<dyn Host>,
        )
        .unwrap(),
    )
    .outcome;
    let Outcome::Returned(value) = outcome else {
        panic!("{expected}, got {outcome:?}");
    };
    value
}

fn task_with_profile(prepared: &ratio::Prepared, profile: Option<Value>) -> Value {
    let mut fields = vec![
        ("brief", Value::text("Review")),
        ("title", Value::text("Review")),
        (
            "access",
            prepared.enum_value("Access", "read", None).unwrap(),
        ),
        ("follow_up", Value::bool(false)),
        ("keys", Value::list(Vec::new()).unwrap()),
    ];
    if let Some(profile) = profile {
        fields.push(("profile", profile));
    }
    Value::record(fields).unwrap()
}

fn start_shared_entry(host: &ScriptedHost, prepared: &ratio::Prepared) {
    let entry = prepared
        .loaded()
        .harnesses
        .into_iter()
        .find_map(|origin| match origin {
            FrameOrigin::Harness {
                package,
                entry_hash,
                key,
            } if package.as_ref() == "user:first" && key.as_ref() == "main.ratio::shared" => {
                Some(FrameOrigin::Entry {
                    package,
                    entry_hash,
                    key,
                })
            }
            _ => None,
        })
        .expect("the checked shared task entry is loaded");
    host.start_entry(entry);
}

#[test]
fn workflow_opaque_input_types_validate_task_prompts_and_turn_images() {
    let program = program();
    let prepared = Arc::new(ratio::prepare(&program).unwrap());
    let task_entry = prepared
        .find_in("user:first", "main.ratio", "shared")
        .unwrap();
    let turn_entry = prepared
        .find_in("user:first", "main.ratio", "on_turn")
        .unwrap();
    let host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    host.load(&prepared);
    let trusted_entry = prepared
        .find_in("user:first", "main.ratio", "trusted_instructions")
        .unwrap();
    let trusted = returned_value(
        &prepared,
        &host,
        trusted_entry,
        Vec::new(),
        "expected the checked trusted prompt",
    );
    let plain_entry = prepared
        .find_in("user:first", "main.ratio", "untrusted_instructions")
        .unwrap();
    let plain = returned_value(
        &prepared,
        &host,
        plain_entry,
        vec![Value::text("caller supplied text")],
        "expected the checked plain prompt",
    );
    let equality_entry = prepared
        .find_in("user:first", "main.ratio", "same_prompt")
        .unwrap();
    let equality = returned_value(
        &prepared,
        &host,
        equality_entry,
        vec![trusted.clone(), plain.clone()],
        "expected a Bool prompt comparison",
    );
    assert_eq!(equality.as_bool(), Some(false));

    let base_task = task_with_profile(&prepared, None);
    let base_validation = prepared.validate_workflow_args(task_entry, &[base_task]);
    assert!(
        base_validation.is_ok(),
        "base TaskInput: {base_validation:?}"
    );
    let name_only_profile = Value::record(vec![("name", Value::text("reviewer"))]).unwrap();
    let name_validation = prepared.validate_workflow_args(
        task_entry,
        &[task_with_profile(&prepared, Some(name_only_profile))],
    );
    assert!(name_validation.is_ok(), "profile.name: {name_validation:?}");
    let trusted_profile = Value::record(vec![
        ("name", Value::text("reviewer")),
        ("file_instructions", trusted),
    ])
    .unwrap();
    let trusted_validation = prepared.validate_workflow_args(
        task_entry,
        &[task_with_profile(&prepared, Some(trusted_profile))],
    );
    assert!(
        trusted_validation.is_ok(),
        "profile.file_instructions TrustedPrompt: {trusted_validation:?}"
    );
    let plain_profile = Value::record(vec![
        ("name", Value::text("reviewer")),
        ("file_instructions", plain),
    ])
    .unwrap();
    let untrusted = task_with_profile(&prepared, Some(plain_profile));
    assert!(
        prepared
            .validate_workflow_args(task_entry, &[untrusted])
            .is_err()
    );

    let image = Value::host_image("image/png", 1, 1, b"\x89PNG\r\n\x1a\n".to_vec()).unwrap();
    let attachment = Value::record(vec![
        ("name", Value::text("screen.png")),
        ("kind", Value::text("image")),
        ("image", image),
        ("bytes", Value::int(8)),
    ])
    .unwrap();
    let turn = Value::record(vec![
        ("message", Value::text("Inspect this image.")),
        ("payloads", Value::list(Vec::new()).unwrap()),
        ("attachments", Value::list(vec![attachment]).unwrap()),
        ("index", Value::int(0)),
        ("resumed", Value::bool(false)),
    ])
    .unwrap();
    assert!(prepared.validate_workflow_args(turn_entry, &[turn]).is_ok());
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
fn defaulted_and_required_inputs_have_different_checked_digests() {
    let program = program();
    let signature = |name: &str| {
        let (module, item) = program
            .modules
            .iter()
            .enumerate()
            .find_map(|(module, module_ir)| {
                module_ir
                    .items
                    .iter()
                    .enumerate()
                    .find_map(|(item, maybe)| {
                        maybe
                            .as_ref()
                            .is_some_and(|entry| entry.name == name)
                            .then_some((module, item))
                    })
            })
            .unwrap();
        let id = ratio::ir::ItemId {
            module: u32::try_from(module).unwrap(),
            item: u32::try_from(item).unwrap(),
        };
        program
            .workflow_signatures
            .iter()
            .find(|signature| signature.item == id)
            .unwrap()
    };
    assert_eq!(signature("required").required, [true]);
    assert_eq!(signature("defaulted").required, [false]);
    assert_ne!(
        signature("required").input_digest,
        signature("defaulted").input_digest
    );
}

#[test]
fn rejects_versions_outside_ratio_version_syntax() {
    let program = program();
    let package = program
        .packages
        .iter()
        .find(|package| package.name == "user:first")
        .unwrap();
    assert_eq!(
        WorkflowLibrary::new(
            "user:first",
            "01.2.3",
            package.closure_hash,
            vec![export(
                &program,
                "user:first",
                WorkflowKind::Task,
                "shared",
                "main.ratio"
            )]
        )
        .unwrap_err(),
        WorkflowLibraryError::Malformed
    );
}

#[test]
fn preflight_rejects_bad_digest_and_missing_capability_before_effects() {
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
    let prepared = ratio::prepare(&program).unwrap();
    let capabilities = resolved
        .export()
        .contract
        .capabilities
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    for (input_digest, provided_capabilities, expected) in [
        (
            [9; 32],
            capabilities.clone(),
            WorkflowLibraryError::Contract,
        ),
        (
            resolved.export().contract.input,
            BTreeSet::new(),
            WorkflowLibraryError::Capability,
        ),
    ] {
        let effect_calls = Arc::new(AtomicUsize::new(0));
        let guard_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
        let observed = Arc::clone(&effect_calls);
        guard_host.operation_handler(move |_, _| {
            observed.fetch_add(1, Ordering::SeqCst);
            Some(Ok(Value::unit()))
        });
        let refusal = block_on(resolved.invoke(WorkflowInvocation {
            args: task_args(&prepared),
            input_digest,
            capabilities: &provided_capabilities,
            limits: Limits::default(),
            cancel: CancelToken::new(),
            session: &guard_host.session(),
            host: Arc::clone(&guard_host) as Arc<dyn Host>,
            tape: None,
        }));
        assert_eq!(refusal.err(), Some(expected));
        assert_eq!(effect_calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn malformed_args_are_rejected_before_host_effects() {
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
    let prepared = ratio::prepare(&program).unwrap();
    let capabilities = resolved
        .export()
        .contract
        .capabilities
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    let bad_effects = Arc::new(AtomicUsize::new(0));
    let bad_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    let observed = Arc::clone(&bad_effects);
    bad_host.operation_handler(move |_, _| {
        observed.fetch_add(1, Ordering::SeqCst);
        Some(Ok(Value::unit()))
    });
    let mut malformed_args = task_args(&prepared);
    malformed_args[0] = Value::record(vec![
        ("brief", Value::text("Review")),
        ("title", Value::int(7)),
        (
            "access",
            prepared.enum_value("Access", "read", None).unwrap(),
        ),
        ("follow_up", Value::bool(false)),
        ("keys", Value::list(Vec::new()).unwrap()),
    ])
    .unwrap();
    let rejected = block_on(resolved.invoke(WorkflowInvocation {
        args: malformed_args,
        input_digest: resolved.export().contract.input,
        capabilities: &capabilities,
        limits: Limits::default(),
        cancel: CancelToken::new(),
        session: &bad_host.session(),
        host: Arc::clone(&bad_host) as Arc<dyn Host>,
        tape: None,
    }));
    assert_eq!(rejected.err(), Some(WorkflowLibraryError::Contract));
    assert_eq!(bad_effects.load(Ordering::SeqCst), 0);
}

#[test]
fn recorded_host_effects_replay_without_repeating_effects() {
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
    let prepared = ratio::prepare(&program).unwrap();
    let capabilities = resolved
        .export()
        .contract
        .capabilities
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    let host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    host.op("context.main", Ok(Value::int(5)));
    host.op("context.append_task", Ok(Value::unit()));
    host.load(&prepared);
    start_shared_entry(&host, &prepared);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new([19; 32]).unwrap(),
    ));
    let first = block_on(resolved.invoke(WorkflowInvocation {
        args: task_args(&prepared),
        input_digest: resolved.export().contract.input,
        capabilities: &capabilities,
        limits: Limits::default(),
        cancel: CancelToken::new(),
        session: &host.session(),
        host: Arc::clone(&recording) as Arc<dyn Host>,
        tape: Some(Arc::clone(&recording) as Arc<dyn Tape>),
    }))
    .unwrap()
    .outcome;
    let recorded_ops = host.ops_seen();
    assert!(
        recorded_ops.iter().any(|(name, _)| name == "context.main"),
        "the recording reached context.main; outcome: {first:?}; ops: {recorded_ops:?}"
    );
    assert!(
        recorded_ops
            .iter()
            .any(|(name, _)| name == "context.append_task"),
        "the recording reached context.append_task; outcome: {first:?}; ops: {recorded_ops:?}"
    );

    let replay_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    replay_host.op("context.main", Ok(Value::int(5)));
    replay_host.op("context.append_task", Ok(Value::unit()));
    replay_host.load(&prepared);
    start_shared_entry(&replay_host, &prepared);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&replay_host) as Arc<dyn Host>,
            &recording.tape(),
            ReplayOptions::default(),
        )
        .unwrap(),
    );
    let second = block_on(resolved.invoke(WorkflowInvocation {
        args: task_args(&prepared),
        input_digest: resolved.export().contract.input,
        capabilities: &capabilities,
        limits: Limits::default(),
        cancel: CancelToken::new(),
        session: &replay_host.session(),
        host: Arc::clone(&replay) as Arc<dyn Host>,
        tape: Some(Arc::clone(&replay) as Arc<dyn Tape>),
    }))
    .unwrap()
    .outcome;
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
    assert_eq!(replay.divergence(), None);
    assert!(
        replay_host.ops_seen().is_empty(),
        "replay consumes recorded observations without live host operations"
    );
    assert!(matches!(first, Outcome::Returned(_)));
}

#[test]
fn recorded_host_failures_replay_without_repeating_effects() {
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
    let prepared = ratio::prepare(&program).unwrap();
    let capabilities = resolved
        .export()
        .contract
        .capabilities
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>();
    let failing_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    failing_host.op("context.main", Ok(Value::int(5)));
    failing_host.op(
        "context.append_task",
        Err("recorded host failure".to_owned()),
    );
    failing_host.load(&prepared);
    start_shared_entry(&failing_host, &prepared);
    let failure_recording = Arc::new(TapeHost::record(
        Arc::clone(&failing_host) as Arc<dyn Host>,
        RecordOptions::new([20; 32]).unwrap(),
    ));
    let failed = block_on(resolved.invoke(WorkflowInvocation {
        args: task_args(&prepared),
        input_digest: resolved.export().contract.input,
        capabilities: &capabilities,
        limits: Limits::default(),
        cancel: CancelToken::new(),
        session: &failing_host.session(),
        host: Arc::clone(&failure_recording) as Arc<dyn Host>,
        tape: Some(Arc::clone(&failure_recording) as Arc<dyn Tape>),
    }))
    .unwrap()
    .outcome;
    assert!(matches!(failed, Outcome::Raised(_)));
    let failure_ops = failing_host.ops_seen();
    assert!(
        failure_ops
            .iter()
            .any(|(name, _)| name == "context.append_task"),
        "the failing host was reached; outcome: {failed:?}; ops: {failure_ops:?}"
    );

    let failure_replay_host = Arc::new(ScriptedHost::new("workflow-library", Scope::session()));
    failure_replay_host.op("context.main", Ok(Value::int(5)));
    failure_replay_host.op("context.append_task", Ok(Value::unit()));
    failure_replay_host.load(&prepared);
    start_shared_entry(&failure_replay_host, &prepared);
    let failure_replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&failure_replay_host) as Arc<dyn Host>,
            &failure_recording.tape(),
            ReplayOptions::default(),
        )
        .unwrap(),
    );
    let replayed_failure = block_on(resolved.invoke(WorkflowInvocation {
        args: task_args(&prepared),
        input_digest: resolved.export().contract.input,
        capabilities: &capabilities,
        limits: Limits::default(),
        cancel: CancelToken::new(),
        session: &failure_replay_host.session(),
        host: Arc::clone(&failure_replay) as Arc<dyn Host>,
        tape: Some(Arc::clone(&failure_replay) as Arc<dyn Tape>),
    }))
    .unwrap()
    .outcome;
    assert!(matches!(replayed_failure, Outcome::Raised(_)));
    assert_eq!(format!("{failed:?}"), format!("{replayed_failure:?}"));
    assert_eq!(failure_replay.divergence(), None);
    assert!(
        failure_replay_host.ops_seen().is_empty(),
        "failure replay consumes recorded observations without live host operations"
    );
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
    let prepared = ratio::prepare(&program).unwrap();
    let entry = prepared
        .find_in("user:first", "main.ratio", "shared")
        .unwrap();
    assert!(
        prepared
            .validate_workflow_result(entry, &Value::int(7))
            .is_err()
    );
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
    assert_eq!(resolved.validate_result(Err("Invalid")), Ok(()));
    assert_eq!(
        resolved.validate_result(Err("NotAnErrorKind")),
        Err(WorkflowLibraryError::UndeclaredError)
    );
}

#[test]
fn rejects_empty_and_duplicate_libraries() {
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
}

#[test]
fn rejects_stale_pins_and_unresolved_exports() {
    let program = program();
    let package = program
        .packages
        .iter()
        .find(|item| item.name == "user:first")
        .unwrap();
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
}

#[test]
fn rejects_overclaimed_capabilities_and_errors() {
    let program = program();
    let package = program
        .packages
        .iter()
        .find(|item| item.name == "user:first")
        .unwrap();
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
    let mut invalid_error = export(
        &program,
        "user:first",
        WorkflowKind::Task,
        "shared",
        "main.ratio",
    );
    invalid_error
        .contract
        .errors
        .push("NotAnErrorKind".to_owned());
    let invalid_error = WorkflowLibrary::new(
        "user:first",
        "1.0.0",
        package.closure_hash,
        vec![invalid_error],
    )
    .unwrap();
    assert_eq!(
        WorkflowCatalog::checked(&program, &[invalid_error]).err(),
        Some(WorkflowLibraryError::Contract)
    );
}

#[test]
fn rejects_invalid_output_contract() {
    let program = program();
    let package = program
        .packages
        .iter()
        .find(|item| item.name == "user:first")
        .unwrap();
    let mut invalid_output = export(
        &program,
        "user:first",
        WorkflowKind::Task,
        "shared",
        "main.ratio",
    );
    invalid_output.contract.output = [9; 32];
    let invalid_output = WorkflowLibrary::new(
        "user:first",
        "1.0.0",
        package.closure_hash,
        vec![invalid_output],
    )
    .unwrap();
    assert_eq!(
        WorkflowCatalog::checked(&program, &[invalid_output]).err(),
        Some(WorkflowLibraryError::Contract)
    );
}
