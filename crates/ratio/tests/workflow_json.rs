use std::collections::BTreeSet;
use std::sync::Arc;

use ratio::frame::Scope;
use ratio::{
    CancelToken, Finished, Host, Limits, Loader, MemoryRegistry, Outcome, PackageId, PackageName,
    QualifiedName, RelPath, ScriptedHost, Source, Value, WorkflowCatalog, WorkflowContract,
    WorkflowExport, WorkflowInvocation, WorkflowJsonOutcome, WorkflowKind, WorkflowLibrary,
    WorkflowLibraryError, block_on,
};

const SOURCE: &str = r#"
pub fn echo(value: Int) -> Int { value }
pub fn trusted_echo(value: Str) -> Str { value }
pub fn defaulted(value: Int = 8) -> Int { value }
pub fn fails() -> Int { raise fail("broken", "boom") }
pub fn opaque_result() -> Prompt { prompt { task "opaque" } }
"#;

fn program() -> ratio::ir::Program {
    let package = PackageId::new(Source::User, PackageName::parse("jsonlib").unwrap());
    let mut registry = MemoryRegistry::new();
    let path = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, SOURCE.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&QualifiedName::parse("user:jsonlib").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::lower(&loaded, &checked).unwrap()
}

fn export(program: &ratio::ir::Program, name: &str) -> WorkflowExport {
    let module = program
        .modules
        .iter()
        .position(|module| module.package == "user:jsonlib" && module.path == "main.ratio")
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
        kind: WorkflowKind::Verify,
        name: name.to_owned(),
        path: "main.ratio".to_owned(),
        contract: WorkflowContract {
            input: evidence.input_digest.unwrap(),
            required: evidence.required.clone(),
            output: evidence.output_digest.unwrap(),
            errors: evidence.errors.clone(),
            capabilities: evidence.capabilities.clone(),
        },
    }
}

fn make_library(program: &ratio::ir::Program, exports: Vec<WorkflowExport>) -> WorkflowLibrary {
    let package = program
        .packages
        .iter()
        .find(|package| package.name == "user:jsonlib")
        .unwrap();
    WorkflowLibrary::new("user:jsonlib", "1.0.0", package.closure_hash, exports).unwrap()
}

fn make_catalog<'a>(
    program: &'a ratio::ir::Program,
    library: &'a WorkflowLibrary,
) -> WorkflowCatalog<'a> {
    WorkflowCatalog::checked(program, std::slice::from_ref(library)).unwrap()
}

fn call(
    program: &ratio::ir::Program,
    resolved: &ratio::ResolvedWorkflow<'_>,
    args: Vec<Value>,
    host: &Arc<ScriptedHost>,
) -> Finished {
    let prepared = ratio::prepare(program).unwrap();
    host.load(&prepared);
    let capabilities = BTreeSet::new();
    block_on(resolved.invoke(WorkflowInvocation {
        args,
        input_digest: resolved.export().contract.input,
        capabilities: &capabilities,
        limits: Limits::default(),
        cancel: CancelToken::new(),
        session: &host.session(),
        host: Arc::clone(host) as Arc<dyn Host>,
        tape: None,
    }))
    .unwrap()
}

#[test]
fn workflow_json_decodes_checked_inputs_and_defaults() {
    let program = program();
    let library = make_library(
        &program,
        vec![export(&program, "echo"), export(&program, "defaulted")],
    );
    let catalog = make_catalog(&program, &library);
    let echo = catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            library.digest(),
            WorkflowKind::Verify,
            "echo",
        )
        .unwrap();
    let defaulted = catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            library.digest(),
            WorkflowKind::Verify,
            "defaulted",
        )
        .unwrap();

    let values = echo
        .decode_arguments_json(r#"{"value":7}"#, ratio::Labels::NONE, 1024)
        .unwrap();
    assert_eq!(values[0].as_int(), Some(7));
    let defaults = defaulted
        .decode_arguments_json("{}", ratio::Labels::NONE, 1024)
        .unwrap();
    assert_eq!(defaults[0].as_int(), Some(8));
}

