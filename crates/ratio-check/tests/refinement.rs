//! Behavioural coverage for R-HL/S9 constrained generation.
use ratio_check::{Checked, Code};
use ratio_names::{
    Loaded, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

fn check(source: &str) -> Checked {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "source should load: {:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.internal_errors().is_empty(),
        "checker internal errors: {:?}",
        checked.internal_errors()
    );
    checked
}

fn assert_clean(source: &str) {
    let checked = check(source);
    assert!(
        checked.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        checked.diagnostics
    );
}

fn assert_refused(source: &str) {
    let checked = check(source);
    assert!(
        !checked.diagnostics.is_empty(),
        "invalid constrained-generation program was silently accepted"
    );
}

const VALID: &str = r#"
enum Mode { Fast, Careful }
type Reply = { mode: Mode, count: Int, note: Str, path: Str, private: Secret<Int> }
fn direct(p: Prompt) -> { mode: Locked<Mode>, count: Locked<Int>, note: Untrusted<Str>, path: Locked<Str>, private: Secret<Untrusted<Int>> } {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } },
    path: RefineTarget.Path { target: KeyTarget.Key { name: "path" } }
  })
}
fn piped(p: Prompt) -> { mode: Locked<Mode>, count: Untrusted<Int>, note: Untrusted<Str>, path: Untrusted<Str>, private: Secret<Untrusted<Int>> } {
  p |> model.generate_as::<Reply>(refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#;

#[test]
fn direct_and_piped_calls_accept_mixed_records_and_preserve_unselected_fields() {
    assert_clean(VALID);
}

#[test]
fn unselected_fields_remain_untrusted_and_keep_secret_labels() {
    assert_refused(
        r#"
type Reply = { mode: Int, note: Str, private: Secret<Str> }
fn f(p: Prompt) -> Str {
  let result = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
  result.note
}
"#,
    );
}
#[test]
fn selected_fields_must_be_supported_required_top_level_nonsecret_values() {
    assert_refused(
        r#"
type Reply = { mode: Str, optional?: Int, nested: { mode: Int }, secret: Secret<Int> }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
    );
    assert_refused(
        r#"
enum Single { Only }
type Reply = { one: Single, many: [Int], value: Int? }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    one: RefineTarget.Decision { target: KeyTarget.Key { name: "one" } }
  })
}
"#,
    );
    assert_refused(
        r#"
type Reply = { secret: Secret<Int> }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    secret: RefineTarget.Decision { target: KeyTarget.Key { name: "secret" } }
  })
}
"#,
    );    assert_refused(
        r#"
type Reply = { mode: Int, path: Int }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    path: RefineTarget.Path { target: KeyTarget.Key { name: "path" } }
  })
}
"#,
    );
}

#[test]
fn selectors_must_be_genuine_explicit_literal_targets() {
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt, key: Str) -> Locked<Reply> {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: key } }
  })
}
"#,
    );
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) {
  let selector = RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  model.generate_as::<Reply>(p, refine: { mode: selector })
}
"#,
    );
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "" } }
  })
}
"#,
    );
}

#[test]
fn computed_spread_forged_repeated_and_duplicate_selectors_are_refused() {
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt, fields: Map<Str, RefineTarget>) -> Locked<Reply> {
  model.generate_as::<Reply>(p, refine: fields)
}
"#,
    );
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    mode: RefineTarget.Path { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
    );
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  }, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
    );
}

#[test]
fn quote_results_and_hidden_refined_builtin_are_refused() {
    assert_eq!(
        check(
            r#"
type Reply = { quote: Quote }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p, refine: {
    quote: RefineTarget.Identifier { target: KeyTarget.Key { name: "quote" } }
  })
}
"#
        )
        .diagnostics
        .iter()
        .map(|d| d.code)
        .collect::<Vec<Code>>(),
        vec![Code::QuoteNoEvidence]
    );
    assert_refused(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) {
  model.generate_refined::<Reply>(p, {}, {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
    );
}

#[test]
fn locked_types_cannot_cross_tool_argument_boundaries() {
    assert_refused(
        r#"
pub tool send_locked(value: Locked<Int>) -> () {}
"#,
    );
}

#[test]
fn locked_cannot_be_reintroduced_through_model_or_json_decoding() {
    for source in [
        r#"
type Reply = { value: Locked<Int> }
fn f(p: Prompt) {
  model.generate_as::<Reply>(p)
}
"#,
        r#"
fn f(j: Json) {
  json.decode::<Locked<Int>>(j)
}
"#,
    ] {
        let checked = check(source);
        assert!(
            checked.diagnostics.iter().any(|d| d.code == Code::NotSchemaable),
            "expected NotSchemaable, got {:?}",
            checked.diagnostics
        );
    }
}
#[test]
fn ordinary_generation_keeps_its_existing_untrusted_result() {
    assert_clean(
        r#"
type Reply = { mode: Int, note: Str }
fn ordinary(p: Prompt) -> Untrusted<Reply> {
  model.generate_as::<Reply>(p)
}
"#,
    );
}
