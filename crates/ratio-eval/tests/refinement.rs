//! Trusted-host refinement through the public S9 interfaces and the S8 journal.

use std::sync::Arc;

use ratio_eval::Value;
use ratio_eval::commitments::KeySet;
use ratio_eval::commitments::refinement::{
    Atom, Binding, Evidence, Locked, Origin, Shape, Snapshot, Trust, Untrusted, Visible,
};
use ratio_eval::commitments::store::{Record, Store};

const OWNER: &str = "planner";
const ALL_KEYS: KeySet = KeySet::All;
const BACKEND_KEY: &str = "key:backend";
const REPLICAS_KEY: &str = "key:replicas";
const TOOL_ID: &str = r#"tool:report"\result"#;
const NEW_BACKEND: &str = r#"local "preview"\beta"#;
const REPLY: &str = r#"{
    "backend": {"supersede_value":"local \"preview\"\\beta","basis":["tool:report\"\\result"]},
    "replicas": 4
}"#;

fn accepted_binding(
    store: &mut Store,
    field: &str,
    key: &str,
    shape: Shape,
    value: Atom,
    statement: &str,
) -> (Binding, Evidence) {
    let owner = Arc::from(OWNER);
    let proposed = store
        .propose(
            &owner,
            Arc::from(key),
            Arc::from("decision"),
            Value::text(statement),
            Vec::new(),
            Arc::from("untrusted"),
        )
        .expect("decision is proposed");
    let id = proposed.field("id").expect("proposal id");
    let id = id.as_text().expect("text id");
    let epoch = proposed
        .field("epoch")
        .and_then(|value| value.as_int())
        .expect("proposal epoch");
    let accepted = store
        .cas(&owner, id, epoch, Arc::from("accepted"), &ALL_KEYS)
        .expect("decision is accepted");
    let epoch = accepted
        .field("epoch")
        .and_then(|value| value.as_int())
        .expect("accepted epoch");

    (
        Binding {
            field: field.to_owned(),
            target: id.to_owned(),
            shape,
            value,
            tool_argument: false,
            public: true,
        },
        Evidence {
            origin: Origin::Commitment {
                key: key.to_owned(),
                epoch,
            },
            trust: Trust::RootAccepted,
        },
    )
}

fn fixture() -> (Store, [Binding; 2], Visible) {
    let mut store = Store::new();
    let (backend, backend_evidence) = accepted_binding(
        &mut store,
        "backend",
        BACKEND_KEY,
        Shape::Choice(vec!["remote".to_owned(), NEW_BACKEND.to_owned()]),
        Atom::Text("remote".to_owned()),
        "remote",
    );
    let (replicas, replicas_evidence) = accepted_binding(
        &mut store,
        "replicas",
        REPLICAS_KEY,
        Shape::Integer,
        Atom::Integer(4),
        "4",
    );
    let visible = Visible::from([
        (backend.target.clone(), backend_evidence),
        (replicas.target.clone(), replicas_evidence),
        (
            TOOL_ID.to_owned(),
            Evidence {
                origin: Origin::Tool { revision: 7 },
                trust: Trust::Trusted,
            },
        ),
    ]);
    (store, [backend, replicas], visible)
}

fn snapshot(store: &Store, bindings: &[Binding], visible: &Visible) -> Snapshot {
    store
        .snapshot(OWNER, bindings, visible, &ALL_KEYS, &ALL_KEYS)
        .expect("the host can lock both decisions")
}

