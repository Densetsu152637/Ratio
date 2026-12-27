use super::{
    Atom, Binding, Evidence, Field, Origin, Shape, Snapshot, Trust, Visible, accepts,
    validate_inputs,
};
use crate::commitments::{TargetKind, derive_key};

fn binding() -> Binding {
    Binding {
        field: "slot".to_owned(),
        target: "entry-0".to_owned(),
        shape: Shape::Integer,
        value: Atom::Integer(i64::MIN),
        tool_argument: false,
        public: true,
    }
}

fn tool_evidence() -> Evidence {
    Evidence {
        origin: Origin::Tool { revision: 0 },
        trust: Trust::Trusted,
    }
}

fn commitment_evidence(key: &str) -> Evidence {
    Evidence {
        origin: Origin::Commitment {
            key: key.to_owned(),
            epoch: 1,
        },
        trust: Trust::RootAccepted,
    }
}

fn visible_tool() -> Visible {
    Visible::from([("tool-0".to_owned(), tool_evidence())])
}

#[test]
fn rejects_hidden_tool_and_duplicate_bindings() {
    let trusted = visible_tool();
    let original = binding();
    assert!(validate_inputs(std::slice::from_ref(&original), &trusted).is_ok());
    for disallowed in [
        Binding {
            public: false,
            ..original.clone()
        },
        Binding {
            tool_argument: true,
            ..original.clone()
        },
        Binding {
            field: "bad.field".to_owned(),
            ..original.clone()
        },
        Binding {
            target: "\n".to_owned(),
            ..original.clone()
        },
    ] {
        assert!(validate_inputs(&[disallowed], &trusted).is_err());
    }
    let same_target = Binding {
        field: "different_slot".to_owned(),
        ..original.clone()
    };
    let same_field = Binding {
        target: "entry-1".to_owned(),
        ..original.clone()
    };
    assert!(validate_inputs(&[original.clone(), same_target], &trusted).is_err());
    assert!(validate_inputs(&[original, same_field], &trusted).is_err());
}

#[test]
fn validates_independent_scalar_shapes() {
    for (shape, value) in [
        (Shape::Integer, Atom::Integer(i64::MAX)),
        (Shape::Identifier, Atom::Text("_field42".to_owned())),
        (Shape::Identifier, Atom::Text("a".repeat(128))),
        (Shape::Path, Atom::Text("src/café.rs".to_owned())),
        (Shape::Path, Atom::Text("é".repeat(2048))),
        (
            Shape::Choice(vec!["one".to_owned(), "two".to_owned()]),
            Atom::Text("two".to_owned()),
        ),
    ] {
        assert!(accepts(&shape, &value));
    }
    for path in ["", "x/", "/x", "x//y", "./x", "x/..", r"x\y"] {
        assert!(!accepts(&Shape::Path, &Atom::Text(path.to_owned())));
    }
    for path in ["C:x", "x/\n"] {
        assert!(!accepts(&Shape::Path, &Atom::Text(path.to_owned())));
    }
    for id in ["", "42field", "café", "has-dash"] {
        assert!(!accepts(&Shape::Identifier, &Atom::Text(id.to_owned())));
    }
    assert!(!accepts(&Shape::Integer, &Atom::Text("1".to_owned())));
    assert!(!accepts(&Shape::Path, &Atom::Text("é".repeat(2049))));
    assert!(!accepts(&Shape::Identifier, &Atom::Text("a".repeat(129))));
}

#[test]
fn refuses_invalid_choice_domains_and_values() {
    for choices in [
        vec![],
        vec!["a".to_owned()],
        vec!["a".to_owned(), "a".to_owned()],
        vec!["a".to_owned(), "é".repeat(65)],
        (0..65).map(|index| index.to_string()).collect(),
        vec!["b".to_owned(), "c".to_owned()],
    ] {
        let field = Binding {
            shape: Shape::Choice(choices),
            value: Atom::Text("a".to_owned()),
            ..binding()
        };
        assert!(validate_inputs(&[field], &visible_tool()).is_err());
    }
}

#[test]
fn bounds_inputs_and_requires_eligible_evidence() {
    let bindings: Vec<_> = (0..33)
        .map(|index| Binding {
            field: format!("field_{index}"),
            target: format!("entry-{index}"),
            ..binding()
        })
        .collect();
    let visible: Visible = (0..257)
        .map(|index| (format!("evidence-{index}"), tool_evidence()))
        .collect();
    assert!(validate_inputs(&bindings[..32], &visible_tool()).is_ok());
    assert!(validate_inputs(&bindings, &visible_tool()).is_err());
    assert!(validate_inputs(&bindings[..1], &visible).is_err());
    assert!(validate_inputs(&[], &visible_tool()).is_err());
    assert!(validate_inputs(&bindings[..1], &Visible::new()).is_err());

    let mut visible = visible_tool();
    visible.insert(
        "untrusted".to_owned(),
        Evidence {
            trust: Trust::Untrusted,
            ..tool_evidence()
        },
    );
    assert!(validate_inputs(&bindings[..1], &visible).is_err());
    for key in ["", "bad\nkey"] {
        let visible = Visible::from([("entry-0".to_owned(), commitment_evidence(key))]);
        assert!(validate_inputs(&bindings[..1], &visible).is_err());
    }
}

#[test]
fn commitment_keys_use_s8_limits_independent_of_evidence_ids() {
    let bindings = [binding()];
    for key_bytes in [129, 256] {
        let path = "a".repeat(key_bytes - TargetKind::Path.prefix().len());
        let key = derive_key(TargetKind::Path, &path).unwrap();
        assert_eq!(key.len(), key_bytes);

        let visible = Visible::from([("entry-0".to_owned(), commitment_evidence(&key))]);
        assert!(validate_inputs(&bindings, &visible).is_ok());

        let oversized_id = Visible::from([(key, tool_evidence())]);
        assert!(validate_inputs(&bindings, &oversized_id).is_err());
    }

    let max_non_path_key = format!("key:{}", "a".repeat(124));
    let visible = Visible::from([("entry-0".to_owned(), commitment_evidence(&max_non_path_key))]);
    assert!(validate_inputs(&bindings, &visible).is_ok());

    for key in [
        format!("key:{}", "a".repeat(125)),
        format!("path:{}/..", "a".repeat(121)),
        format!("path:{}", "A".repeat(124)),
        format!("path:{}", "a".repeat(252)),
    ] {
        let visible = Visible::from([("entry-0".to_owned(), commitment_evidence(&key))]);
        assert!(validate_inputs(&bindings, &visible).is_err());
    }
}

#[test]
fn citations_exclude_every_entry_on_locked_keys() {
    let field = Field {
        target: "original".to_owned(),
        key: "key:locked".to_owned(),
        epoch: 1,
        shape: Shape::Integer,
        value: Atom::Integer(1),
    };
    let snapshot = Snapshot {
        fields: [("slot".to_owned(), field)].into(),
        visible: [
            ("tool".to_owned(), tool_evidence()),
            ("original".to_owned(), commitment_evidence("key:locked")),
            ("other_entry".to_owned(), commitment_evidence("key:locked")),
            ("allowed".to_owned(), commitment_evidence("key:other")),
        ]
        .into(),
    };
    assert_eq!(snapshot.citation_ids(), vec!["allowed", "tool"]);
    assert_eq!(snapshot.visible().len(), 4);
}
