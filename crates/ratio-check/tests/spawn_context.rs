//! SpawnOpts carries explicit context selection as a typed, optional Transcript boundary.

use ratio_check::Code;
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn codes(source: &str) -> Vec<Code> {
    let package = PackageId::new(Source::User, PackageName::parse("app").expect("package"));
    let mut registry = MemoryRegistry::new();
    let entry = RelPath::parse("main.ratio").expect("entry path");
    registry.set_entry(&package, entry.clone());
    registry.add_file(&package, entry, source.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").expect("qualified package"));
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.internal_errors().is_empty(),
        "{:?}",
        checked.internal_errors()
    );
    checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code)
        .collect()
}

#[test]
fn spawn_context_omission_fresh_and_excerpt_are_distinct_typed_choices() {
    let found = codes(
        r#"
fn inherit() -> SpawnOpts { {} }
fn fresh() -> SpawnOpts { { context: SpawnContext.Fresh } }
fn excerpt(conv: Conversation) -> SpawnOpts {
  let selected = context.excerpt(conv, last_turns: 2)
  { context: SpawnContext.Excerpt { transcript: selected } }
}
"#,
    );
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn spawn_context_does_not_accept_free_text_instead_of_a_transcript() {
    let found = codes(
        r#"
fn invalid() -> SpawnOpts {
  { context: SpawnContext.Excerpt { transcript: "copied conversation text" } }
}
"#,
    );
    assert_eq!(found, [Code::Mismatch]);
}
