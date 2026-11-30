//! `Value::json_from_str`: a host builds a `Json` value by `json.parse`'s rules and limits,
//! with the secrecy labels it gives, and a program reads it as any `Json` (untrusted).

mod support;

use ratio_eval::{Fault, Labels, MAX_JSON_DEPTH, MAX_STR_BYTES, Outcome, Value};

const READ: &str = r#"
type Task = { name: Str, tries: Int, weight: Float, tags: [Str], done: Bool, note: Str? }

fn whole(j: Json) -> Untrusted<Str> { json.stringify(j) }

fn decoded(j: Json) -> Untrusted<Task> { json.decode::<Task>(j) }

fn first_tag(j: Json) -> Json? { json.get(j, "/tags/0") }
"#;

const TASK: &str =
    r#"{"name":"fix","tries":3,"weight":0.5,"tags":["a","b"],"done":false,"note":null}"#;

#[test]
fn a_host_built_json_value_reads_as_json_parse_would() {
    let p = support::prepared(READ);
    let j = Value::json_from_str(TASK, Labels::NONE).expect("valid JSON");
    let text = support::value(&p, "whole", vec![j.clone()]);
    assert_eq!(text.as_text(), Some(TASK));
    let task = support::value(&p, "decoded", vec![j]);
    assert_eq!(
        ratio_eval::to_json_text(&p, &task),
        r#"{"done":false,"name":"fix","note":null,"tags":["a","b"],"tries":3,"weight":0.5}"#
    );
}

#[test]
fn every_part_carries_the_labels_the_host_gives() {
    let p = support::prepared(READ);
    let secret = Labels::source(0);
    let j = Value::json_from_str(TASK, secret).expect("valid JSON");
    assert!(j.labels().contains(secret));
    let tag = support::value(&p, "first_tag", vec![j]);
    assert!(tag.labels().contains(secret), "a child keeps the labels");
    let plain = Value::json_from_str(TASK, Labels::NONE).expect("valid JSON");
    let tag = support::value(&p, "first_tag", vec![plain]);
    assert!(tag.labels().is_empty());
}

fn invalid(text: &str) -> String {
    match Value::json_from_str(text, Labels::NONE) {
        Err(Fault::Invalid(m)) => m,
        other => panic!(
            "`{}` was not refused as invalid: {other:?}",
            &text[..text.len().min(40)]
        ),
    }
}

#[test]
fn it_keeps_json_parses_limits() {
    // Nesting: the limit itself is read; one more is refused.
    let deep = |n: usize| format!("{}{}", "[".repeat(n), "]".repeat(n));
    assert!(Value::json_from_str(&deep(MAX_JSON_DEPTH), Labels::NONE).is_ok());
    assert!(invalid(&deep(MAX_JSON_DEPTH + 1)).contains("invalid JSON"));
    // Numbers: integers that fit stay integers, others are finite floats, overflow refused.
    let p = support::prepared(READ);
    let n = Value::json_from_str(
        "[9223372036854775807, 9223372036854775808, 1e3]",
        Labels::NONE,
    )
    .expect("numbers");
    let text = support::value(&p, "whole", vec![n]);
    assert_eq!(
        text.as_text(),
        Some("[9223372036854775807,9.223372036854776e18,1000.0]")
    );
    assert!(invalid("1e999").contains("out of range"));
    assert!(invalid("01").contains("malformed number"));
    // One value, and only JSON.
    assert!(invalid("{} {}").contains("text after the JSON value"));
    assert!(
        invalid("{'a': 1}").contains("1:2"),
        "the error names the line and column"
    );
    assert!(invalid("").contains("expected a value"));
    // Size: text longer than any string is refused before it is read.
    let long = format!("\"{}\"", "x".repeat(MAX_STR_BYTES));
    assert!(matches!(
        Value::json_from_str(&long, Labels::NONE),
        Err(Fault::TooLarge(_))
    ));
}

#[test]
fn a_program_given_host_json_still_decodes_it_as_untrusted() {
    // `json.decode` of a host-built value is `Untrusted<T>`: the checker refuses using it as
    // trusted text, whatever built it.
    let loaded = support::load_files(&[(
        "main.ratio",
        "fn trusted(j: Json) -> Str { json.decode::<Str>(j) }\n",
    )]);
    assert!(loaded.is_clean());
    let checked = ratio_check::check(&loaded);
    assert!(
        !checked.is_clean(),
        "an untrusted decode is not trusted text"
    );
    // A value that does not fit the type is a schema mismatch, as for any JSON.
    let p = support::prepared(READ);
    let j = Value::json_from_str(r#"{"name":1}"#, Labels::NONE).expect("valid JSON");
    match support::run(&p, "decoded", vec![j]).outcome {
        Outcome::Raised(e) => assert_eq!(e.kind(&p), "SchemaMismatch"),
        Outcome::Returned(_) => panic!("decoded a mismatch"),
    }
}
