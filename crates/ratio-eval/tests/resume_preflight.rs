use std::sync::Arc;
use std::time::Duration;

use ratio_eval::host::NoHost;
use ratio_eval::tape::{
    RecordMode, Resolver, ResumeError, ResumeOptions, Tape, TapeError, TapeHost, TapeSink,
};

struct UnusedSink;
impl TapeSink for UnusedSink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        panic!("preflight must not append");
    }
}

struct UnusedResolver;
impl Resolver for UnusedResolver {}

fn prefix(wall: u64, lines: &[&str]) -> String {
    let ir = ratio_ir::IR_VERSION;
    let seed = "0".repeat(64);
    let header = format!(
        r#"{{"tape":10,"ir":{ir},"mode":"default","headless":false,"seed":"{seed}","caps":{{"wall":{wall}}}}}"#
    );
    std::iter::once(header.as_str())
        .chain(lines.iter().copied())
        .collect::<Vec<_>>()
        .join("\n")
}

fn opts() -> ResumeOptions {
    ResumeOptions {
        redaction_key: [3; 32],
        mode: RecordMode::Default,
        since_start: Duration::ZERO,
        limit: None,
        permute: None,
    }
}

fn load(prefix: &str, options: ResumeOptions) -> Result<TapeHost, ResumeError> {
    TapeHost::resume(
        Arc::new(NoHost),
        prefix,
        options,
        Arc::new(UnusedSink),
        Arc::new(UnusedResolver),
    )
}

#[test]
fn stages_a_verified_prefix_without_activating_it() {
    let issue = r#"{"seq":1,"ev":"issue","key":"turn/e1#0","b":"agents.spawn"}"#;
    let text = prefix(10, &[issue]);
    let host = load(&text, opts()).expect("valid prefix");
    assert_eq!(host.open_calls(), ["turn/e1#0"]);
    assert_eq!(host.tape(), text);
    assert!(!host.live());
    assert!(host.resuming());
    assert_eq!(host.first_unreached().as_deref(), Some("issue turn/e1#0"));
    assert!(host.switch_live().is_err());
}

#[test]
fn uses_the_larger_of_downtime_and_recorded_wall_time() {
    let wall = Duration::from_micros(10);
    let downtime = ResumeOptions {
        since_start: wall,
        ..opts()
    };
    assert_eq!(
        load(&prefix(10, &[]), downtime).unwrap_err(),
        ResumeError::TimeRanOut { wall, origin: wall }
    );
    let timer = r#"{"seq":1,"ev":"timer","branch":"turn","scope":1,"us":11}"#;
    assert_eq!(
        load(&prefix(10, &[timer]), opts()).unwrap_err(),
        ResumeError::TimeRanOut {
            wall,
            origin: Duration::from_micros(11),
        }
    );
}

#[test]
fn classifies_bad_options_and_corrupt_prefixes_separately() {
    let text = prefix(10, &[]);
    let bad_key = ResumeOptions {
        redaction_key: [0; 32],
        ..opts()
    };
    assert!(matches!(
        load(&text, bad_key),
        Err(ResumeError::Unresumable(_))
    ));
    let wrong_mode = ResumeOptions {
        mode: RecordMode::Full,
        ..opts()
    };
    assert!(matches!(
        load(&text, wrong_mode),
        Err(ResumeError::Unresumable(_))
    ));
    let max = ResumeOptions {
        limit: Some(text.len() - 1),
        ..opts()
    };
    assert!(matches!(load(&text, max), Err(ResumeError::Unresumable(_))));
    let corrupt = r#"{"seq":4,"ev":"issue","key":"turn/e1#0","b":"agents.spawn"}"#;
    assert!(matches!(
        load(&prefix(10, &[corrupt]), opts()),
        Err(ResumeError::Tape(_))
    ));
}
