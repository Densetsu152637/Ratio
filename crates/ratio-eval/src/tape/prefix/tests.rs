use std::collections::HashMap;

use super::{OpenCall, RecordMode, load_prefix};
use crate::tape::{Loaded, Verification, verify};

const ISSUE: &str = r#"{"seq":1,"ev":"issue","key":"turn/e1#0","b":"agents.spawn"}"#;
const RESUME: &str = r#"{"seq":2,"ev":"resume","us":0}"#;
const REISSUED: &str = r#"{"seq":3,"ev":"interrupted","key":"turn/e1#0","how":"reissued"}"#;
const SECOND_ISSUE: &str = r#"{"seq":4,"ev":"issue","key":"turn/e1#0","b":"agents.spawn"}"#;
const ENTRY: &str = r#"{"e":"turn/e1#0","q":"x","v":["u"]}"#;

fn tape(lines: &[&str]) -> String {
    let ir = ratio_ir::IR_VERSION;
    let seed = "0".repeat(64);
    let header =
        format!(r#"{{"tape":10,"ir":{ir},"mode":"default","headless":false,"seed":"{seed}"}}"#);
    std::iter::once(header.as_str())
        .chain(lines.iter().copied())
        .collect::<Vec<_>>()
        .join("\n")
}

fn complete(loaded: &Loaded) -> Result<Vec<OpenCall>, String> {
    verify(loaded, &mut HashMap::new(), Verification::Complete)
}

#[test]
fn valid_reissue_prefixes_keep_the_latest_verified_write_ahead_sequence() {
    let events = [ISSUE, RESUME, REISSUED, SECOND_ISSUE, ENTRY];
    for cut in 0..=events.len() {
        let prefix = load_prefix(&tape(&events[..cut]), RecordMode::Default).expect("valid prefix");
        assert_eq!(prefix.last_sequence, (cut as u64).min(4));
        if cut == 0 || cut == events.len() {
            assert!(prefix.open_calls.is_empty());
        } else {
            assert_eq!(
                prefix.open_calls,
                [OpenCall {
                    key: "turn/e1#0".to_owned(),
                    admitted_since_wait: 0,
                    issue_sequence: match cut {
                        3 => None,
                        4 => Some(4),
                        _ => Some(1),
                    },
                    reparented: false,
                }]
            );
            assert!(complete(&prefix.loaded).is_err(), "cut {cut} is open");
        }
    }
}

#[test]
fn a_held_admission_is_open_without_issue_evidence() {
    let admit = r#"{"seq":1,"ev":"admit","key":"turn/e1#0","frame":"turn","held":{"tokens":0,"cost":0,"steps":0,"model_calls":0,"tool_calls":1},"max":null}"#;
    let prefix = load_prefix(&tape(&[admit]), RecordMode::Default).expect("valid admission");
    assert_eq!(
        prefix.open_calls,
        [OpenCall {
            key: "turn/e1#0".to_owned(),
            admitted_since_wait: 1,
            issue_sequence: None,
            reparented: false,
        }]
    );
    assert!(complete(&prefix.loaded).is_err());
}

#[test]
fn prefix_verification_rejects_corruption_and_incompatible_headers() {
    let without_reservation = r#"{"seq":1,"ev":"complete","key":"turn/e1#0","actual":{"tokens":0,"cost":0,"steps":0,"model_calls":0,"tool_calls":0}}"#;
    let missing_body = r#"{"e":"turn/e1#0","q":"x","b":"missing"}"#;
    let cases = [
        (tape(&[ISSUE, SECOND_ISSUE]), "not numbered in order"),
        (tape(&[ENTRY]), "no `admit` or `issue`"),
        (
            tape(&[
                ISSUE,
                RESUME,
                &REISSUED.replace("reissued", "answered"),
                &RESUME.replace("2", "4"),
                &REISSUED.replace("3", "5"),
                ENTRY,
            ]),
            "has no new `admit` or `issue`",
        ),
        (
            tape(&[ISSUE, RESUME, REISSUED, ENTRY]),
            "has no new `admit` or `issue`",
        ),
        (
            tape(&[ISSUE, RESUME, &SECOND_ISSUE.replace("4", "3")]),
            "issued twice",
        ),
        (
            tape(&[
                ISSUE,
                RESUME,
                &REISSUED.replace("reissued", "failed"),
                ENTRY,
            ]),
            "ToolFailed",
        ),
        (
            tape(&[without_reservation]),
            "completed without an admission",
        ),
        (tape(&[ISSUE, missing_body]), "missing"),
        (tape(&[r#"{"truncated":true}"#]), "size limit"),
        (tape(&[r#"{"end":"complete"}"#]), "complete"),
        (tape(&[r#"{"seq":1"#]), "line 2"),
        (
            tape(&[]).replace("\"tape\":10", "\"tape\":9"),
            "cannot be resumed",
        ),
        (
            tape(&[]).replace("\"headless\":false", "\"headless\":true"),
            "non-headless",
        ),
        (
            tape(&[]).replace("\"mode\":\"default\"", "\"mode\":\"full\""),
            "default mode",
        ),
    ];
    for (text, expected) in cases {
        let reason = load_prefix(&text, RecordMode::Default)
            .err()
            .expect("refused")
            .to_string();
        assert!(
            reason.contains(expected),
            "expected {expected:?}, got {reason:?}"
        );
    }
}
