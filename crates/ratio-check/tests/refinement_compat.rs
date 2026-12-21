//! Compatibility checks for variant lookup after adding refinement's prelude enums.

use ratio_check::{Checked, Code};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn check(source: &str) -> Checked {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.internal_errors().is_empty(),
        "{:?}",
        checked.internal_errors()
    );
    checked
}

#[test]
fn bare_path_keeps_its_legacy_meaning_and_qualified_refinement_resolves() {
    let checked = check(
        r#"
fn legacy() -> KeyTarget {
  let target = Path { path: "x" }
  target
}
fn selector() -> RefineTarget {
  RefineTarget.Path { target: KeyTarget.Key { name: "path" } }
}
fn kept(lock: Locked<Int>) -> Int {
  match lock {
    Kept { value } => value,
    Superseded { .. } => 0
  }
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn user_defined_refinement_homonyms_still_participate_in_bare_lookup() {
    let checked = check(
        r#"
enum RefineTarget { Local { name: Str } }
enum Locked { Kept { value: Int } }
fn selector() -> RefineTarget {
  let selector = Local { name: "x" }
  selector
}
fn lock() -> Locked {
  let lock = Kept { value: 1 }
  lock
}
"#,
    );
    assert!(checked.diagnostics.is_empty(), "{:?}", checked.diagnostics);
}

#[test]
fn unrelated_prelude_variants_still_report_ambiguity() {
    let checked = check(
        r#"
fn ambiguous() -> Bool {
  let denied = Denied { by: user }
  true
}
"#,
    );
    assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.code, Code::AmbiguousVariant);
    assert!(diagnostic.message.contains("Outcome"));
    assert!(diagnostic.message.contains("ErrorKind"));
}

#[test]
fn genuine_locked_variants_are_absent_from_context_free_lookup() {
    let checked = check(
        r#"
fn forge() -> Bool {
  let forged = Kept { value: 1 }
  true
}
"#,
    );
    assert_eq!(checked.diagnostics.len(), 1, "{:?}", checked.diagnostics);
    let diagnostic = &checked.diagnostics[0];
    assert_eq!(diagnostic.code, Code::UnknownVariant);
    assert_eq!(diagnostic.message, "no enum in scope has a variant `Kept`");
}
