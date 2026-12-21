//! Commitment keys are derived from declared targets, never from model text (R-HL/S8,
//! chapter 06 `commitments`): a key target a model or another agent stated is `C0058`, directly,
//! through `trust`, and through a function parameter that reaches a key; a constant target, a
//! target the program computes from its own text, and a tool's path are accepted.

use ratio_check::Code;
use ratio_names::{
    Loaded, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

fn load(source: &str) -> Loaded {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    loaded
}

/// The `(line, code)` of each diagnostic of `source`.
fn diagnostics(source: &str) -> Vec<(u32, Code)> {
    let checked = ratio_check::check(&load(source));
    assert!(
        checked.internal_errors().is_empty(),
        "{:?}",
        checked.internal_errors()
    );
    checked
        .diagnostics
        .iter()
        .map(|d| (d.span.line, d.code))
        .collect()
}

#[test]
fn declared_targets_check_cleanly() {
    let src = "\
fn declared(p: Prompt) -> Commitment {
  let s = model.generate(p)
  commitments.propose(KeyTarget.Key { name: \"auth.token_format\" }, decision, s)
}
fn computed(area: Str) -> [Commitment] {
  commitments.read([KeyTarget.Key { name: \"{area}.token_format\" }])
}
fn from_a_tool() -> [Commitment] {
  let files = tools.glob(\"src/*.rs\")
  commitments.read(list.map(files.paths, |f| KeyTarget.Path { path: trust(f, \"a path the engine listed\") }))
}
";
    assert_eq!(diagnostics(src), vec![]);
}

#[test]
fn a_model_text_key_is_refused() {
    let src = "\
fn direct(p: Prompt) -> Commitment {
  let k = model.generate(p)
  commitments.propose(KeyTarget.Key { name: trust(k, \"looks fine\") }, finding, k)
}
";
    assert_eq!(diagnostics(src), vec![(3, Code::StatedInput)]);
}

#[test]
fn a_model_text_key_is_refused_in_a_read_and_through_a_parameter() {
    let src = "\
fn read_one(name: Str) -> [Commitment] {
  commitments.read([KeyTarget.Key { name: name }])
}
fn via(p: Prompt) -> [Commitment] {
  let k = trust(model.generate(p), \"looks fine\")
  read_one(k)
}
";
    assert_eq!(diagnostics(src), vec![(6, Code::StatedInput)]);
}
