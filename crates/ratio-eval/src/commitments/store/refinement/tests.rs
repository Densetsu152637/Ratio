use std::sync::Arc;

use super::{KeySet, Record, Store};
use crate::commitments::refinement::{
    Answer, Atom, Binding, Evidence, Locked, Origin, Shape, Trust, Untrusted, Visible,
};
use crate::commitments::{MAX_KEY_BYTES, TargetKind, derive_key};
use crate::value::Value;

const AUTHOR: &str = "planner";
const TOOL_ID: &str = "tool-result";

fn accepted(store: &mut Store, key: &str, taint: &str, basis: Vec<Value>) -> String {
    let author = Arc::from(AUTHOR);
    let proposal = store
        .propose(
            &author,
            Arc::from(key),
            Arc::from("decision"),
            Value::text("host-attested input"),
            basis,
            Arc::from(taint),
        )
        .expect("propose decision");
    let id = proposal.field("id").expect("proposal id");
    let id = id.as_text().expect("text id");
    store
        .cas(
            &author,
            id,
            store.epoch(key),
            Arc::from("accepted"),
            &KeySet::All,
        )
        .expect("accept decision");
    id.to_owned()
}

fn commitment(store: &Store, key: &str, trust: Trust) -> Evidence {
    Evidence {
        origin: Origin::Commitment {
            key: key.to_owned(),
            epoch: store.epoch(key),
        },
        trust,
    }
}

fn tool(revision: u64) -> Evidence {
    Evidence {
        origin: Origin::Tool { revision },
        trust: Trust::Trusted,
    }
}

fn binding(field: &str, target: &str) -> Binding {
    Binding {
        field: field.to_owned(),
        target: target.to_owned(),
        shape: Shape::Integer,
        value: Atom::Integer(1),
        tool_argument: false,
        public: true,
    }
}

fn superseded(value: i64, citation: &str) -> Locked {
    Locked::Superseded {
        value: Untrusted(Atom::Integer(value)),
        basis: Untrusted(vec![citation.to_owned()]),
    }
}

