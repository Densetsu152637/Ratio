//! Mutable synthetic fixture state for one deterministic tape prefix.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::{
    Attempts, DeclaredTools, EffectKey, GoldenUpdates, History, Kind, Record, TestingHost,
    ToolQueues, invalid, lock,
};
use crate::host::HostError;
use crate::scripted::ScriptCheckpoint;

#[derive(Clone)]
pub(super) struct Checkpoint {
    pub(super) attempts: History,
    script: ScriptCheckpoint,
    tools: ToolFixtures,
    fixture_bytes: u64,
    golden_cursor: Option<usize>,
}

/// Share tool queues with the recorder until a declaration or call changes them.
#[derive(Clone)]
struct ToolFixtures {
    tools: ToolQueues,
    declared: DeclaredTools,
}

impl TestingHost {
    pub(super) fn tracked(mut self) -> Self {
        self.audit = Some(Arc::new(Attempts::default()));
        self.golden_updates = self
            .update_golden
            .then(|| Mutex::new(GoldenUpdates::Recording(Vec::new())));
        self
    }

    pub(super) fn checkpoint(&self) -> Checkpoint {
        let tools = {
            let rec = lock(&self.rec);
            ToolFixtures {
                tools: Arc::clone(&rec.tools),
                declared: Arc::clone(&rec.declared),
            }
        };
        Checkpoint {
            attempts: self
                .audit
                .as_ref()
                .map_or_else(History::default, |a| a.snapshot()),
            script: self.inner.checkpoint(),
            tools,
            fixture_bytes: self.fixture_bytes.load(Ordering::SeqCst),
            golden_cursor: self
                .golden_updates
                .as_ref()
                .map(|updates| lock(updates).cursor()),
        }
    }

    pub(super) fn restore_checkpoint(&mut self, checkpoint: &Checkpoint) {
        self.inner.restore_checkpoint(&checkpoint.script);
        self.rec = Mutex::new(Record {
            tools: Arc::clone(&checkpoint.tools.tools),
            declared: Arc::clone(&checkpoint.tools.declared),
            ..Record::default()
        });
        self.fixture_bytes
            .store(checkpoint.fixture_bytes, Ordering::SeqCst);
        self.update_golden = false;
        self.golden_updates = checkpoint
            .golden_cursor
            .map(|cursor| Mutex::new(GoldenUpdates::probe(cursor)));
        self.audit = Some(Arc::new(Attempts::from_history(&checkpoint.attempts)));
        self.restore_prompts(&checkpoint.attempts);
    }

    pub(super) fn restore_prompts(&mut self, history: &History) {
        self.prompt_history = Some(history.clone());
        self.missing_prompt.store(false, Ordering::Release);
        self.replaying_prefix.store(true, Ordering::Release);
    }

    /// The resume sink calls this before the first suffix effect can reach the host.
    pub(super) fn end_prefix_replay(&self) {
        if self.replaying_prefix.swap(false, Ordering::AcqRel) {
            self.cache_reactivation.store(true, Ordering::Release);
        }
    }

    pub(super) fn prefix_prompts(&self) -> Option<&History> {
        self.prompt_history
            .as_ref()
            .filter(|_| self.replaying_prefix.load(Ordering::Acquire))
    }

    pub(super) fn missing_prompt(&self) -> bool {
        self.missing_prompt.load(Ordering::Acquire)
    }

    pub(super) fn unchecked_prompt<T>(&self) -> Result<T, HostError> {
        self.missing_prompt.store(true, Ordering::Release);
        Err(invalid("no checked fixture answer for a replayed prompt"))
    }

    pub(super) fn start(&self, key: &EffectKey, kind: Kind) {
        if let Some(audit) = &self.audit {
            audit.start(key, kind);
        }
    }
}
