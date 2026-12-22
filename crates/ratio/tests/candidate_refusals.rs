//! Refused candidate operations store nothing and leave the published harness alone.

mod candidate_support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use candidate_support::{
    BASE, HYPOTHESIS, HarnessSelection, KEY, PREDICTED, TestAuthority, driver, host_for, registry,
    run_fixture,
};
use ratio::candidate::session::CandidateSession;
use ratio::candidate::{CandidateError, CandidateId, CandidateStore, Rationale, SessionKey};
use ratio::frame::FrameCtx;
use ratio::host::{HostError, OpFamily, Operation};
use ratio::interp::trusted_patch::{MAX_PATCH_BYTES, PatchOp, Proposal, Refusal};
use ratio::{Labels, MemoryRegistry, ScriptedHost, Value};

/// A session, the harness it may propose changes to, and a frame its host recorded.
struct Fixture {
    live: Arc<HarnessSelection>,
    session: Arc<CandidateSession<TestAuthority>>,
    host: Arc<ScriptedHost>,
    frame: FrameCtx,
}

impl Fixture {
    fn new(key: SessionKey, configure: impl FnOnce(&mut TestAuthority)) -> Self {
        let live = HarnessSelection::new();
        let driver = driver();
        let mut authority = TestAuthority::new(&live, &driver);
        configure(&mut authority);
        let session = Arc::new(CandidateSession::new(authority, key));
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
    fixture.assert_refused(&fixture.frame, &overlay(35), "the 33rd proposal");
    fixture.propose(&tool("candidate_tool"));
}

#[test]
fn a_session_takes_at_most_16_targets() {
    let fixture = Fixture::new(KEY, |_| {});
    for letter in 'a'..='p' {
        fixture.propose(&tool(&format!("tool_{letter}")));
    }
    assert_eq!(fixture.session.stored().unwrap(), 16);
    fixture.assert_refused(&fixture.frame, &tool("tool_q"), "the 17th tool target");
    fixture.assert_refused(&fixture.frame, &overlay(17), "the 17th target");
    assert_eq!(fixture.session.stored().unwrap(), 16);
}