#[test]
fn field_schemas_and_decode_use_the_same_typed_domains() {
    let (store, bindings, visible) = fixture();
    let request = snapshot(&store, &bindings, &visible);
    assert_eq!(request.citation_ids(), vec![TOOL_ID]);

    let backend = request.field_schema("backend").expect("backend schema");
    let replicas = request.field_schema("replicas").expect("replicas schema");
    assert!(backend.contains(r#""enum":["remote","local \"preview\"\\beta"]"#));
    assert!(!replicas.contains("remote"));
    assert!(replicas.contains(r#""supersede_value":{"type":"integer"}"#));
    for field_schema in [&backend, &replicas] {
        assert!(field_schema.contains(r#""enum":["tool:report\"\\result"]"#));
    }
    let object = request.object_schema().expect("object schema");
    assert!(object.contains(r#""required":["backend","replicas"]"#));

    let answer = request.decode(REPLY).expect("typed model reply");
    assert_eq!(answer["replicas"], Locked::Kept(Atom::Integer(4)));
    assert_eq!(
        answer["backend"],
        Locked::Superseded {
            value: Untrusted(Atom::Text(NEW_BACKEND.to_owned())),
            basis: Untrusted(vec![TOOL_ID.to_owned()]),
        }
    );
    let wrong_shape = REPLY.replace(r#""replicas": 4"#, r#""replicas": "remote""#);
    assert!(request.decode(&wrong_shape).is_err());
    let excluded_citation = REPLY.replace(r#"tool:report\"\\result"#, &bindings[1].target);
    assert!(request.decode(&excluded_citation).is_err());
}

#[test]
fn commit_replaces_only_the_changed_decision_and_keeps_it_untrusted() {
    let (mut store, bindings, visible) = fixture();
    let request = snapshot(&store, &bindings, &visible);
    let answer = request.decode(REPLY).expect("typed model reply");
    let journal_len = store.journal().len();
    store
        .commit_refinement(OWNER, &request, &visible, &answer, &ALL_KEYS, &ALL_KEYS)
        .expect("the owner can commit the current reply");

    let [
        Record::Status { id, status, author },
        Record::Entry(replacement),
    ] = &store.journal()[journal_len..]
    else {
        panic!("a change appends one status and one replacement");
    };
    assert_eq!(id.as_ref(), bindings[0].target.as_str());
    assert_eq!(status.as_ref(), "superseded");
    assert_eq!(author.as_ref(), OWNER);
    assert_eq!(replacement.key.as_ref(), BACKEND_KEY);
    assert_eq!(replacement.kind.as_ref(), "decision");
    assert_eq!(replacement.supersedes.as_deref(), Some(id.as_ref()));
    assert_eq!(replacement.statement.as_text(), Some(NEW_BACKEND));
    assert_eq!(replacement.taint.as_ref(), "untrusted");
    assert_eq!(replacement.basis.len(), 1);
    assert_eq!(replacement.basis[0].as_text(), Some(TOOL_ID));

    let rows = store.read(&ALL_KEYS).elements().expect("commitment rows");
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows[1].field("epoch").and_then(|value| value.as_int()),
        Some(2)
    );
    assert_eq!(
        rows[2].field("epoch").and_then(|value| value.as_int()),
        Some(3)
    );
    let kept_status = rows[1].field("status").expect("kept status");
    let replacement_status = rows[2].field("status").expect("replacement status");
    assert_eq!(kept_status.as_text(), Some("accepted"));
    assert_eq!(replacement_status.as_text(), Some("proposed"));
}

#[test]
fn stale_evidence_wrong_owner_and_invalid_batches_leave_the_store_unchanged() {
    let (mut store, bindings, visible) = fixture();
    let request = snapshot(&store, &bindings, &visible);
    let answer = request.decode(REPLY).expect("typed model reply");
    let journal_len = store.journal().len();

    let mut revised = visible.clone();
    revised.get_mut(TOOL_ID).expect("tool evidence").origin = Origin::Tool { revision: 8 };
    let current = snapshot(&store, &bindings, &revised);
    assert_ne!(request.request_digest(), current.request_digest());
    assert_eq!(request.object_schema(), current.object_schema());
    assert!(
        store
            .commit_refinement(OWNER, &request, &revised, &answer, &ALL_KEYS, &ALL_KEYS)
            .is_err()
    );
    assert!(
        store
            .commit_refinement("visitor", &request, &visible, &answer, &ALL_KEYS, &ALL_KEYS)
            .is_err()
    );

    let mut invalid_batch = answer;
    invalid_batch.insert(
        "replicas".to_owned(),
        Locked::Superseded {
            value: Untrusted(Atom::Text("remote".to_owned())),
            basis: Untrusted(vec![TOOL_ID.to_owned()]),
        },
    );
    assert!(
        store
            .commit_refinement(
                OWNER,
                &request,
                &visible,
                &invalid_batch,
                &ALL_KEYS,
                &ALL_KEYS,
            )
            .is_err()
    );
    assert_eq!(store.journal().len(), journal_len);
    assert_eq!(snapshot(&store, &bindings, &visible), request);
}

#[test]
fn a_tool_argument_cannot_be_locked_even_with_an_accepted_decision() {
    let (store, mut bindings, visible) = fixture();
    let _valid = snapshot(&store, &bindings, &visible);
    bindings[0].tool_argument = true;
    assert!(
        store
            .snapshot(OWNER, &bindings, &visible, &ALL_KEYS, &ALL_KEYS)
            .is_err()
    );
}
