use std::collections::BTreeMap;

use crate::commitments::{KeySet, refinement::Field};
use crate::labels::Labels;

use super::*;

fn spec(field: &str, key: &str, shape: Shape) -> FieldSpec {
    FieldSpec {
        field: field.into(),
        key: key.into(),
        shape,
    }
}

fn operation(builtin: &str, names: &[&str], args: Vec<Option<Value>>) -> Operation {
    Operation {
        family: OpFamily::Commitments,
        builtin: Arc::from(builtin),
        args: names
            .iter()
            .zip(args)
            .filter_map(|(name, value)| Some((Arc::from(*name), value?)))
            .collect(),
        rendered: Vec::new(),
        secret: false,
    }
}

fn begin(fields: &[FieldSpec]) -> Operation {
    operation(BEGIN, &["fields"], begin_args(fields))
}

fn commit(receipt: &str, answer: &Answer) -> Operation {
    operation(COMMIT, &["receipt", "answer"], commit_args(receipt, answer))
}

#[test]
fn begin_round_trips_canonical_fields_in_field_order() {
    let a = spec("a", "path:src/app.rs", Shape::Path);
    let b = spec("b", "key:second", Shape::Identifier);
    let c = spec(
        "c",
        "symbol:module::state",
        Shape::Choice(vec!["first".into(), "second".into()]),
    );
    let d = spec("d", "key:last", Shape::Integer);
    let op = begin(&[d.clone(), b.clone(), c.clone(), a.clone()]);
    assert_eq!(begin_fields(&op).unwrap(), vec![a, b, c, d]);
}

#[test]
fn nonpath_refinement_keys_must_fit_visible_evidence() {
    for prefix in ["key:", "symbol:"] {
        let at_limit = format!("{prefix}{}", "a".repeat(128 - prefix.len()));
        let over_limit = format!("{at_limit}a");
        let field = spec("mode", &at_limit, Shape::Integer);
        assert!(FieldSpec::check_key(&at_limit).is_ok());
        assert_eq!(
            begin_fields(&begin(std::slice::from_ref(&field))).unwrap(),
            vec![field]
        );
        assert!(FieldSpec::check_key(&over_limit).is_err());
        assert!(begin_fields(&begin(&[spec("mode", &over_limit, Shape::Integer)])).is_err());
    }
}

#[test]
fn canonical_path_keys_keep_the_path_evidence_limit() {
    for length in [129, 256] {
        let key = format!("path:src/{}", "a".repeat(length - "path:src/".len()));
        let field = spec("mode", &key, Shape::Integer);
        assert!(FieldSpec::check_key(&key).is_ok());
        assert_eq!(
            begin_fields(&begin(std::slice::from_ref(&field))).unwrap(),
            vec![field]
        );
    }
    let over_limit = format!("path:src/{}", "a".repeat(257 - "path:src/".len()));
    assert!(FieldSpec::check_key(&over_limit).is_err());
}

#[test]
fn begin_rejects_duplicate_targets_and_invalid_fields() {
    let good = spec("mode", "key:mode", Shape::Identifier);
    let invalid = [
        spec("another", "key:mode", Shape::Integer),
        spec("mode", "key:another", Shape::Integer),
        spec("bad.name", "key:another", Shape::Integer),
        spec("another", "key:MixedCase", Shape::Integer),
        spec("another", "journal-1", Shape::Integer),
        spec(
            "another",
            "key:another",
            Shape::Choice(vec!["same".into(), "same".into()]),
        ),
    ];
    for bad in invalid {
        assert!(begin_fields(&begin(&[good.clone(), bad])).is_err());
    }
    let mut op = begin(&[good]);
    op.args[0].1 = op.args[0].1.clone().with_labels(Labels::source(1));
    assert!(begin_fields(&op).is_err());
}

