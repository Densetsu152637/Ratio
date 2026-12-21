use super::super::{Atom, Evidence, Field, Origin, Shape, Snapshot, Trust, Visible};
use super::{MAX_JSON_BYTES, TOO_LARGE};

const INTEGER_SCHEMA: &str = concat!(
    r#"{"anyOf":[{"const":-12},{"type":"object","properties":{"supersede_value":{"type":"integer"},"#,
    r#""basis":{"type":"array","minItems":1,"items":{"enum":["a","z"]}}},"#,
    r#""required":["supersede_value","basis"],"additionalProperties":false}]}"#,
);

fn field(name: &str, shape: Shape, value: Atom) -> Field {
    Field {
        target: format!("target_{name}"),
        key: format!("key:{name}"),
        epoch: 1,
        shape,
        value,
    }
}

fn tool_evidence() -> Evidence {
    Evidence {
        origin: Origin::Tool { revision: 1 },
        trust: Trust::Trusted,
    }
}

#[test]
fn field_schema_inlines_the_two_branches_and_filters_citations() {
    let snapshot = Snapshot {
        fields: [(
            "count".to_owned(),
            field("count", Shape::Integer, Atom::Integer(-12)),
        )]
        .into(),
        visible: [
            ("z".to_owned(), tool_evidence()),
            (
                "target_count".to_owned(),
                Evidence {
                    origin: Origin::Commitment {
                        key: "key:count".to_owned(),
                        epoch: 1,
                    },
                    trust: Trust::Trusted,
                },
            ),
            ("a".to_owned(), tool_evidence()),
        ]
        .into(),
    };

    assert_eq!(snapshot.field_schema("count").unwrap(), INTEGER_SCHEMA);
    assert_eq!(
        snapshot.field_schema("unknown").unwrap_err(),
        "unknown refinement field"
    );
}

#[test]
fn object_schema_closes_the_object_and_requires_each_field() {
    let snapshot = Snapshot {
        fields: [
            (
                "z".to_owned(),
                field("z", Shape::Integer, Atom::Integer(-12)),
            ),
            (
                "a".to_owned(),
                field("a", Shape::Integer, Atom::Integer(-12)),
            ),
        ]
        .into(),
        visible: [
            ("z".to_owned(), tool_evidence()),
            ("a".to_owned(), tool_evidence()),
        ]
        .into(),
    };

    assert_eq!(
        snapshot.object_schema().unwrap(),
        format!(
            concat!(
                r#"{{"type":"object","properties":{{"a":{INTEGER_SCHEMA},"z":{INTEGER_SCHEMA}}},"#,
                r#""required":["a","z"],"additionalProperties":false}}"#,
            ),
            INTEGER_SCHEMA = INTEGER_SCHEMA,
        ),
    );
}

#[test]
fn schema_escapes_values_and_ids_losslessly() {
    let choice = "a\"\\\n\u{1}界".to_owned();
    let snapshot = Snapshot {
        fields: [(
            "decision".to_owned(),
            field(
                "decision",
                Shape::Choice(vec![choice.clone(), "other".to_owned()]),
                Atom::Text(choice),
            ),
        )]
        .into(),
        visible: [("b\"\\界".to_owned(), tool_evidence())].into(),
    };

    assert_eq!(
        snapshot.field_schema("decision").unwrap(),
        concat!(
            r#"{"anyOf":[{"const":"a\"\\\n\u0001界"},{"type":"object","properties":{"#,
            r#""supersede_value":{"type":"string","enum":["a\"\\\n\u0001界","other"]},"#,
            r#""basis":{"type":"array","minItems":1,"items":{"enum":["b\"\\界"]}}},"#,
            r#""required":["supersede_value","basis"],"additionalProperties":false}]}"#,
        ),
    );
}

#[test]
fn identifier_and_path_schemas_use_distinct_string_constraints() {
    let snapshot = Snapshot {
        fields: [
            (
                "identifier".to_owned(),
                field(
                    "identifier",
                    Shape::Identifier,
                    Atom::Text("src".to_owned()),
                ),
            ),
            (
                "path".to_owned(),
                field("path", Shape::Path, Atom::Text("src/main.rs".to_owned())),
            ),
        ]
        .into(),
        visible: [("evidence".to_owned(), tool_evidence())].into(),
    };

    assert!(snapshot.field_schema("identifier").unwrap().contains(
        r#""supersede_value":{"type":"string","pattern":"^[A-Za-z_][A-Za-z0-9_]{0,127}$"}"#
    ));
    assert!(snapshot.field_schema("path").unwrap().contains(concat!(
        r#""supersede_value":{"type":"string","minLength":1,"maxLength":4096,"#,
        r#""pattern":"^[^/\\\\:]+(/[^/\\\\:]+)*$"}"#,
    )));
}

#[test]
fn object_schema_rejects_escaped_output_above_the_byte_limit() {
    let visible: Visible = (0..256)
        .map(|index| (format!("{index:03}{}", "\\".repeat(125)), tool_evidence()))
        .collect();
    let mut snapshot = Snapshot {
        fields: (0..15)
            .map(|index| {
                let name = format!("field{index}");
                let field = field(&name, Shape::Integer, Atom::Integer(0));
                (name, field)
            })
            .collect(),
        visible,
    };

    assert!(snapshot.object_schema().unwrap().len() <= MAX_JSON_BYTES);
    snapshot.fields.insert(
        "field15".to_owned(),
        field("field15", Shape::Integer, Atom::Integer(0)),
    );
    assert_eq!(snapshot.object_schema().unwrap_err(), TOO_LARGE);
}
