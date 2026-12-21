use std::sync::Arc;

use super::*;

fn key() -> EffectKey {
    EffectKey {
        frame: Arc::from("turn"),
        branch: Arc::from("branch"),
        site: ([7; 32], 1),
        occurrence: 0,
    }
}

fn attempt(key: &EffectKey, operation: DelegationOperation) -> Attempt<'_> {
    Attempt {
        session: "session",
        turn: "turn",
        operation,
        key,
        issued_at: 6,
        request_digest: Digest([1; 32]),
    }
}

#[test]
fn returns_only_a_committed_answer_for_each_supported_operation() {
    let key = key();
    let spawn = attempt(&key, DelegationOperation::Spawn);
    let join = attempt(&key, DelegationOperation::Join);
    let records = [
        Record {
            attempt: spawn.clone(),
            answer: Some(Ok(Value::int(7))),
        },
        Record {
            attempt: Attempt {
                issued_at: 8,
                ..join
            },
            answer: Some(Err(HostError::Timeout {
                message: "join timed out".into(),
            })),
        },
    ];

    assert!(matches!(reconcile(&spawn, &records), Some(Ok(_))));
    assert!(matches!(
        reconcile(&records[1].attempt, &records),
        Some(Err(HostError::Timeout { .. }))
    ));
    assert_eq!(DelegationOperation::from_builtin("agents.delegate"), None);
}

#[test]
fn incomplete_or_conflicting_evidence_stays_unresolved() {
    let key = key();
    let expected = attempt(&key, DelegationOperation::Spawn);
    assert!(reconcile(&expected, &[]).is_none());

    let records = [
        Record {
            attempt: expected.clone(),
            answer: None,
        },
        Record {
            attempt: expected.clone(),
            answer: Some(Ok(Value::int(7))),
        },
    ];
    assert!(reconcile(&expected, &records[..1]).is_none());
    assert!(reconcile(&expected, &records).is_none());
}

#[test]
fn an_answer_is_bound_to_the_entire_attempt() {
    let key = key();
    let mut other_key = key.clone();
    other_key.site.0 = [8; 32];
    let expected = attempt(&key, DelegationOperation::Join);
    let records = [Record {
        attempt: expected.clone(),
        answer: Some(Ok(Value::int(7))),
    }];
    let mismatches = [
        Attempt {
            session: "another",
            ..expected.clone()
        },
        Attempt {
            turn: "another",
            ..expected.clone()
        },
        Attempt {
            operation: DelegationOperation::Spawn,
            ..expected.clone()
        },
        Attempt {
            key: &other_key,
            ..expected.clone()
        },
        Attempt {
            issued_at: 9,
            ..expected.clone()
        },
        Attempt {
            request_digest: Digest([2; 32]),
            ..expected
        },
    ];
    for mismatch in mismatches {
        assert!(reconcile(&mismatch, &records).is_none());
    }
}

#[test]
fn reissued_attempt_ignores_evidence_for_the_original_issue_sequence() {
    use crate::tape::{Event, open::OpenCalls};

    let key = key();
    let original = attempt(&key, DelegationOperation::Spawn);
    let issue = Event::Issue {
        key: key.to_string(),
        builtin: "agents.spawn".to_owned(),
    };
    let resume = Event::Resume { us: 0 };
    let mut calls = OpenCalls::default();
    calls.event(&issue, original.issued_at);
    calls.event(&resume, 18);
    calls.event(&issue, 21);

    let latest_sequence = calls.latest_issue_sequence(&key.to_string()).unwrap();
    assert_eq!(latest_sequence, 21);
    let latest = Attempt {
        issued_at: latest_sequence,
        ..original.clone()
    };
    let records = [
        Record {
            attempt: original,
            answer: Some(Err(HostError::Timeout {
                message: "original timed out".into(),
            })),
        },
        Record {
            attempt: latest.clone(),
            answer: Some(Ok(Value::int(7))),
        },
    ];
    assert!(reconcile(&latest, &records[..1]).is_none());
    assert!(matches!(reconcile(&latest, &records), Some(Ok(_))));
}