#[test]
fn stored_basis_and_root_attestation_are_required() {
    let mut store = Store::new();
    let id = accepted(&mut store, "route", "untrusted", vec![Value::text(TOOL_ID)]);
    let bindings = [binding("route", &id)];
    let mut visible = Visible::from([
        (id.clone(), commitment(&store, "route", Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    let snapshot =
        |visible: &Visible| store.snapshot(AUTHOR, &bindings, visible, &KeySet::All, &KeySet::All);

    assert!(snapshot(&visible).is_err());
    visible.insert(id.clone(), commitment(&store, "route", Trust::RootAccepted));
    assert!(snapshot(&visible).is_ok());
    visible.remove(TOOL_ID);
    assert!(snapshot(&visible).is_err());

    let malformed = accepted(&mut store, "budget", "trusted", vec![Value::int(1)]);
    let visible = Visible::from([
        (
            malformed.clone(),
            commitment(&store, "budget", Trust::Trusted),
        ),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    assert!(
        store
            .snapshot(
                AUTHOR,
                &[binding("budget", &malformed)],
                &visible,
                &KeySet::All,
                &KeySet::All,
            )
            .is_err()
    );
}

#[test]
fn a_reaccepted_replaced_entry_is_still_ineligible() {
    let mut store = Store::new();
    let id = accepted(&mut store, "route", "trusted", Vec::new());
    let author = Arc::from(AUTHOR);
    store
        .supersede(
            &author,
            &id,
            Value::text("a replacement"),
            Arc::from("trusted"),
            &KeySet::All,
        )
        .expect("supersede decision");
    store
        .cas(
            &author,
            &id,
            store.epoch("route"),
            Arc::from("accepted"),
            &KeySet::All,
        )
        .expect("legacy CAS permits reaccepting the old record");
    let other = accepted(&mut store, "budget", "trusted", Vec::new());
    let visible = Visible::from([
        (id.clone(), commitment(&store, "route", Trust::Trusted)),
        (other.clone(), commitment(&store, "budget", Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);

    // The previous replacement matters whether this id is the lock or merely visible evidence.
    for target in [binding("route", &id), binding("budget", &other)] {
        assert!(
            store
                .snapshot(AUTHOR, &[target], &visible, &KeySet::All, &KeySet::All)
                .is_err()
        );
    }
}

#[test]
fn refuses_distinct_decisions_for_the_same_key() {
    let mut store = Store::new();
    let first = accepted(&mut store, "route", "trusted", Vec::new());
    let second = accepted(&mut store, "route", "trusted", Vec::new());
    let visible = Visible::from([
        (first.clone(), commitment(&store, "route", Trust::Trusted)),
        (second.clone(), commitment(&store, "route", Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);

    assert!(
        store
            .snapshot(
                AUTHOR,
                &[binding("first", &first), binding("second", &second)],
                &visible,
                &KeySet::All,
                &KeySet::All,
            )
            .is_err()
    );
}

#[test]
fn stale_journal_epoch_or_tool_revision_refuses_the_commit() {
    let all = &KeySet::All;
    let mut store = Store::new();
    let target = accepted(&mut store, "route", "trusted", Vec::new());
    let citation = accepted(&mut store, "budget", "trusted", Vec::new());
    let visible = Visible::from([
        (target.clone(), commitment(&store, "route", Trust::Trusted)),
        (
            citation.clone(),
            commitment(&store, "budget", Trust::Trusted),
        ),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    let snapshot = store
        .snapshot(AUTHOR, &[binding("route", &target)], &visible, all, all)
        .expect("capture snapshot");
    let answer = Answer::from([("route".to_owned(), superseded(2, &citation))]);

    let mut current = visible.clone();
    current.insert(TOOL_ID.to_owned(), tool(2));
    let before_tool_change = store.journal().len();
    assert!(
        store
            .commit_refinement(AUTHOR, &snapshot, &current, &answer, all, all)
            .is_err()
    );
    assert_eq!(store.journal().len(), before_tool_change);

    // A different entry on the citation key changes the epoch without changing its status.
    accepted(&mut store, "budget", "trusted", Vec::new());
    let before_journal_change = store.journal().len();
    assert!(
        store
            .commit_refinement(AUTHOR, &snapshot, &visible, &answer, all, all)
            .is_err()
    );
    assert_eq!(store.journal().len(), before_journal_change);
    assert_eq!(store.epoch("route"), 2);
}

#[test]
fn invalid_second_replacement_leaves_first_untouched() {
    let all = &KeySet::All;
    let mut store = Store::new();
    let first = accepted(&mut store, "route", "trusted", Vec::new());
    let second = accepted(&mut store, "budget", "trusted", Vec::new());
    let visible = Visible::from([
        (first.clone(), commitment(&store, "route", Trust::Trusted)),
        (second.clone(), commitment(&store, "budget", Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    let snapshot = store
        .snapshot(
            AUTHOR,
            &[binding("first", &first), binding("second", &second)],
            &visible,
            all,
            all,
        )
        .expect("capture snapshot");
    let mut answer = Answer::from([
        ("first".to_owned(), superseded(-2, TOOL_ID)),
        ("second".to_owned(), superseded(3, &first)),
    ]);
    let before = store.journal().len();

    assert!(
        store
            .commit_refinement(AUTHOR, &snapshot, &visible, &answer, all, all)
            .is_err()
    );
    assert_eq!(store.journal().len(), before);
    assert_eq!(store.epoch("route"), 2);
    assert_eq!(store.epoch("budget"), 2);

    answer.insert("second".to_owned(), Locked::Kept(Atom::Integer(1)));
    store
        .commit_refinement(AUTHOR, &snapshot, &visible, &answer, all, all)
        .expect("commit corrected answer");
    let appended = &store.journal()[before..];
    let [
        Record::Status { id, status, .. },
        Record::Entry(replacement),
    ] = appended
    else {
        panic!("expected one superseded status and one replacement");
    };
    assert_eq!(id.as_ref(), first.as_str());
    assert_eq!(status.as_ref(), "superseded");
    assert_eq!(replacement.supersedes.as_deref(), Some(first.as_str()));
    assert_eq!(replacement.taint.as_ref(), "untrusted");
    assert_eq!(replacement.statement.as_text(), Some("-2"));
    assert_eq!(replacement.basis.len(), 1);
    assert_eq!(replacement.basis[0].as_text(), Some(TOOL_ID));
    assert_eq!(store.status(&replacement.id).as_ref(), "proposed");
    assert_eq!(store.epoch("route"), 3);
    assert_eq!(store.epoch("budget"), 2);
}

#[test]
fn rejects_a_choice_without_a_reachable_replacement() {
    let all = &KeySet::All;
    let mut store = Store::new();
    let id = accepted(&mut store, "route", "trusted", Vec::new());
    let visible = Visible::from([
        (id.clone(), commitment(&store, "route", Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    let singleton = Binding {
        shape: Shape::Choice(vec!["north".to_owned()]),
        value: Atom::Text("north".to_owned()),
        ..binding("route", &id)
    };

    assert!(
        store
            .snapshot(AUTHOR, std::slice::from_ref(&singleton), &visible, all, all)
            .is_err()
    );
    let reachable = Binding {
        shape: Shape::Choice(vec!["north".to_owned(), "south".to_owned()]),
        ..singleton
    };
    assert!(
        store
            .snapshot(AUTHOR, &[reachable], &visible, all, all)
            .is_ok()
    );
}

#[test]
fn accepts_an_s8_path_key_longer_than_an_evidence_id() {
    let path = format!("{}Plan.md", "working-directory/".repeat(9));
    let key = derive_key(TargetKind::Path, &path).expect("derive canonical S8 path key");
    assert!((129..=MAX_KEY_BYTES).contains(&key.len()));

    let mut store = Store::new();
    let id = accepted(&mut store, &key, "trusted", Vec::new());
    let visible = Visible::from([
        (id.clone(), commitment(&store, &key, Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    let path_only = KeySet::of([Arc::from(key.as_str())]);
    let snapshot = store
        .snapshot(
            AUTHOR,
            &[binding("route", &id)],
            &visible,
            &path_only,
            &path_only,
        )
        .expect("capture snapshot with a long canonical key");
    let field = snapshot.fields().get("route").expect("locked route");
    assert_eq!(field.target(), id.as_str());
    assert_eq!(field.key(), key.as_str());
}

#[test]
fn exhausted_second_epoch_rolls_back_the_staged_first_replacement() {
    let all = &KeySet::All;
    let mut store = Store::new();
    let first = accepted(&mut store, "route", "trusted", Vec::new());
    let second = accepted(&mut store, "budget", "trusted", Vec::new());
    // Set the epoch boundary without appending i64::MAX journal records.
    store.epochs.insert(Arc::from("budget"), i64::MAX);
    let visible = Visible::from([
        (first.clone(), commitment(&store, "route", Trust::Trusted)),
        (second.clone(), commitment(&store, "budget", Trust::Trusted)),
        (TOOL_ID.to_owned(), tool(1)),
    ]);
    let snapshot = store
        .snapshot(
            AUTHOR,
            &[binding("first", &first), binding("second", &second)],
            &visible,
            all,
            all,
        )
        .expect("capture snapshot");
    let answer = Answer::from([
        ("first".to_owned(), superseded(2, TOOL_ID)),
        ("second".to_owned(), superseded(3, TOOL_ID)),
    ]);
    snapshot.validate_answer(&answer).expect("valid answer");
    let before = store.journal().len();

    let error = store
        .commit_refinement(AUTHOR, &snapshot, &visible, &answer, all, all)
        .expect_err("second replacement cannot raise its epoch");
    assert_eq!(error, "refinement target epoch is exhausted");
    assert_eq!(store.journal().len(), before);
    assert_eq!(store.epoch("route"), 2);
    assert_eq!(store.epoch("budget"), i64::MAX);
    assert_eq!(store.status(&first).as_ref(), "accepted");
    assert_eq!(store.status(&second).as_ref(), "accepted");
}