#[test]
fn commit_round_trips_mixed_branches_and_requires_replacement() {
    let kept = Locked::Kept(Atom::Integer(i64::MIN));
    let superseded = Locked::Superseded {
        value: Untrusted(Atom::Text("improved".into())),
        basis: Untrusted(vec!["tool-2".into(), "tool-1".into()]),
    };
    let answer = Answer::from([("old".into(), kept.clone()), ("updated".into(), superseded)]);
    assert_eq!(
        commit_answer(&commit("operation-1", &answer)).unwrap(),
        ("operation-1".into(), answer)
    );
    assert!(
        commit_answer(&commit(
            "operation-1",
            &Answer::from([("old".into(), kept)])
        ))
        .is_err()
    );
}

#[test]
fn commit_rejects_duplicate_citations_and_noncanonical_rows() {
    let row = |name, basis| {
        Value::list(vec![
            Value::text(name),
            Value::text("superseded"),
            Value::int(7),
            Value::list(basis).unwrap(),
        ])
        .unwrap()
    };
    let op = |rows| {
        operation(
            COMMIT,
            &["receipt", "answer"],
            vec![Some(Value::text("r1")), Some(Value::list(rows).unwrap())],
        )
    };
    let cite = || Value::text("tool-1");
    assert!(commit_answer(&op(vec![row("a", vec![cite(), cite()])])).is_err());
    assert!(commit_answer(&op(vec![row("a", vec![])])).is_err());
    assert!(commit_answer(&op(vec![row("b", vec![cite()]), row("a", vec![cite()])])).is_err());
    assert!(commit_answer(&op(vec![row("a", vec![cite()]), row("a", vec![cite()])])).is_err());
}

#[test]
fn receipt_requires_bounded_plain_text() {
    let valid = Value::text(&"a".repeat(128));
    assert_eq!(receipt_token(&valid).unwrap().len(), 128);
    for invalid in [
        Value::text(""),
        Value::text(&"a".repeat(129)),
        Value::text("embedded\u{0085}control"),
        Value::int(1),
        Value::text("secret").with_labels(Labels::source(1)),
    ] {
        assert!(receipt_token(&invalid).is_err());
    }
}

#[test]
fn verified_begin_matches_field_key_and_shape() {
    let op = begin(&[spec("mode", "key:mode", Shape::Integer)]);
    let receipt = Value::text("r1");
    let snapshot = Snapshot {
        fields: BTreeMap::from([(
            "mode".into(),
            Field {
                target: "entry-7".into(),
                key: "key:mode".into(),
                epoch: 0,
                shape: Shape::Integer,
                value: Atom::Integer(1),
            },
        )]),
        visible: BTreeMap::new(),
    };
    let original = Arc::new(snapshot.clone());
    let verified = verified(&op, &receipt, Arc::clone(&original)).unwrap();
    assert_eq!(verified.receipt, "r1");
    assert!(Arc::ptr_eq(&verified.snapshot, &original));

    for other in [
        spec("mode", "key:other", Shape::Integer),
        spec("mode", "key:mode", Shape::Path),
        spec("name", "key:mode", Shape::Integer),
    ] {
        assert!(super::verified(&begin(&[other]), &receipt, Arc::clone(&original)).is_err());
    }
}

#[test]
fn begin_requires_both_capabilities_for_the_exact_key() {
    let op = begin(&[spec("mode", "key:mode", Shape::Integer)]);
    let key = KeySet::of([Arc::from("key:mode")]);
    let other = KeySet::of([Arc::from("key:other")]);
    let caps = CommitmentCaps {
        reads: key.clone(),
        writes: key.clone(),
    };
    assert!(check_caps(&op, &caps).is_ok());
    assert!(
        check_caps(
            &op,
            &CommitmentCaps {
                reads: other.clone(),
                writes: key.clone(),
            },
        )
        .is_err()
    );
    assert!(
        check_caps(
            &op,
            &CommitmentCaps {
                reads: key,
                writes: other,
            },
        )
        .is_err()
    );
}
