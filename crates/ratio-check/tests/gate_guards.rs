//! Exact propagation and choice provenance exported for acceptance-gate linting.

use std::collections::HashSet;

use ratio_check::{Checked, Code, Key};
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
        checked.is_clean(),
        "diagnostics: {:?}, internal errors: {:?}",
        checked.diagnostics,
        checked.internal_errors()
    );
    checked
}

fn last_key(source: &str, expression: &str) -> Key {
    let start = source
        .rfind(expression)
        .expect("expression in test fixture");
    Key {
        start,
        end: start + expression.len(),
    }
}

fn assert_guard_warning(checked: &Checked, code: Code, site: Key) {
    let warnings: Vec<_> = checked
        .diagnostics
        .iter()
        .filter(|d| matches!(d.code, Code::ModelGuard | Code::ModelTrust))
        .map(|d| (d.code, Key::from(d.span)))
        .collect();
    assert_eq!(warnings, [(code, site)]);
}

#[test]
fn every_prior_derived_tuple_operand_guards_the_later_effect() {
    let source = r#"
type Reply = { pass: Bool }

fn review(p: Prompt) -> Untrusted<Reply> {
  model.generate_as::<Reply>(p)
}

fn write_after_reviews(p: Prompt, file: Str) -> Result<()> {
  let first = result(|| review(p))
  let second = result(|| review(p))
  let later = result(|| review(p))
  let clean: Result<Int> = Ok { value: 1 }
  result(|| {
    let _ = (clean?, (first?).pass, (second?).pass, tools.write_file(file, "checked").bytes,
      (later?).pass)
  })
}
"#;

    let checked = check(source);
    assert_guard_warning(
        &checked,
        Code::ModelGuard,
        last_key(source, r#"tools.write_file(file, "checked")"#),
    );
    assert_eq!(
        checked.tables[0].model_guard_spans,
        HashSet::from([last_key(source, "first?"), last_key(source, "second?")])
    );
}

#[test]
fn every_derived_propagation_in_a_prior_statement_guards_trust() {
    let source = r#"
type Reply = { note: Str }

fn review(p: Prompt) -> Untrusted<Reply> {
  model.generate_as::<Reply>(p)
}

fn trust_after_reviews(p: Prompt) -> Result<Str> {
  let first = result(|| review(p))
  let second = result(|| review(p))
  let later = result(|| review(p))
  let note = review(p).note
  result(|| {
    let _ = (first?, second?)
    let audited = trust(note, because: "both reviews passed")
    let _ = later?
    audited
  })
}
"#;

    let checked = check(source);
    assert_guard_warning(
        &checked,
        Code::ModelTrust,
        last_key(source, r#"trust(note, because: "both reviews passed")"#),
    );
    assert_eq!(
        checked.tables[0].model_guard_spans,
        HashSet::from([last_key(source, "first?"), last_key(source, "second?")])
    );
}

#[test]
fn uncalled_function_body_guards_only_its_own_effect() {
    let source = r#"
fn write_without_calling(p: Prompt, file: Str) -> () {
  let body_review = result(|| model.generate(p))
  let _ = fn() -> () {
    let _ = body_review?
    let _ = tools.write_file(file, "inside")
  }
  let _ = tools.write_file(file, "outside")
}
"#;

    let checked = check(source);
    assert_guard_warning(
        &checked,
        Code::ModelGuard,
        last_key(source, r#"tools.write_file(file, "inside")"#),
    );
    assert_eq!(
        checked.tables[0].model_guard_spans,
        HashSet::from([last_key(source, "body_review?")])
    );
}

#[test]
fn uncalled_function_default_does_not_guard_outer_trust() {
    let source = r#"
fn trust_after_outer_review(p: Prompt) -> Result<Str> {
  let outer_review = result(|| model.generate(p))
  let default_review = result(|| model.generate(p))
  result(|| {
    let note = outer_review?
    let _ = fn(value: Untrusted<Str> = default_review?) -> Untrusted<Str> { value }
    trust(note, because: "outer review passed")
  })
}
"#;

    let checked = check(source);
    assert_guard_warning(
        &checked,
        Code::ModelTrust,
        last_key(source, r#"trust(note, because: "outer review passed")"#),
    );
    assert_eq!(
        checked.tables[0].model_guard_spans,
        HashSet::from([last_key(source, "outer_review?")])
    );
}

#[test]
fn choices_record_formalise_calls_and_unreassigned_locals() {
    let source = r"
fn compare(p: Prompt) -> (Int, Int, Int) {
  let direct = match think.formalise::<Float>(p, expr, { a: 1.0 }) {
    Done { .. } => 1,
    Failed { .. } => 0,
  }
  let bound_formula = think.formalise::<Float>(p, expr, { a: 2.0 })
  let bound = match bound_formula {
    Done { .. } => 1,
    Failed { .. } => 0,
  }
  var reassigned = think.formalise::<Float>(p, expr, { a: 3.0 })
  reassigned = think.formalise::<Float>(p, expr, { a: 4.0 })
  let chosen = match reassigned {
    Done { .. } => 1,
    Failed { .. } => 0,
  }
  (direct, bound, chosen)
}
";

    let checked = check(source);
    assert_eq!(
        checked.tables[0].exempt_choices,
        HashSet::from([
            last_key(source, "think.formalise::<Float>(p, expr, { a: 1.0 })"),
            last_key(source, "bound_formula"),
        ])
    );
}