#[test]
fn workflow_json_rejects_malformed_schema_and_heap_overflow() {
    let program = program();
    let library = make_library(&program, vec![export(&program, "echo")]);
    let catalog = make_catalog(&program, &library);
    let echo = catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            library.digest(),
            WorkflowKind::Verify,
            "echo",
        )
        .unwrap();

    assert!(matches!(
        echo.decode_arguments_json(r#"{"value":}"#, ratio::Labels::NONE, 1024),
        Err(ratio::interp::args::WorkflowArgumentsError::Arguments(
            ratio::interp::args::ArgumentsError::NotAnObject(_)
        ))
    ));
    assert!(matches!(
        echo.decode_arguments_json(r#"{"unknown":7}"#, ratio::Labels::NONE, 1024),
        Err(ratio::interp::args::WorkflowArgumentsError::Arguments(
            ratio::interp::args::ArgumentsError::Unknown { .. }
        ))
    ));
    assert!(matches!(
        echo.decode_arguments_json(r#"{"value":"wrong"}"#, ratio::Labels::NONE, 1024),
        Err(ratio::interp::args::WorkflowArgumentsError::Arguments(
            ratio::interp::args::ArgumentsError::Mismatch { .. }
        ))
    ));
    assert_eq!(
        echo.decode_arguments_json(r#"{"value":7}"#, ratio::Labels::NONE, 1)
            .unwrap_err(),
        ratio::interp::args::WorkflowArgumentsError::Arguments(
            ratio::interp::args::ArgumentsError::Heap
        )
    );
    let trusted_library = make_library(&program, vec![export(&program, "trusted_echo")]);
    let trusted_catalog = make_catalog(&program, &trusted_library);
    let trusted = trusted_catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            trusted_library.digest(),
            WorkflowKind::Verify,
            "trusted_echo",
        )
        .unwrap();
    assert_eq!(
        trusted
            .decode_arguments_json(r#"{"value":"untrusted"}"#, ratio::Labels::NONE, 1024)
            .unwrap_err(),
        ratio::interp::args::WorkflowArgumentsError::JsonUnsupported {
            param: "value".to_owned()
        }
    );
}

#[test]
fn workflow_json_encoding_preserves_labels_and_checks_output_signature() {
    let program = program();
    let library = make_library(&program, vec![export(&program, "echo")]);
    let catalog = make_catalog(&program, &library);
    let echo = catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            library.digest(),
            WorkflowKind::Verify,
            "echo",
        )
        .unwrap();
    let host = Arc::new(ScriptedHost::new("workflow-json", Scope::session()));
    let labels = ratio::Labels::source(2);
    let args = echo
        .decode_arguments_json(r#"{"value":7}"#, labels, 1024)
        .unwrap();
    let finished = call(&program, &echo, args, &host);
    assert!(matches!(
        echo.encode_result_json(&finished, 1024).unwrap(),
        WorkflowJsonOutcome::Returned { json, labels: actual }
            if json == "7" && actual == labels
    ));
    assert_eq!(
        echo.encode_result_json(&finished, 0).unwrap_err(),
        WorkflowLibraryError::Heap
    );

    let wrong = Finished {
        outcome: Outcome::Returned(Value::text("wrong")),
        steps: 0,
        heap_peak: 0,
        notices: Vec::new(),
    };
    assert_eq!(
        echo.encode_result_json(&wrong, 1024).unwrap_err(),
        WorkflowLibraryError::Contract
    );
}

#[test]
fn workflow_json_encoding_keeps_declared_failures_as_failures() {
    let program = program();
    let library = make_library(&program, vec![export(&program, "fails")]);
    let catalog = make_catalog(&program, &library);
    let fails = catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            library.digest(),
            WorkflowKind::Verify,
            "fails",
        )
        .unwrap();
    let host = Arc::new(ScriptedHost::new("workflow-json", Scope::session()));
    let finished = call(&program, &fails, Vec::new(), &host);
    assert!(matches!(
        fails.encode_result_json(&finished, 1024).unwrap(),
        WorkflowJsonOutcome::Raised { kind, message, .. }
            if kind == "User" && message.as_deref() == Some("boom")
    ));
}

#[test]
fn workflow_json_encoding_rejects_non_json_output_types() {
    let program = program();
    let library = make_library(&program, vec![export(&program, "opaque_result")]);
    let catalog = make_catalog(&program, &library);
    let opaque = catalog
        .resolve(
            "user:jsonlib",
            "1.0.0",
            library.digest(),
            WorkflowKind::Verify,
            "opaque_result",
        )
        .unwrap();
    let host = Arc::new(ScriptedHost::new("workflow-json", Scope::session()));
    let finished = call(&program, &opaque, Vec::new(), &host);
    assert_eq!(
        opaque.encode_result_json(&finished, 1024).unwrap_err(),
        WorkflowLibraryError::JsonUnsupported
    );
}
