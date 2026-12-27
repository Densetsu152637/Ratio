//! Conformance of the public and internal refinement signatures and prelude types.

use ratio_check::{Code, Diagnostic, builtin_rules, builtin_rules_with_internal};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

const HIDDEN: &str = "model.generate_refined";

fn check(source: &str) -> Vec<Diagnostic> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);

    let checked = ratio_check::check(&loaded);
    assert!(
        checked.internal_errors().is_empty(),
        "{:?}",
        checked.internal_errors()
    );
    checked.diagnostics
}

#[test]
fn public_generate_as_retains_its_ordinary_signature() {
    let public = builtin_rules();
    let ordinary = public
        .iter()
        .find(|rule| rule.name == "model.generate_as")
        .expect("ordinary generation is a public builtin");
    assert!(ordinary.generic);
    assert_eq!(ordinary.param_types, ["Prompt", "GenOpts"]);
    assert_eq!(
        ordinary.param_specs,
        [("p".to_owned(), false), ("opts".to_owned(), true)]
    );
    assert_eq!(ordinary.effects, ["model"]);
    assert!(!public.iter().any(|rule| rule.name == HIDDEN));
}

#[test]
fn compiler_emitted_generation_has_runtime_signature_metadata() {
    let internal = builtin_rules_with_internal();
    let entries: Vec<_> = internal.iter().filter(|rule| rule.name == HIDDEN).collect();
    let [refined] = entries.as_slice() else {
        panic!("expected one internal refinement signature, found {entries:?}");
    };
    assert!(refined.generic);
    assert_eq!(refined.params, ["p", "opts", "refine"]);
    assert_eq!(
        refined.param_types,
        ["Prompt", "GenOpts", "Map<Str, RefineTarget>"]
    );
    assert_eq!(
        refined.param_specs,
        [
            ("p".to_owned(), false),
            ("opts".to_owned(), true),
            ("refine".to_owned(), false),
        ]
    );
    assert_eq!(refined.attrs, ["effect", "effect", "schema"]);
    assert_eq!(refined.effects, ["model", "write"]);
}

#[test]
fn source_cannot_call_or_reference_the_internal_signature() {
    for source in [
        "\
        type Reply = { field: Int }\n\
        fn f(p: Prompt, r: Map<Str, RefineTarget>) { model.generate_refined::<Reply>(p, refine: r) }",
        "fn f() -> fn(Prompt) -> Int { model.generate_refined }",
    ] {
        let diagnostics = check(source);
        assert!(
            diagnostics.iter().any(|d| d.code == Code::InternalBuiltin),
            "expected internal builtin diagnostic for {source}: {diagnostics:?}"
        );
    }
}

#[test]
fn prelude_refinement_types_have_exhaustive_payloads() {
    let diagnostics = check(
        "
fn target_of(selector: RefineTarget) -> KeyTarget {
  match selector {
    Decision { target } => target,
    Path { target } => target,
    Identifier { target } => target,
  }
}
fn kept(lock: Locked<Int>) -> Int? {
  match lock {
    Kept { value } => value,
    Superseded { .. } => none,
  }
}
fn replacement(lock: Locked<Str>) -> { value: Untrusted<Str>, basis: Untrusted<[Str]> }? {
  match lock {
    Kept { .. } => none,
    Superseded { value, basis } => { value: value, basis: basis },
  }
}
",
    );
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
}

#[test]
fn source_cannot_mint_a_genuine_locked_value() {
    let diagnostics = check("fn f() -> Locked<Int> { Locked.Kept { value: 1 } }");
    assert!(
        diagnostics.iter().any(|d| {
            d.code == Code::UnknownVariant
                && d.message.contains("only be produced by model refinement")
        }),
        "expected Locked construction refusal: {diagnostics:?}"
    );
}

#[test]
fn replacement_value_and_basis_cannot_flow_to_trusted_parameters() {
    for (field, ty) in [("value", "Str"), ("basis", "[Str]")] {
        let source = format!(
            "
fn consume(x: {ty}) -> Int {{ 0 }}
fn read_replacement(lock: Locked<Str>) -> Int {{
  match lock {{
    Kept {{ .. }} => 0,
    Superseded {{ {field}, .. }} => consume({field}),
  }}
}}
"
        );
        let diagnostics = check(&source);
        assert!(
            diagnostics.iter().any(|d| d.code == Code::Untrusted),
            "expected untrusted {field} to be refused: {diagnostics:?}"
        );
    }
}
