//! Candidate IDs across a crash and resume, and between sessions.

mod candidate_support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use candidate_support::{HarnessSelection, KEY, TestAuthority, driver, host_for};
use ratio::candidate::session::CandidateSession;
use ratio::candidate::{CandidateId, Change, SessionKey};
use ratio::tape::{RecordMode, RecordOptions, TapeError};
use ratio::{
    CancelToken, Limits, Outcome, Prepared, Resolver, ResumeOptions, ScriptedHost, TapeHost,
    TapeSink,
};

const REDACTION: [u8; 32] = [9; 32];

struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct NoInFlightCalls;
impl Resolver for NoInFlightCalls {}

/// Run the driver's overlay and patch proposals and return their IDs.
fn propose_in_turn(
    program: &Arc<Prepared>,
    host: &ScriptedHost,
    tape: &Arc<TapeHost>,
) -> [CandidateId; 2] {
    host.load(program);
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "propose_in_turn").unwrap(),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        tape.clone(),
    )
    .unwrap()
    .with_tape(tape.clone());
    let outcome = ratio::block_on(evaluation).outcome;
    let Outcome::Returned(value) = outcome else {
        panic!("{outcome:?}")
    };
    let (first, second) = value.as_text().unwrap().split_once(' ').unwrap();
    [first, second].map(|id| CandidateId(id.parse().unwrap()))
}

fn session(
    live: &Arc<HarnessSelection>,
    program: &Arc<Prepared>,
    key: SessionKey,
) -> Arc<CandidateSession<TestAuthority>> {
    Arc::new(CandidateSession::new(
        TestAuthority::new(live, program),
        key,
    ))
}

#[test]
fn a_recorded_id_never_names_another_candidate_after_a_resume() {
    let live = HarnessSelection::new();
    let program = driver();
    let original = session(&live, &program, KEY);
    let original_host = host_for(&original);
    let recording = Arc::new(TapeHost::record(
        original_host.clone(),
        RecordOptions::new(REDACTION).unwrap(),
    ));
    let [overlay, patch] = propose_in_turn(&program, &original_host, &recording);
    assert_ne!(overlay, patch);

    // The crash comes after the overlay's ID is recorded and before the patch is proposed.
    let recorded = recording.tape();
    let lines: Vec<_> = recorded.lines().collect();
    let first_answer = lines
        .iter()
        .position(|line| line.starts_with("{\"e\":"))
        .expect("the overlay proposal has a recorded answer");
    let prefix = &lines[..=first_answer];

    for (key, same_key) in [(KEY, true), (SessionKey::new([8; 32]), false)] {
        let resumed = session(&live, &program, key);
        let resumed_host = host_for(&resumed);
        let journal = Journal(Mutex::new(
            prefix.iter().map(|line| (*line).to_owned()).collect(),
        ));
        let tape = Arc::new(
            TapeHost::resume(
                resumed_host.clone(),
                &prefix.join("\n"),
                ResumeOptions {
                    redaction_key: REDACTION,
                    mode: RecordMode::Default,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: None,
                },
                Arc::new(journal),
                Arc::new(NoInFlightCalls),
            )
            .expect("the prefix can resume"),
        );
        let [recorded_overlay, new_patch] = propose_in_turn(&program, &resumed_host, &tape);

        // The new session holds only the patch, and the recorded ID does not name it.
        assert_eq!(recorded_overlay, overlay);
        assert_ne!(new_patch, overlay);
        assert_eq!(resumed.stored().unwrap(), 1);
        assert!(resumed.review(overlay).unwrap().is_none());
        let stored = resumed.review(new_patch).unwrap().unwrap();
        assert!(matches!(stored.change(), Change::Patch { .. }));
        assert_eq!(new_patch == patch, same_key);
    }
}
