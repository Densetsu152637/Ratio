//! Refused candidate operations store nothing and leave the published harness alone.

mod candidate_support;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use candidate_support::{
    BASE, HYPOTHESIS, HarnessSelection, KEY, PREDICTED, TestAuthority, compile_of, driver,
    host_for, registry, registry_of, run_fixture,
};
use ratio::behavioral_diff::Version;
use ratio::candidate::session::CandidateSession;
use ratio::candidate::{
    CandidateError, CandidateId, CandidateStore, DEFAULT_VERDICT_READS, HeldOutAggregates,
    Rationale, SessionKey,
};
use ratio::frame::FrameCtx;
use ratio::host::{HostError, OpFamily, Operation};
use ratio::interp::trusted_patch::{MAX_PATCH_BYTES, PatchOp, Proposal, Refusal};
use ratio::{Labels, MemoryRegistry, ScriptedHost, Value};

/// A session, the harness it may propose changes to, and a frame its host recorded.
struct Fixture {
    driver: Arc<ratio::Prepared>,
    live: Arc<HarnessSelection>,
    session: Arc<CandidateSession<TestAuthority>>,
    host: Arc<ScriptedHost>,
    frame: FrameCtx,
}

impl Fixture {
    fn new(key: SessionKey, configure: impl FnOnce(&mut TestAuthority)) -> Self {
        Self::with_store(CandidateStore::new(key), configure)
    }

    fn with_store(store: CandidateStore, configure: impl FnOnce(&mut TestAuthority)) -> Self {
        let live = HarnessSelection::new();
        let driver = driver();
        let mut authority = TestAuthority::new(&live, &driver);
        configure(&mut authority);
        let session = Arc::new(CandidateSession::with_store(authority, store));
        let host = host_for(&session);

        // Take a real frame from the host for operations sent straight to the session.
        let seen = Arc::new(Mutex::new(None));
        let probe = Arc::new(ScriptedHost::new("turn", ratio::frame::Scope::session()));
        let (dispatcher, slot) = (Arc::clone(&session), Arc::clone(&seen));
        probe.operation_handler(move |frame, op| {
            *slot.lock().unwrap() = Some(frame.clone());
            dispatcher.operate(frame, op)
        });
        run_fixture(&driver, &probe, "harness_knobs", Vec::new());
        let frame = seen.lock().unwrap().take().unwrap();
        Self {
            driver,
            live,
            session,
            host,
            frame,
        }
    }

    fn operate(&self, operation: &Operation) -> Result<Value, HostError> {
        self.session.operate(&self.frame, operation).unwrap()
    }

    fn propose(&self, operation: &Operation) -> CandidateId {
        let id = self.operate(operation).unwrap().as_int().unwrap();
        CandidateId(u64::try_from(id).unwrap())
    }

    /// Record that the candidate passes `passing` of 10 cases and the base passes 7.
    fn evaluate(&self, id: CandidateId, passing: u64) {
        self.session
            .record_held_out(
                id,
                HeldOutAggregates {
                    cases: 10,
                    passing,
                    baseline_passing: 7,
                },
            )
            .unwrap();
    }

    /// The JSON a program gets for a candidate's status.
    fn read(&self, id: CandidateId) -> String {
        let status = self.operate(&status(id)).unwrap();
        ratio::interp::to_json_text(&self.driver, &status)
    }

    /// The stored count, the registries, the active pin and what the live harness returns.
    fn state(&self) -> (usize, String, [u8; 32], i64) {
        let selected = self.live.selected().unwrap();
        (
            self.session.stored().unwrap(),
            format!(
                "{:?}",
                self.live
                    .published
                    .each_ref()
                    .map(|harness| &harness.registry)
            ),
            self.live.pin(),
            run_fixture(&selected.prepared, &self.host, "worker", Vec::new())
                .as_int()
                .unwrap(),
        )
    }

    fn assert_refused(&self, frame: &FrameCtx, operation: &Operation, label: &str) -> HostError {
        let before = self.state();
        let error = self
            .session
            .operate(frame, operation)
            .unwrap()
            .expect_err(label);
        assert_eq!(self.state(), before, "{label}");
        error
    }
}

/// The message of a refusal, as the model gets it.
fn message(error: HostError) -> String {
    let HostError::Invalid { message } = error else {
        panic!("{error:?}")
    };
    message
}

