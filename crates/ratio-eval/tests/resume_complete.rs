use std::sync::Arc;
use std::time::Duration;

use ratio_eval::host::NoHost;
use ratio_eval::tape::{
    RecordMode, Resolver, ResumeError, ResumeOptions, Tape, TapeError, TapeHost, TapeSink,
};

struct Unused;
impl Resolver for Unused {}
impl TapeSink for Unused {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        panic!("complete replay must not write a journal")
    }
}

fn load(body: &str) -> Result<TapeHost, ResumeError> {
    let ir = ratio_ir::IR_VERSION;
    let seed = "0".repeat(64);
    let text = format!(
        r#"{{"tape":10,"ir":{ir},"mode":"default","headless":false,"seed":"{seed}","caps":{{"wall":1}}}}
{body}
{{"end":"{seed}"}}"#,
    );
    TapeHost::resume(
        Arc::new(NoHost),
        &text,
        ResumeOptions {
            // These options apply to writeable prefixes only.
            since_start: Duration::from_secs(1),
            mode: RecordMode::Full,
            limit: Some(0),
            redaction_key: [0; 32],
            permute: None,
        },
        Arc::new(Unused),
        Arc::new(Unused),
    )
}

#[test]
fn complete_tape_uses_strict_replay_even_after_wall_downtime() {
    let tape = load("").expect("structurally complete tape");
    assert!(tape.replaying());
    assert!(!tape.resuming());
    assert!(!tape.live());
    assert!(!tape.resumable());
    assert_eq!(tape.open_calls(), [] as [String; 0]);
    assert!(tape.resume_resolver().is_none());
    assert_eq!(tape.elapsed_before(), Duration::ZERO);
    assert!(tape.switch_live().is_err());
}

#[test]
fn complete_mode_rejects_an_open_issue() {
    let open_issue = r#"{"seq":1,"ev":"issue","key":"turn/e1#0","b":"agents.spawn"}"#;
    assert!(matches!(load(open_issue), Err(ResumeError::Tape(_))));
}
