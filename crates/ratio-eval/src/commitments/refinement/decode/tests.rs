use super::super::{Evidence, Origin, Shape, Trust};
use super::*;

fn snapshot() -> Snapshot {
    Snapshot {
        fields: [
            (
                "count".into(),
                Field {
                    target: "count-entry".into(),
                    key: "count-key".into(),
                    epoch: 4,
                    shape: Shape::Integer,
                    value: Atom::Integer(3),
                },
            ),
            (
                "mode".into(),
                Field {
                    target: "mode-entry".into(),
                    key: "mode-key".into(),
                    epoch: 1,
                    shape: Shape::Choice(vec!["first".into(), "second".into()]),
                    value: Atom::Text("first".into()),
                },
            ),
        ]
        .into(),
        visible: [
            (
                "count-entry".into(),
                Evidence {
                    origin: Origin::Commitment {
                        key: "count-key".into(),
                        epoch: 4,
                    },
                    trust: Trust::Trusted,
                },
            ),
            (
                "mode-entry".into(),
                Evidence {
                    origin: Origin::Commitment {
                        key: "mode-key".into(),
                        epoch: 1,
                    },
                    trust: Trust::Trusted,
                },
            ),
            (
                "evidence".into(),
                Evidence {
                    origin: Origin::Tool { revision: 1 },
                    trust: Trust::RootAccepted,
                },
            ),
            (
                "other-evidence".into(),
                Evidence {
                    origin: Origin::Tool { revision: 1 },
                    trust: Trust::Trusted,
                },
            ),
        ]
        .into(),
    }
}

#[test]
fn keeps_host_values_and_wraps_supersession() {
    let snapshot = snapshot();
    let answer = snapshot
        .decode(
            r#"{"mode":{"basis":["other-evidence","evidence"],"supersede_value":"second"},"count":3}"#,
        )
        .unwrap();

    assert_eq!(answer["count"], Locked::Kept(Atom::Integer(3)));
    assert_eq!(
        answer["mode"],
        Locked::Superseded {
            value: Untrusted(Atom::Text("second".into())),
            basis: Untrusted(vec!["other-evidence".into(), "evidence".into()]),
        }
    );
    assert_eq!(snapshot.validate_answer(&answer), Ok(()));
}

#[test]
fn accepts_the_full_signed_integer_range() {
    let snapshot = snapshot();
    let answer = snapshot
        .decode(
            r#"{"mode":"first","count":{"supersede_value":-9223372036854775808,"basis":["evidence"]}}"#,
        )
        .unwrap();
    assert_eq!(
        answer["count"],
        Locked::Superseded {
            value: Untrusted(Atom::Integer(i64::MIN)),
            basis: Untrusted(vec!["evidence".into()]),
        }
    );
}

#[test]
fn refuses_shape_drift_and_invalid_field_sets() {
    let snapshot = snapshot();
    for reply in [
        "[]",
        r#"{"mode":"first"}"#,
        r#"{"mode":"first","extra":3}"#,
        r#"{"mode":"first","count":3,"extra":true}"#,
        r#"{"mode":"first","count":4}"#,
        r#"{"mode":"first","count":"3"}"#,
        r#"{"mode":"first","count":3.0}"#,
        r#"{"mode":"first","count":3e0}"#,
        r#"{"mode":"first","count":3,"c\u006funt":3}"#,
        r#"{"mode":"first","count":3} {}"#,
    ] {
        assert!(snapshot.decode(reply).is_err(), "{reply}");
    }
}

#[test]
fn refuses_invalid_supersession() {
    let snapshot = snapshot();
    for escape in [
        r#"{"supersede_value":4}"#,
        r#"{"basis":["evidence"]}"#,
        r#"{"supersede_value":4,"basis":["evidence"],"extra":true}"#,
        r#"{"supersede_value":4,"basis":["evidence"],"b\u0061sis":["evidence"]}"#,
        r#"{"supersede_value":3,"basis":["evidence"]}"#,
        r#"{"supersede_value":"4","basis":["evidence"]}"#,
        r#"{"supersede_value":9223372036854775808,"basis":["evidence"]}"#,
        r#"{"supersede_value":4,"basis":[]}"#,
        r#"{"supersede_value":4,"basis":[1]}"#,
        r#"{"supersede_value":4,"basis":["fabricated"]}"#,
        r#"{"supersede_value":4,"basis":["count-entry"]}"#,
        r#"{"supersede_value":4,"basis":["mode-entry"]}"#,
        r#"{"supersede_value":4,"basis":["evidence","evidence"]}"#,
    ] {
        let reply = format!(r#"{{"mode":"first","count":{escape}}}"#);
        assert!(snapshot.decode(&reply).is_err(), "{reply}");
    }
    assert!(
        snapshot
            .decode(r#"{"mode":{"supersede_value":"other","basis":["evidence"]},"count":3}"#)
            .is_err()
    );
}

#[test]
fn revalidates_values_and_citations_in_typed_answers() {
    let snapshot = snapshot();
    let mut answer = snapshot.decode(r#"{"mode":"first","count":3}"#).unwrap();

    for invalid in [
        Locked::Kept(Atom::Integer(4)),
        Locked::Superseded {
            value: Untrusted(Atom::Integer(4)),
            basis: Untrusted(vec!["mode-entry".into()]),
        },
        Locked::Superseded {
            value: Untrusted(Atom::Integer(3)),
            basis: Untrusted(vec!["evidence".into()]),
        },
    ] {
        answer.insert("count".into(), invalid);
        assert!(snapshot.validate_answer(&answer).is_err());
    }
}

#[test]
fn reply_limit_counts_all_bytes() {
    let snapshot = snapshot();
    let object = r#"{"mode":"first","count":3}"#;
    let mut reply = object.to_owned();
    reply.push_str(&" ".repeat(MAX_JSON_BYTES - object.len()));

    assert!(snapshot.decode(&reply).is_ok());
    reply.push(' ');
    assert!(snapshot.decode(&reply).is_err());
}
