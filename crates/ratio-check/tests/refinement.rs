//! Behavioural coverage for R-HL/S9 constrained generation.
use ratio_check::{Checked, Code};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn check(source: &str) -> Checked {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, source.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    assert!(
        loaded.is_clean(),
        "source should load: {:?}, syntax: {:?}",
        loaded.diagnostics,
        loaded
            .modules
            .iter()
            .flat_map(|module| &module.syntax)
            .collect::<Vec<_>>()
    );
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

fn assert_codes(source: &str, expected: &[Code]) {
    let checked = check(source);
    let actual: Vec<_> = checked
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.code)
        .collect();
    assert_eq!(
        actual, expected,
        "unexpected diagnostics: {:?}",
        checked.diagnostics
    );
}

const VALID: &str = r#"
enum Mode { Fast, Careful }
type Reply = { mode: Mode, count: Int, note: Str, path: Str, private: Secret<Int> }
fn direct(p: Prompt) -> {
  mode: Locked<Mode>, count: Locked<Int>, note: Untrusted<Str>,
  path: Locked<Str>, private: Secret<Untrusted<Int>>
} {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } },
    path: RefineTarget.Path { target: KeyTarget.Key { name: "path" } }
  })
}
fn piped(p: Prompt) -> {
  mode: Locked<Mode>, count: Untrusted<Int>, note: Untrusted<Str>,
  path: Untrusted<Str>, private: Secret<Untrusted<Int>>
} {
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
fn refinement_limits_selected_fields_to_thirty_two() {
    let fields: Vec<_> = (0..33).map(|index| format!("field_{index}")).collect();
    let source = |selected: usize| {
        let record = fields
            .iter()
            .map(|field| format!("{field}: Int"))
            .collect::<Vec<_>>()
            .join(", ");
        let selectors = fields[..selected]
            .iter()
            .map(|field| {
                format!(
                    "{field}: RefineTarget.Decision {{ \
                     target: KeyTarget.Key {{ name: \"{field}\" }} }}"
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "type Reply = {{ {record} }}\nfn f(p: Prompt) -> () {{\n\
             let ignored = model.generate_as::<Reply>(p, refine: {{ {selectors} }})\n}}"
        )
    };

    assert_clean(&source(32));
    assert_codes(&source(33), &[Code::Arguments]);
}

#[test]
fn refinement_limits_selected_field_labels_to_128_bytes() {
    let source = |field: &str| {
        format!(
            r#"
type Reply = {{ {field}: Int }}
fn f(p: Prompt) -> () {{
  let ignored = model.generate_as::<Reply>(p, refine: {{
    {field}: RefineTarget.Decision {{ target: KeyTarget.Key {{ name: "count" }} }}
  }})
}}
"#
        )
    };

    assert_clean(&source(&"a".repeat(128)));
    assert_codes(&source(&"a".repeat(129)), &[Code::Arguments]);
}

fn decision_enum_source(variants: &str) -> String {
    format!(
        r#"
enum Mode {{ {variants} }}
type Reply = {{ mode: Mode }}
fn f(p: Prompt) -> () {{
  let ignored = model.generate_as::<Reply>(p, refine: {{
    mode: RefineTarget.Decision {{ target: KeyTarget.Key {{ name: "mode" }} }}
  }})
}}
"#
    )
}

#[test]
fn refinement_limits_decision_enum_to_sixty_four_choices() {
    let variants: Vec<_> = (0..65).map(|index| format!("Choice{index}")).collect();

    assert_clean(&decision_enum_source(&variants[..64].join(", ")));
    assert_codes(
        &decision_enum_source(&variants.join(", ")),
        &[Code::Mismatch],
    );
}

#[test]
fn refinement_checks_the_serialized_enum_tags() {
    // Converting the variant to snake_case adds one byte.
    let valid = format!("{}Path, Other", "a".repeat(123));
    let too_long = format!("{}Path, Other", "a".repeat(124));

    assert_clean(&decision_enum_source(&valid));
    assert_codes(&decision_enum_source(&too_long), &[Code::Mismatch]);
    assert_codes(
        &decision_enum_source("FastPath, Fast_Path"),
        &[Code::Mismatch],
    );
}

#[test]
fn unselected_fields_remain_untrusted_and_keep_secret_labels() {
    assert_codes(
        r#"
type Reply = { mode: Int, note: Str, private: Secret<Str> }
fn f(p: Prompt) -> Str {
  let result = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
  result.note
}
"#,
        &[Code::Untrusted],
    );
}

#[test]
fn selected_fields_must_be_supported_required_top_level_nonsecret_values() {
    assert_codes(
        r#"
type Reply = { mode: Str, optional?: Int, nested: { mode: Int }, secret: Secret<Int> }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Mismatch],
    );
    assert_codes(
        r#"
enum Single { Only }
type Reply = { one: Single, many: [Int], value: Int? }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    one: RefineTarget.Decision { target: KeyTarget.Key { name: "one" } }
  })
}
"#,
        &[Code::Mismatch],
    );
    assert_codes(
        r#"
type Reply = { secret: Secret<Int> }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    secret: RefineTarget.Decision { target: KeyTarget.Key { name: "secret" } }
  })
}
"#,
        &[Code::Secret],
    );
    assert_codes(
        r#"
type Reply = { mode: Int, path: Int }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    path: RefineTarget.Path { target: KeyTarget.Key { name: "path" } }
  })
}
"#,
        &[Code::Mismatch],
    );
}

