//! `Value::json_members`: the members of a JSON object, as the built-in canary reads a call's
//! arguments.

use ratio_eval::{Labels, Value};

fn json(text: &str) -> Value {
    Value::json_from_str(text, Labels::NONE).expect("valid JSON")
}

#[test]
fn members_keep_document_order_with_duplicate_and_escaped_keys() {
    let value = json(r#"{"path":"a","pa\u0074h":"b","q\"k":1,"n":null}"#);
    assert_eq!(
        value.json_members(),
        Some(vec![
            ("path", Some("a")),
            ("path", Some("b")),
            ("q\"k", None),
            ("n", None),
        ])
    );
}

#[test]
fn only_an_object_has_members() {
    assert_eq!(json("{}").json_members(), Some(Vec::new()));
    for text in ["[1]", "\"a\"", "3", "null", "true"] {
        assert_eq!(json(text).json_members(), None, "{text}");
    }
    assert_eq!(Value::text("{}").json_members(), None);
}
