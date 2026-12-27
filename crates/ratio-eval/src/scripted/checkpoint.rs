//! Fixture state retained when a test host is rebuilt at a tape cut.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::commitments::store::Store;
use crate::host::{ModelCard, TokenLogprob, Usage, WallClock};
use crate::labels::Labels;
use crate::value::Value;

use super::{Scripted, ScriptedHost, StreamEnding, ToolSpec, lock};

/// Cut-local scripted answers and fixture state, shared when a cut is cloned.
#[derive(Clone)]
pub(crate) struct ScriptCheckpoint(Arc<FixtureState>);

#[allow(clippy::struct_excessive_bools, reason = "independent host controls")]
struct FixtureState {
    tools: HashMap<String, ToolSpec>,
    replies: Arc<VecDeque<Arc<Scripted>>>,
    script_failures: Vec<String>,
    cards: HashMap<String, ModelCard>,
    ops: HashMap<String, VecDeque<Result<Value, String>>>,
    compactions: HashMap<String, VecDeque<Vec<Usage>>>,
    commitments: Store,
    settings: HashMap<(String, String), Value>,
    approvals: VecDeque<bool>,
    secret_paths: Vec<String>,
    sequence: HashMap<String, usize>,
    session_allowed: HashSet<String>,
    conversation_labels: HashMap<u64, Labels>,
    denied: HashSet<String>,
    streams: VecDeque<(Vec<String>, Option<Usage>, StreamEnding)>,
    tokens: VecDeque<Vec<TokenLogprob>>,
    stopping: bool,
    jitter: u64,
    rogue: bool,
    frozen: bool,
    instant: bool,
    count_fails: bool,
    lax_decoding: u8,
    strict: bool,
    wall: i64,
    no_ratio_tools: bool,
    no_typed_agent_reports: bool,
    no_context_policy: bool,
    images: bool,
}

impl ScriptedHost {
    /// Reads the fixture clock for resume bookkeeping without consuming the next sample.
    pub(crate) fn peek_wall_clock(&self) -> WallClock {
        WallClock {
            utc_micros: self.wall.load(Ordering::SeqCst),
            offset_minutes: 0,
        }
    }

    /// Captures scripted inputs and their progress at the current tape cut.
    pub(crate) fn checkpoint(&self) -> ScriptCheckpoint {
        let state = lock(&self.st);
        ScriptCheckpoint(Arc::new(FixtureState {
            tools: state.tools.clone(),
            replies: Arc::clone(&state.replies),
            script_failures: state.script_failures.clone(),
            cards: state.cards.clone(),
            ops: state.ops.clone(),
            compactions: state.compactions.clone(),
            commitments: state.commitments.clone(),
            settings: state.settings.clone(),
            approvals: state.approvals.clone(),
            secret_paths: state.secret_paths.clone(),
            sequence: state.sequence.clone(),
            session_allowed: state.session_allowed.clone(),
            conversation_labels: state.conversation_labels.clone(),
            denied: state.denied.clone(),
            streams: state.streams.clone(),
            tokens: state.tokens.clone(),
            stopping: self.stopping.load(Ordering::SeqCst),
            jitter: self.jitter.load(Ordering::Relaxed),
            rogue: self.rogue.load(Ordering::SeqCst),
            frozen: self.frozen.load(Ordering::SeqCst),
            instant: self.instant.load(Ordering::SeqCst),
            count_fails: self.count_fails.load(Ordering::SeqCst),
            lax_decoding: self.lax_decoding.load(Ordering::SeqCst),
            strict: self.strict.load(Ordering::SeqCst),
            wall: self.wall.load(Ordering::SeqCst),
            no_ratio_tools: self.no_ratio_tools.load(Ordering::SeqCst),
            no_typed_agent_reports: self.no_typed_agent_reports.load(Ordering::SeqCst),
            no_context_policy: self.no_context_policy.load(Ordering::SeqCst),
            images: self.images.load(Ordering::SeqCst),
        }))
    }

