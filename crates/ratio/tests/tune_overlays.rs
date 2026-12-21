use ratio::overlay::{Overlay, OverlayError, Rebase, TuneValue};
use ratio::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn load(source: &str) -> ratio::Loaded {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let entry = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, source.as_bytes().to_vec());
    Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap())
}

fn program(source: &str) -> ratio::ir::Program {
    let loaded = load(source);
    let checked = ratio::check(&loaded);
    ratio::lower(&loaded, &checked).unwrap()
}

const SOURCE: &str = r#"
meta { canary: "suite" }
tune(evolvable) STEPS: Int in 4..=60 = 12
tune(evolvable) STYLE: Str in ["brief", "full"] = "brief"
tune FIXED: Int in 1..=10 = 3
"#;

fn document(program: &ratio::ir::Program, values: &str) -> String {
    let package = &program.packages[0];
    format!(
        r#"{{"package":"user:app","base_closure_hash":"{}","values":{values}}}"#,
        package.closure_hash_hex(),
    )
}

#[test]
fn s2_a_untrusted_channel_has_a_strict_value_schema() {
    let ir = program(SOURCE);
    let overlay = Overlay::load(&ir, &document(&ir, r#"{"STEPS":17,"STYLE":"brief"}"#)).unwrap();
    assert_eq!(overlay.values()["STEPS"], TuneValue::Int(17));
    for key in ["permissions", "rules", "modes", "paths", "location", "tools", "imports", "effects", "FIXED"] {
        let values = format!(r#"{{"{key}":12}}"#);
        assert_eq!(
            Overlay::load(&ir, &document(&ir, &values)).unwrap_err(),
            OverlayError::UnknownTune(key.to_owned()),
        );
    }
    for values in [r#"{"STEPS":61}"#, r#"{"STEPS":"12"}"#, r#"{"STYLE":{"instruction":"brief"}}"#] {
        assert!(matches!(
            Overlay::load(&ir, &document(&ir, values)),
            Err(OverlayError::OutsideRange(_)),
        ));
    }
    assert_eq!(
        Overlay::load(&ir, &document(&ir, r#"{"STEPS":42,"STEPS":12}"#)).unwrap_err(),
        OverlayError::InvalidDocument,
    );
}

#[test]
fn s2_c_pin_key_and_rebase() {
    let base = program(SOURCE);
    let first = Overlay::load(&base, &document(&base, r#"{"STEPS":17,"STYLE":"brief"}"#)).unwrap();
    let reordered = Overlay::load(&base, &document(&base, r#"{"STYLE":"brief","STEPS":17}"#)).unwrap();
    let another = Overlay::load(&base, &document(&base, r#"{"STEPS":18,"STYLE":"brief"}"#)).unwrap();
    assert_eq!(first.pin(), reordered.pin());
    assert_ne!(first.pin(), another.pin());

    let updated = program(&SOURCE.replace("= 12", "= 13"));
    assert_eq!(first.rebase(&updated), Rebase::NeedsReevaluation);
    assert_eq!(first.pin().closure_hash, base.packages[0].closure_hash);
    assert_eq!(
        Overlay::load(&updated, &document(&base, r#"{"STEPS":17}"#)).unwrap_err(),
        OverlayError::ClosureMismatch,
    );
    let narrowed = program(&SOURCE.replace("..=60", "..=15"));
    assert_eq!(
        first.rebase(&narrowed),
        Rebase::Dropped(OverlayError::OutsideRange("STEPS".to_owned())),
    );
}

#[test]
fn s2_b_canary_and_invariant_dependencies_are_required() {
    let missing = ratio::check(&load("tune(evolvable) LIMIT: Int in 1..=9 = 3"));
    assert!(missing.diagnostics.iter().any(|diagnostic| diagnostic.code == ratio::checker::Code::Canary));

    let invariant = format!("{SOURCE}\nfn floor() -> Int {{ STEPS }}\n@invariant fn verify() -> Bool {{ floor() > 3 }}\n");
    let checked = ratio::check(&load(&invariant));
    assert!(checked.diagnostics.iter().any(|diagnostic| diagnostic.code == ratio::checker::Code::Tune));
}
