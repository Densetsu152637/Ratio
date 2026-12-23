use std::collections::BTreeMap;

use crate::commitments::refinement::{Atom, Evidence, Field, Origin, Shape, Snapshot, Trust};

fn integer_field(target: &str, key: &str) -> Field {
    Field {
        target: target.into(),
        key: key.into(),
        epoch: 3,
        shape: Shape::Integer,
        value: Atom::Integer(-2),
    }
}

fn tool(revision: u64) -> Evidence {
    Evidence {
        origin: Origin::Tool { revision },
        trust: Trust::Trusted,
    }
}

fn snapshot() -> Snapshot {
    Snapshot {
        fields: BTreeMap::from([("x".into(), integer_field("entry", "key"))]),
        visible: BTreeMap::from([
            (
                "entry".into(),
                Evidence {
                    origin: Origin::Commitment {
                        key: "key".into(),
                        epoch: 3,
                    },
                    trust: Trust::RootAccepted,
                },
            ),
            ("\u{e9}".into(), tool(9)),
        ]),
    }
}

#[test]
fn version_one_request_bytes() {
    let expected = b"ratio:commitment-refinement-request\0\x01\
        \x00\x00\x00\x00\x00\x00\x00\x01\
        \x00\x00\x00\x00\x00\x00\x00\x01x\
        \x00\x00\x00\x00\x00\x00\x00\x05entry\
        \x00\x00\x00\x00\x00\x00\x00\x03key\
        \x00\x00\x00\x00\x00\x00\x00\x03\x00\x00\xff\xff\xff\xff\xff\xff\xff\xfe\
        \x00\x00\x00\x00\x00\x00\x00\x02\
        \x00\x00\x00\x00\x00\x00\x00\x05entry\x00\
        \x00\x00\x00\x00\x00\x00\x00\x03key\
        \x00\x00\x00\x00\x00\x00\x00\x03\x01\
        \x00\x00\x00\x00\x00\x00\x00\x02\xc3\xa9\x01\
        \x00\x00\x00\x00\x00\x00\x00\x09\x00";
    assert_eq!(snapshot().request_digest(), ratio_check::sha256(expected));
}

#[test]
fn changing_lock_identity_or_value_changes_digest() {
    let original = snapshot();
    let edits: [fn(&mut Field); 4] = [
        |field| field.target = "other".into(),
        |field| field.key = "other".into(),
        |field| field.epoch += 1,
        |field| field.value = Atom::Integer(-3),
    ];
    for edit in edits {
        let mut changed = original.clone();
        edit(changed.fields.get_mut("x").unwrap());
        assert_ne!(original.request_digest(), changed.request_digest());
    }
}

#[test]
fn changing_choice_order_changes_digest() {
    let mut original = snapshot();
    let field = original.fields.get_mut("x").unwrap();
    field.shape = Shape::Choice(vec!["a".into(), "b".into()]);
    field.value = Atom::Text("a".into());

    let mut changed = original.clone();
    changed.fields.get_mut("x").unwrap().shape = Shape::Choice(vec!["b".into(), "a".into()]);
    assert_ne!(original.request_digest(), changed.request_digest());
}

#[test]
fn changing_evidence_id_revision_or_trust_changes_digest() {
    let original = snapshot();

    let mut renamed = original.clone();
    let evidence = renamed.visible.remove("\u{e9}").unwrap();
    renamed.visible.insert("other".into(), evidence);
    assert_ne!(original.request_digest(), renamed.request_digest());

    let mut revised = original.clone();
    revised.visible.insert("\u{e9}".into(), tool(10));
    assert_ne!(original.request_digest(), revised.request_digest());

    let mut accepted = original.clone();
    accepted.visible.get_mut("entry").unwrap().trust = Trust::Trusted;
    assert_ne!(original.request_digest(), accepted.request_digest());
}

#[test]
fn map_insertion_order_does_not_change_digest() {
    let mut original = snapshot();
    original
        .fields
        .insert("y".into(), integer_field("other", "second"));

    let reordered = Snapshot {
        fields: original.fields.clone().into_iter().rev().collect(),
        visible: original.visible.clone().into_iter().rev().collect(),
    };
    assert_eq!(original.request_digest(), reordered.request_digest());
}
