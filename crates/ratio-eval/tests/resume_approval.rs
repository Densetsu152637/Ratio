//! Approval consent can be reused only for the exact request rebuilt during resume.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{ApprovalRequest, EffectKey, Host};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    ApprovalResolution, RecordMode, RecordOptions, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Finished, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [7; 32];
const SOURCE: &str = r#"
fn main(input: Secret<Str>) -> Str {
  declassify(input, because: "share the requested text")
}
"#;

struct Sink;

impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

struct Journal(String);

impl Resolver for Journal {
    fn approval(
        &self,
        _: &FrameCtx,
        _: &EffectKey,
        _: &ApprovalRequest,
        q: &str,
        recorded: bool,
    ) -> ApprovalResolution {
        if recorded && q == self.0 {
            ApprovalResolution::Honour
        } else {
            ApprovalResolution::AskLive
        }
    }
}

fn run(
    program: &Arc<Prepared>,
    inner: &ScriptedHost,
    tape: &Arc<TapeHost>,
    input: &str,
) -> Finished {
    inner.load(program);
    let session = inner.session();
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").unwrap(),
        vec![support::secret(input)],
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .unwrap()
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(evaluation))
}

#[test]
fn resume_binds_declassification_to_the_value_as_well_as_the_reason() {
    let program = support::prepared(SOURCE);
    let recording_host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    recording_host.approval(true);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&recording_host) as Arc<dyn Host>,
        RecordOptions::new(KEY).unwrap(),
    ));
    let finished = run(&program, &recording_host, &recording, "original");
    assert!(matches!(finished.outcome, Outcome::Returned(_)));
    let text = recording.tape();
    let entry = text
        .lines()
        .find(|line| line.starts_with("{\"e\":"))
        .unwrap();
    let digest = entry
        .split("\"q\":\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    let answered_prefix = text
        .lines()
        .take_while(|line| !line.starts_with("{\"end\":"))
        .collect::<Vec<_>>()
        .join("\n");

    let pending_prefix = text
        .lines()
        .take_while(|line| *line != entry)
        .collect::<Vec<_>>()
        .join("\n");
    for (prefix, input, expected_prompts, honoured) in [
        (answered_prefix.as_str(), "original", 0, true),
        (answered_prefix.as_str(), "changed", 1, false),
        (pending_prefix.as_str(), "original", 1, false),
    ] {
        let live_host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        live_host.approval(true);
        let resumed = Arc::new(
            TapeHost::resume(
                Arc::clone(&live_host) as Arc<dyn Host>,
                prefix,
                ResumeOptions {
                    redaction_key: KEY,
                    mode: RecordMode::Default,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: None,
                },
                Arc::new(Sink),
                Arc::new(Journal(digest.to_owned())),
            )
            .unwrap(),
        );
        let finished = run(&program, &live_host, &resumed, input);
        assert_eq!(live_host.asked().len(), expected_prompts);
        let joined = resumed.tape();
        assert_eq!(joined.contains("\"ev\":\"honoured\""), honoured, "{joined}");
        if input == "original" {
            let Outcome::Returned(value) = finished.outcome else {
                panic!("the identical declassification did not resume: {joined}");
            };
            assert_eq!(ratio_eval::to_json_text(&program, &value), r#""original""#);
            assert!(resumed.live(), "{joined}");
        } else {
            let Outcome::Raised(error) = finished.outcome else {
                panic!("the changed declassification did not diverge: {joined}");
            };
            assert_eq!(error.kind(&program), "Replay");
        }
    }
}
