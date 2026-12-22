use std::sync::Arc;
use std::time::Duration;

use super::{Event, Loaded, RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions};
use super::{Tape, TapeError, TapeHost, TapeSink, index};
use crate::frame::{FrameCtx, FrameKind, FrameOrigin, Ledgers, Scope, Settings};
use crate::host::{EffectCtx, EffectKey, Host, NoHost, OpFamily, Operation};
use crate::scripted::ScriptedHost;
use crate::{CancelToken, block_on};

struct ResumeJournal;

impl Resolver for ResumeJournal {}

impl TapeSink for ResumeJournal {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}

fn root_frame() -> FrameCtx {
    let scope = Scope::session();
    let (ledgers, node) = Ledgers::new(scope.budget, scope.width.max(1));
    FrameCtx {
        origin: FrameOrigin::Session,
        path: Arc::from("turn"),
        parent: None,
        kind: FrameKind::Entry,
        harness: Arc::from("turn"),
        scope: Arc::new(scope),
        ledgers,
        node,
        settings: Arc::new(Settings::default()),
        main_system: None,
    }
}

#[test]
fn interrupted_resume_reports_the_supplied_hosts_typed_capability() {
    let frame = root_frame();
    let recording = TapeHost::record(Arc::new(NoHost), RecordOptions::new([1; 32]).unwrap());
    recording.turn_start([0; 32], &frame);

    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let resumed = TapeHost::resume(
        host,
        &recording.tape(),
        ResumeOptions {
            redaction_key: [1; 32],
            mode: RecordMode::Default,
            since_start: Duration::ZERO,
            limit: None,
            permute: None,
        },
        Arc::new(ResumeJournal),
        Arc::new(ResumeJournal),
    )
    .unwrap();
    assert!(resumed.resuming());
    assert!(resumed.offers_typed_agent_reports());

    resumed.turn_start([0; 32], &frame);
    resumed.switch_live().unwrap();

    assert!(!resumed.replaying());
    assert!(resumed.offers_typed_agent_reports());
}

#[test]
fn a_missing_protected_operation_marks_lenient_replay_diverged() {
    for builtin in [
        "agents.spawn_as",
        "agents.reports_available",
        "agents.delegate",
    ] {
        let mut loaded = Loaded {
            events: vec![Event::Issue {
                key: "turn/e1#0".to_owned(),
                builtin: "agents.reports_available".to_owned(),
            }],
            ..Loaded::default()
        };
        index(&mut loaded);
        let replay = Arc::new(TapeHost::replay_loaded(
            Arc::new(NoHost),
            loaded,
            ReplayOptions {
                lenient: true,
                ..ReplayOptions::default()
            },
            None,
            false,
        ));
        let effect = EffectCtx {
            key: EffectKey {
                frame: Arc::from("turn"),
                branch: Arc::from(""),
                site: ([0; 32], 1),
                occurrence: 1,
            },
            cancel: CancelToken::new(),
            deadline: None,
            compactor: crate::host::CompactorMeter::default(),
        };
        let op = Operation {
            family: OpFamily::Agents,
            builtin: Arc::from(builtin),
            args: Vec::new(),
            rendered: Vec::new(),
            secret: false,
        };

        assert!(block_on(Arc::clone(&replay).operate(root_frame(), effect, op)).is_err());
        let divergence = replay.divergence().unwrap();
        assert!(divergence.contains(builtin));
        assert!(divergence.contains("turn/e1#1"));
    }
}
