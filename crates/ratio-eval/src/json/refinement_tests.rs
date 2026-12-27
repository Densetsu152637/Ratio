use super::{MAX_REFINEMENT_JSON_BYTES, parse_refinement};
use crate::labels::Labels;
use crate::value::{Fault, Json, Repr, Value};

fn node(value: &Value) -> &Json {
    let Repr::Json(data) = &value.repr else {
        panic!("expected JSON");
    };
    &data.node
}

#[test]
fn escaped_duplicate_keys_are_refused_in_nested_objects() {
    let text = r#"{"items":[{"owner":1,"\u006fwner":2}]}"#;
    assert!(matches!(
        parse_refinement(text),
        Err(Fault::Invalid(message)) if message.ends_with("a repeated object key")
    ));

    let text = r#"{"items":[{"owner":1},{"\u006fwner":2}]}"#;
    assert!(parse_refinement(text).is_ok());
}

#[test]
fn ordinary_parse_keeps_last_value_in_original_position() {
    let text = r#"{"owner":1,"other":3,"\u006fwner":2}"#;
    let value = Value::json_from_str(text, Labels::NONE).expect("ordinary JSON");
    let Json::Object(entries) = node(&value) else {
        panic!("expected an object");
    };
    let [(first, first_value), (second, second_value)] = entries.as_ref() else {
        panic!("expected two keys");
    };
    assert_eq!(first.as_text(), Some("owner"));
    assert!(matches!(node(first_value), Json::Int(2)));
    assert_eq!(second.as_text(), Some("other"));
    assert!(matches!(node(second_value), Json::Int(3)));
}

#[test]
fn refinement_numbers_must_be_i64_integer_tokens() {
    for number in [i64::MIN, 0, i64::MAX] {
        let value = parse_refinement(&number.to_string()).expect("an in-range integer");
        assert!(matches!(node(&value), Json::Int(parsed) if *parsed == number));
        assert!(value.labels().is_empty());
    }
    for text in ["9223372036854775808", "-9223372036854775809", "1.0", "1e0"] {
        assert!(matches!(
            parse_refinement(text),
            Err(Fault::Invalid(message)) if message.ends_with("expected a signed 64-bit integer")
        ));
        let legacy = Value::json_from_str(text, Labels::NONE).expect("an ordinary JSON number");
        assert!(matches!(node(&legacy), Json::Float(_)));
    }
    for text in ["01", "-01", "1.", "1e+", "+1"] {
        assert!(matches!(parse_refinement(text), Err(Fault::Invalid(_))));
    }
}

#[test]
fn refinement_text_is_bounded_before_parsing() {
    let mut text = " ".repeat(MAX_REFINEMENT_JSON_BYTES - 4);
    text.push_str("null");
    assert!(parse_refinement(&text).is_ok());

    text.push(' ');
    assert!(matches!(
        parse_refinement(&text),
        Err(Fault::TooLarge("refinement JSON text"))
    ));
}