fn operation(builtin: &str, args: Vec<(&str, Value)>) -> Operation {
    Operation {
        family: OpFamily::Meta,
        builtin: Arc::from(builtin),
        args: args
            .into_iter()
            .map(|(name, value)| (Arc::from(name), value))
            .collect(),
        rendered: Vec::new(),
        secret: false,
    }
}

fn overlay(steps: i64) -> Operation {
    let values = format!(r#"{{"STEPS":{steps}}}"#);
    operation(
        "meta.propose_overlay",
        vec![
            ("name", Value::text("user:app")),
            (
                "values",
                Value::json_from_str(&values, Labels::NONE).unwrap(),
            ),
            ("hypothesis", Value::text(HYPOTHESIS)),
            ("predicted_effect", Value::text(PREDICTED)),
        ],
    )
}

fn tool(name: &str) -> Operation {
    operation(
        "meta.propose_tool",
        vec![
            ("name", Value::text(name)),
            ("source", Value::text("pub tool label() -> Int { 1 }")),
        ],
    )
}

fn patch(replace: &str) -> Operation {
    let op = Value::record(vec![
        ("at", Value::text("fn work")),
        ("replace", Value::text(replace)),
    ])
    .unwrap();
    operation(
        "meta.propose_patch",
        vec![
            ("name", Value::text("user:app")),
            ("ops", Value::list(vec![op]).unwrap()),
            ("hypothesis", Value::text(HYPOTHESIS)),
            ("predicted_effect", Value::text(PREDICTED)),
        ],
    )
}

fn status(id: CandidateId) -> Operation {
    let id = Value::int(i64::try_from(id.0).unwrap());
    operation("meta.candidate_status", vec![("id", id)])
}

#[test]
fn a_refused_patch_changes_nothing() {
    const VALID: &str = "fn work() -> Str { \"candidate\" }";
    let oversized = format!("fn work() -> Str {{ \"{}\" }}", "a".repeat(MAX_PATCH_BYTES));
    let cases = [
        (
            "malformed",
            "fn work( -> Str {",
            "1.0.0",
            true,
            Refusal::InvalidItem,
        ),
        ("stale base", VALID, "0.9.0", true, Refusal::WrongBase),
        (
            "oversized",
            oversized.as_str(),
            "1.0.0",
            true,
            Refusal::TooLarge,
        ),
        ("canary", VALID, "1.0.0", false, Refusal::Canary),
    ];
    for (label, replace, base_version, canary_passes, expected) in cases {
        // The store names the reason, which the session keeps from the model.
        let mut store = CandidateStore::new(KEY);
        let result = store.propose_patch(
            &registry(BASE),
            &MemoryRegistry::new(),
            &Proposal {
                name: "user:app",
                base_version,
                ops: &[PatchOp {
                    at: "fn work",
                    replace,
                }],
            },
            &BTreeSet::new(),
            |_| canary_passes,
            Rationale::new(HYPOTHESIS, PREDICTED).unwrap(),
        );
        assert!(
            matches!(result, Err(CandidateError::Patch(reason)) if reason == expected),
            "{label}: {result:?}"
        );
        assert_eq!(store.stored(), 0, "{label}");

        let fixture = Fixture::new(KEY, |authority| {
            authority.base_version = base_version;
            authority.canary_passes = canary_passes;
        });
        let error = fixture.assert_refused(&fixture.frame, &patch(replace), label);
        assert!(matches!(error, HostError::Invalid { .. }), "{label}");
        assert_eq!(fixture.session.stored().unwrap(), 0, "{label}");
    }

    // The same patch is accepted when nothing about it is wrong.
    let fixture = Fixture::new(KEY, |_| {});
    fixture.propose(&patch(VALID));
    assert_eq!(fixture.session.stored().unwrap(), 1);
}

#[test]
fn an_unknown_id_and_a_refused_frame_change_nothing() {
    let fixture = Fixture::new(KEY, |_| {});
    let error = fixture.assert_refused(&fixture.frame, &status(CandidateId(1)), "unknown id");
    assert!(matches!(error, HostError::NotFound { .. }));

    let mut foreign = fixture.frame.clone();
    foreign.path = Arc::from("another-turn");
    for operation in [
        overlay(17),
        tool("candidate_tool"),
        patch("fn work() -> Str { \"candidate\" }"),
        status(CandidateId(1)),
    ] {
        let error = fixture.assert_refused(&foreign, &operation, &operation.builtin);
        assert!(matches!(error, HostError::NotFound { .. }));
    }
    assert_eq!(fixture.session.stored().unwrap(), 0);
}

#[test]
fn two_sessions_do_not_share_candidates() {
    let first = Fixture::new(KEY, |_| {});
    let second = Fixture::new(SessionKey::new([8; 32]), |_| {});
    let id = first.propose(&overlay(17));

    let error = second.assert_refused(&second.frame, &status(id), "another session's id");
    assert!(matches!(error, HostError::NotFound { .. }));
    assert!(second.session.review(id).unwrap().is_none());
    assert_eq!(second.session.stored().unwrap(), 0);
    assert_ne!(second.propose(&overlay(17)), id);
    assert_eq!(first.session.stored().unwrap(), 1);
}

#[test]
fn a_target_takes_at_most_32_proposals() {
    let fixture = Fixture::new(KEY, |_| {});
    let first = fixture.propose(&overlay(4));
    // The same proposal again gives the same candidate and still uses one of the 32.
    assert_eq!(fixture.propose(&overlay(4)), first);
    for steps in 5..35 {
        fixture.propose(&overlay(steps));
    }
    assert_eq!(fixture.session.stored().unwrap(), 31);
    let error = fixture.assert_refused(&fixture.frame, &overlay(35), "the 33rd proposal");
    assert_eq!(
        message(error),
        "this session has no room for another proposal for this target",
    );
    fixture.propose(&tool("candidate_tool"));
}

#[test]
fn tool_proposals_leave_room_for_overlays_and_patches() {
    const FULL: &str = "this session has no room for another candidate target of this kind";
    let fixture = Fixture::new(KEY, |_| {});
    for letter in 'a'..='l' {
        fixture.propose(&tool(&format!("tool_{letter}")));
    }
    assert_eq!(fixture.session.stored().unwrap(), 12);
    let error = fixture.assert_refused(&fixture.frame, &tool("tool_m"), "the 13th tool");
    assert_eq!(message(error), FULL);
    // A name in use takes more proposals, and the current harness still has room.
    fixture.propose(&tool("tool_a"));
    fixture.propose(&overlay(17));
    fixture.propose(&patch("fn work() -> Str { \"candidate\" }"));
    assert_eq!(fixture.session.stored().unwrap(), 14);
}

#[test]
fn a_session_takes_at_most_16_targets() {
    let mut store = CandidateStore::new(KEY);
    let propose_tool = |store: &mut CandidateStore, name: &str| {
        let rationale = Rationale::new(HYPOTHESIS, PREDICTED).unwrap();
        store.propose_tool(name, "pub tool label() -> Int { 1 }", rationale)
    };
    let propose_overlay = |store: &mut CandidateStore, name: &str| {
        let qualified = format!("user:{name}");
        let (program, summary) = compile_of(&registry_of(name, BASE), &qualified);
        let document = format!(
            r#"{{"package":"{qualified}","base_closure_hash":"{}","values":{{"STEPS":17}}}}"#,
            program.packages[0].closure_hash_hex(),
        );
        let base = Version {
            program: &program,
            package: 0,
            summary: &summary,
        };
        let rationale = Rationale::new(HYPOTHESIS, PREDICTED).unwrap();
        store.propose_overlay(base, &document, rationale)
    };
    for letter in 'a'..='l' {
        propose_tool(&mut store, &format!("tool_{letter}")).unwrap();
    }
    for letter in 'a'..='d' {
        propose_overlay(&mut store, &format!("app_{letter}")).unwrap();
    }
    assert_eq!(store.stored(), 16);
    let result = propose_overlay(&mut store, "app_e");
    assert!(matches!(result, Err(CandidateError::NameLimit)));
    let result = propose_tool(&mut store, "tool_m");
    assert!(matches!(result, Err(CandidateError::NameLimit)));
    assert_eq!(store.stored(), 16);
}

#[test]
fn a_session_runs_at_most_64_checks_that_end_in_a_refusal() {
    let published = registry(BASE);
    let canaries = Cell::new(0);
    let mut store = CandidateStore::new(KEY);
    let propose = |store: &mut CandidateStore| {
        store.propose_patch(
            &published,
            &MemoryRegistry::new(),
            &Proposal {
                name: "user:app",
                base_version: "1.0.0",
                ops: &[PatchOp {
                    at: "fn work",
                    replace: "fn work() -> Str { \"candidate\" }",
                }],
            },
            &BTreeSet::new(),
            |_| {
                canaries.set(canaries.get() + 1);
                false
            },
            Rationale::new(HYPOTHESIS, PREDICTED).unwrap(),
        )
    };
    for _ in 0..64 {
        let result = propose(&mut store);
        assert!(matches!(
            result,
            Err(CandidateError::Patch(Refusal::Canary))
        ));
    }
    let result = propose(&mut store);
    assert!(matches!(result, Err(CandidateError::RefusalLimit)));
    assert_eq!(canaries.get(), 64);
    assert_eq!(store.stored(), 0);
}

#[test]
fn every_kind_of_refused_proposal_counts_towards_the_session_limit() {
    let fixture = Fixture::new(KEY, |authority| authority.canary_passes = false);
    let accepted = fixture.propose(&overlay(17));
    // A tool with a bad name, an overlay outside the range and a patch the canary refuses.
    let refused = [
        tool("Not A Name"),
        overlay(400),
        patch("fn work() -> Str { \"a\" }"),
    ];
    for index in 0..64 {
        let operation = &refused[index % refused.len()];
        let error = fixture.operate(operation).unwrap_err();
        assert_eq!(message(error), "candidate proposal was refused");
        // An accepted proposal does not count.
        if index < 20 {
            assert_eq!(fixture.propose(&overlay(17)), accepted);
        }
    }
    for operation in [overlay(18), tool("candidate_tool"), overlay(17)] {
        let error = fixture.assert_refused(&fixture.frame, &operation, "after 64 refusals");
        assert_eq!(
            message(error),
            "too many candidate proposals were refused, so this session accepts no more",
        );
    }
    // The candidates it holds stay available.
    assert_eq!(fixture.read(accepted), r#"{"status":"pending"}"#);
}

const VERDICTS_READ: &str = "this session has read as many held-out verdicts as its host allows";

#[test]
fn a_session_reads_a_limited_number_of_held_out_verdicts() {
    let fixture = Fixture::new(KEY, |_| {});
    let ids: Vec<_> = (4..14)
        .map(|steps| fixture.propose(&overlay(steps)))
        .collect();
    let (pending, evaluated) = ids.split_last().unwrap();
    for &id in evaluated {
        fixture.evaluate(id, 8);
    }
    assert_eq!(DEFAULT_VERDICT_READS, 8);
    let (allowed, over) = evaluated.split_at(DEFAULT_VERDICT_READS);
    for &id in allowed {
        // A pending answer and a repeated read tell nothing new, so they are free.
        assert_eq!(fixture.read(*pending), r#"{"status":"pending"}"#);
        for _ in 0..2 {
            assert_eq!(
                fixture.read(id),
                r#"{"status":"evaluated","improved":true}"#
            );
        }
    }
    assert_eq!(fixture.session.verdicts_read().unwrap(), 8);
    assert_eq!(over.len(), 1);
    let error = fixture.assert_refused(&fixture.frame, &status(over[0]), "the 9th verdict");
    assert_eq!(message(error), VERDICTS_READ);
    assert_eq!(fixture.session.verdicts_read().unwrap(), 8);
    assert_eq!(
        fixture.read(allowed[0]),
        r#"{"status":"evaluated","improved":true}"#
    );
}

#[test]
fn the_host_sets_how_many_verdicts_a_session_reads() {
    for limit in [0, 1] {
        let store = CandidateStore::new(KEY).with_verdict_reads(limit);
        let fixture = Fixture::with_store(store, |_| {});
        let ids = [4, 5].map(|steps| fixture.propose(&overlay(steps)));
        for id in ids {
            // As many passing cases as the base is not an improvement.
            fixture.evaluate(id, 7);
        }
        for &id in &ids[..limit] {
            assert_eq!(
                fixture.read(id),
                r#"{"status":"evaluated","improved":false}"#
            );
        }
        let error = fixture.assert_refused(&fixture.frame, &status(ids[limit]), "over the limit");
        assert_eq!(message(error), VERDICTS_READ);
    }
}
