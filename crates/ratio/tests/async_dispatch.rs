use std::sync::Arc;

use ratio::frame::Scope;
use ratio::{CancelToken, Limits, Outcome, Prepared, ScriptedHost};

const SOURCE: &str = r#"
fn available() -> Bool { tools.async_available() }
"#;

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("async_probe").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let loaded = ratio::Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&ratio::QualifiedName::parse("user:async_probe").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

#[test]
fn legacy_host_declines_async_tool_capability_without_starting_work() {
    let program = prepared();
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(&program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(&program),
        program.find_root("main.ratio", "available").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();

    assert!(
        matches!(ratio::block_on(evaluation).outcome, Outcome::Returned(value) if value.as_bool() == Some(false)),
        "a legacy host must report async tools unavailable"
    );
    assert!(host.operations().is_empty(), "preflight must have no host effects");
    assert!(host.chats().is_empty(), "preflight must not call a model");
}