    /// Restores fixture state on a fresh host loaded with the same program, scope and seed.
    /// The evaluator reopens frames, and pending work has to resolve through the tape.
    pub(crate) fn restore_checkpoint(&self, checkpoint: &ScriptCheckpoint) {
        let snapshot = &checkpoint.0;
        let mut state = lock(&self.st);
        state.tools.clone_from(&snapshot.tools);
        state.replies.clone_from(&snapshot.replies);
        state.script_failures.clone_from(&snapshot.script_failures);
        state.cards.clone_from(&snapshot.cards);
        state.ops.clone_from(&snapshot.ops);
        state.compactions.clone_from(&snapshot.compactions);
        state.commitments.clone_from(&snapshot.commitments);
        state.settings.clone_from(&snapshot.settings);
        state.approvals.clone_from(&snapshot.approvals);
        state.secret_paths.clone_from(&snapshot.secret_paths);
        state.sequence.clone_from(&snapshot.sequence);
        state.session_allowed.clone_from(&snapshot.session_allowed);
        state
            .conversation_labels
            .clone_from(&snapshot.conversation_labels);
        state.denied.clone_from(&snapshot.denied);
        state.streams.clone_from(&snapshot.streams);
        state.tokens.clone_from(&snapshot.tokens);
        self.stopping.store(snapshot.stopping, Ordering::SeqCst);
        self.jitter.store(snapshot.jitter, Ordering::Relaxed);
        self.rogue.store(snapshot.rogue, Ordering::SeqCst);
        self.frozen.store(snapshot.frozen, Ordering::SeqCst);
        self.instant.store(snapshot.instant, Ordering::SeqCst);
        self.count_fails
            .store(snapshot.count_fails, Ordering::SeqCst);
        self.lax_decoding
            .store(snapshot.lax_decoding, Ordering::SeqCst);
        self.strict.store(snapshot.strict, Ordering::SeqCst);
        self.wall.store(snapshot.wall, Ordering::SeqCst);
        self.images.store(snapshot.images, Ordering::SeqCst);
        self.no_ratio_tools
            .store(snapshot.no_ratio_tools, Ordering::SeqCst);
        self.no_typed_agent_reports
            .store(snapshot.no_typed_agent_reports, Ordering::SeqCst);
        self.no_context_policy
            .store(snapshot.no_context_policy, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Scope;
    use crate::frame::stack::FrameStack;
    use crate::host::{
        ApprovalKind, ApprovalRequest, ConvId, EffectCtx, EffectKey, Host, Labelled, OpFamily,
        Operation,
    };
    use crate::machine::CancelToken;

    fn approval() -> ApprovalRequest {
        ApprovalRequest {
            kind: ApprovalKind::Request,
            summary: Labelled::plain("synthetic approval".to_owned()),
            detail: None,
        }
    }

    #[test]
    fn unchanged_reply_queues_are_shared_across_checkpoints() {
        let original = ScriptedHost::new("turn", Scope::session());
        original.reply("before cut", Labels::NONE);

        let first = original.checkpoint();
        let second = original.checkpoint();
        assert!(Arc::ptr_eq(&first.0.replies, &second.0.replies));

        original.reply("after cut", Labels::NONE);
        let third = original.checkpoint();
        assert!(!Arc::ptr_eq(&first.0.replies, &third.0.replies));
        assert!(Arc::ptr_eq(&first.0.replies[0], &third.0.replies[0]));
        assert_eq!(original.unconsumed_replies(), 2);

        let resumed = ScriptedHost::new("turn", Scope::session());
        resumed.restore_checkpoint(&first);
        assert!(Arc::ptr_eq(&first.0.replies, &lock(&resumed.st).replies));
        assert_eq!(resumed.unconsumed_replies(), 1);
    }

    #[test]
    fn restores_typed_agent_report_capability_in_both_directions() {
        let original = ScriptedHost::new("turn", Scope::session());
        let offered = original.checkpoint();
        original.refuse_typed_agent_reports();
        let refused = original.checkpoint();

        let resumed = ScriptedHost::new("turn", Scope::session());
        assert!(resumed.offers_typed_agent_reports());
        resumed.restore_checkpoint(&refused);
        assert!(!resumed.offers_typed_agent_reports());
        resumed.restore_checkpoint(&offered);
        assert!(resumed.offers_typed_agent_reports());
    }

    #[test]
    fn restores_cut_local_inputs_and_tool_sequence_progress() {
        let original = ScriptedHost::new("turn", Scope::session());
        let sequence = [Ok(Value::int(1)), Ok(Value::int(2))];
        original
            .reply("before cut", Labels::NONE)
            .approval(false)
            .label_conversation(1, Labels::source(0));
        let first_answer = original.sequence("tool", &sequence).unwrap();
        assert_eq!(first_answer.as_int(), Some(1));
        let first_wall = original.wall_clock().utc_micros;
        let checkpoint = original.checkpoint();

        assert!(matches!(original.approval_answer(approval()), Ok(false)));
        original.reply("after cut", Labels::NONE);
        original.label_conversation(1, Labels::NONE);
        let second_wall = original.wall_clock().utc_micros;

        let resumed = ScriptedHost::new("turn", Scope::session());
        resumed.restore_checkpoint(&checkpoint);
        assert_eq!(resumed.unconsumed_replies(), 1);
        assert!(matches!(resumed.approval_answer(approval()), Ok(false)));
        assert!(resumed.approval_answer(approval()).is_err());
        let resumed_answer = resumed.sequence("tool", &sequence).unwrap();
        assert_eq!(resumed_answer.as_int(), Some(2));
        let frame = FrameStack::new(&resumed.session(), 10);
        let labels = resumed.conversation_labels(&frame.top().ctx, ConvId(1));
        assert_eq!(labels.unwrap(), Labels::source(0));
        assert!(second_wall > first_wall);
        assert_eq!(resumed.peek_wall_clock().utc_micros, second_wall);
        assert_eq!(resumed.wall_clock().utc_micros, second_wall);
    }

    #[test]
    fn unpolled_host_futures_still_consume_operation_and_approval_answers() {
        let original = Arc::new(ScriptedHost::new("turn", Scope::session()));
        let frame = FrameStack::new(&original.session(), 10).top().ctx.clone();
        let effect = EffectCtx {
            key: EffectKey {
                frame: Arc::clone(&frame.path),
                branch: Arc::from(""),
                site: ([0; 32], 0),
                occurrence: 0,
            },
            cancel: CancelToken::new(),
            deadline: None,
            compactor: crate::host::CompactorMeter::default(),
        };
        let operation = Operation {
            family: OpFamily::Meta,
            builtin: Arc::from("meta.setting"),
            args: Vec::new(),
            rendered: Vec::new(),
            secret: false,
        };
        original
            .op("meta.setting", Ok(Value::int(1)))
            .op("meta.setting", Ok(Value::int(2)))
            .approval(false)
            .approval(true);

        drop(Arc::clone(&original).operate(frame.clone(), effect.clone(), operation.clone()));
        drop(Arc::clone(&original).approve(frame.clone(), effect, approval()));
        let resumed = ScriptedHost::new("turn", Scope::session());
        resumed.restore_checkpoint(&original.checkpoint());

        let resumed_answer = resumed.operation_answer(&frame, &operation).unwrap();
        assert_eq!(resumed_answer.as_int(), Some(2));
        assert!(matches!(resumed.approval_answer(approval()), Ok(true)));
        assert!(resumed.approval_answer(approval()).is_err());
    }
}