#[test]
fn selectors_must_be_genuine_explicit_literal_targets() {
    assert_codes(
        r"
type Reply = { mode: Int }
fn f(p: Prompt, key: Str) -> { mode: Locked<Int> } {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: key } }
  })
}
",
        &[Code::Arguments],
    );
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> () {
  let selector = RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  let ignored = model.generate_as::<Reply>(p, refine: { mode: selector })
}
"#,
        &[Code::Arguments],
    );
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "" } }
  })
}
"#,
        &[Code::Arguments],
    );
}

#[test]
fn computed_repeated_and_duplicate_selectors_are_refused() {
    assert_codes(
        r"
type Reply = { mode: Int }
fn f(p: Prompt, fields: Map<Str, RefineTarget>) -> { mode: Locked<Int> } {
  model.generate_as::<Reply>(p, refine: fields)
}
",
        &[Code::Arguments],
    );
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    mode: RefineTarget.Path { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Arguments],
    );
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  }, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Arguments],
    );
}

#[test]
fn distinct_fields_cannot_share_a_key_target() {
    assert_codes(
        r#"
type Reply = { mode: Int, path: Str }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } },
    path: RefineTarget.Path { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Arguments],
    );
}

#[test]
fn forged_selector_is_refused_with_arguments_diagnostic() {
    assert_codes(
        r#"
enum Forged { Decision { target: KeyTarget } }
type Reply = { mode: Int }
fn f(p: Prompt) -> { mode: Locked<Int> } {
  model.generate_as::<Reply>(p, refine: {
    mode: Forged.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Arguments],
    );
}

#[test]
fn selector_spreads_are_refused_with_arguments_diagnostic() {
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> { mode: Locked<Int> } {
  let choices = { mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } } }
  model.generate_as::<Reply>(p, refine: { ..choices })
}
"#,
        &[Code::Arguments],
    );
}

#[test]
fn positional_third_argument_is_refused_with_arguments_diagnostic() {
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> Untrusted<Reply> {
  model.generate_as::<Reply>(p, {}, {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Arguments],
    );
}

#[test]
fn constrained_generation_is_refused_in_lite_with_dialect_diagnostic() {
    assert_codes(
        r#"
meta { name: "lite-refine", version: "1.0.0", description: "refinement", dialect: lite }
type Reply = { mode: Int }
fn f(p: Prompt) -> { mode: Locked<Int> } {
  model.generate_as::<Reply>(p, refine: {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::Dialect],
    );
}

#[test]
fn quote_results_and_hidden_refined_builtin_are_refused() {
    assert_codes(
        r#"
type Reply = { quote: Quote }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p, refine: {
    quote: RefineTarget.Identifier { target: KeyTarget.Key { name: "quote" } }
  })
}
"#,
        &[Code::QuoteNoEvidence],
    );
    assert_codes(
        r#"
type Reply = { mode: Int }
fn f(p: Prompt) -> () {
  let ignored = model.generate_refined::<Reply>(p, {}, {
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#,
        &[Code::InternalBuiltin],
    );
}

#[test]
fn locked_types_cannot_cross_tool_argument_boundaries() {
    assert_codes(
        r"
pub tool send_locked(value: Locked<Int>) -> () {}
",
        &[Code::ToolDecl],
    );
}

#[test]
fn locked_cannot_be_reintroduced_through_model_or_json_decoding() {
    for source in [
        r"
type Reply = { value: Locked<Int> }
fn f(p: Prompt) -> () {
  let ignored = model.generate_as::<Reply>(p)
}
",
        r"
fn f(j: Json) -> () {
  let ignored = json.decode::<Locked<Int>>(j)
}
",
    ] {
        assert_codes(source, &[Code::NotSchemaable]);
    }
}

#[test]
fn ordinary_generation_keeps_its_existing_untrusted_result() {
    assert_clean(
        r"
type Reply = { mode: Int, note: Str }
fn ordinary(p: Prompt) -> Untrusted<Reply> {
  model.generate_as::<Reply>(p)
}
",
    );
}
