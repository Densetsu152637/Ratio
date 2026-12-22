use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use ratio_eval::host::NoHost;
use ratio_eval::tape::{
    RecordMode, Resolver, ResumeError, ResumeOptions, TapeError, TapeHost, TapeSink,
};

const DENIED: &str = "turn/with@s1#0/e2#0";
const OTHER: &str = "turn/with@s1#0/e3#0";
const LIMITER: &str = "turn/with@s1#0";

struct UnusedJournal;

impl Resolver for UnusedJournal {}

impl TapeSink for UnusedJournal {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        panic!("prefix verification must not append");
    }
}

fn load(events: &[&str]) -> Result<TapeHost, ResumeError> {
    let ir = ratio_ir::IR_VERSION;
    let seed = "0".repeat(64);
    let mut prefix = format!(
        concat!(
            r#"{{"tape":10,"ir":{ir},"mode":"default","headless":false,"seed":"{seed}","root":"turn","caps":{{}},"width":16}}"#,
            "\n",
            r#"{{"seq":1,"ev":"frame","path":"{limiter}","parent":"turn","caps":{{}},"width":16}}"#,
        ),
        ir = ir,
        seed = seed,
        limiter = LIMITER,
    );
    for (index, event) in events.iter().enumerate() {
        write!(prefix, "\n{{\"seq\":{},{event}}}", index + 2).expect("write event into the prefix");
    }
    TapeHost::resume(
        Arc::new(NoHost),
        &prefix,
        ResumeOptions {
            redaction_key: [3; 32],
            mode: RecordMode::Default,
            since_start: Duration::ZERO,
            limit: None,
            permute: None,
        },
        Arc::new(UnusedJournal),
        Arc::new(UnusedJournal),
    )
}

fn refusal(limiter: &str) -> String {
    format!(r#""ev":"agent_refuse","key":"{DENIED}","limiter":"{limiter}""#)
}

fn reparent(key: &str) -> String {
    format!(r#""ev":"reparent","key":"{key}","owner":"turn""#)
}

fn issue(key: &str) -> String {
    format!(r#""ev":"issue","key":"{key}","b":"agents.spawn_as""#)
}

fn rejects(events: &[&str], evidence: &[&str]) {
    let error = load(events).expect_err("invalid agent refusal prefix");
    let ResumeError::Tape(TapeError(message)) = error else {
        panic!("expected a tape validation error for {events:?}, got {error}");
    };
    for &fragment in evidence {
        assert!(
            message.contains(fragment),
            "expected {fragment:?} for {events:?}, got {message}"
        );
    }
}

#[test]
fn a_refusal_is_terminal_and_leaves_other_calls_open() {
    let denied = refusal(LIMITER);
    let pending = issue(OTHER);
    let tape = load(&[&denied, &pending]).expect("valid refusal and unrelated issue");
    assert_eq!(tape.open_calls(), [OTHER]);
}

#[test]
fn a_refusal_conflicts_with_reparenting_in_either_order() {
    let denied = refusal(LIMITER);
    let unrelated = reparent(OTHER);
    let tape = load(&[&denied, &unrelated]).expect("unrelated reparent is allowed");
    assert_eq!(tape.open_calls(), [OTHER]);
    let reservation = format!("{DENIED}~1");
    for key in [DENIED, reservation.as_str()] {
        let drain = reparent(key);
        for events in [
            [denied.as_str(), drain.as_str()],
            [drain.as_str(), denied.as_str()],
        ] {
            rejects(
                &events,
                &["`reparent`", key, "conflicts with an agent refusal"],
            );
        }
    }
}

#[test]
fn a_refusal_cannot_share_an_issued_key_in_either_order() {
    let denied = refusal(LIMITER);
    let issued = issue(DENIED);
    for events in [
        [denied.as_str(), issued.as_str()],
        [issued.as_str(), denied.as_str()],
    ] {
        rejects(
            &events,
            &["`issue`", DENIED, "conflicts with an agent refusal"],
        );
    }
}

#[test]
fn a_refusal_cannot_be_recorded_twice() {
    let denied = refusal(LIMITER);
    rejects(&[&denied, &denied], &["duplicate agent refusal", DENIED]);
}

#[test]
fn a_refusal_must_name_an_open_limiter() {
    let unknown = "turn/with@s9#0";
    let denied = refusal(unknown);
    rejects(
        &[&denied],
        &[
            "agent refusal limiter",
            unknown,
            "is not an opened ancestor",
        ],
    );
}
