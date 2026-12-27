//! Mutable synthetic fixture state for one deterministic tape prefix.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::agents::Agents;
use super::{
    Attempts, DeclaredTools, EffectKey, GoldenUpdates, History, Kind, Record, TestingHost,
    ToolQueues, invalid, lock,
};
use crate::host::{Host, HostError, WallClock};
use crate::scripted::ScriptCheckpoint;

#[cfg(test)]
mod prompt_tests;

#[derive(Clone)]
pub(super) struct Checkpoint {
    pub(super) attempts: History,
    script: ScriptCheckpoint,
    tools: ToolFixtures,
    agents: Arc<Agents>,
    fixture_bytes: u64,
    golden_cursor: Option<usize>,
    wall_reads: u64,
    after_cache_done: u64,
}

impl Checkpoint {
    // A successful cache_done is appended before the driver updates the cache. Keep
    // only those wall reads with this cut, omitting the next event's own sample.
    pub(super) fn finish_cache_done(
        &mut self,
        wall_reads: u64,
        next_reads_wall: bool,
    ) -> Option<()> {
        self.after_cache_done = wall_reads
            .checked_sub(self.wall_reads)?
            .checked_sub(u64::from(next_reads_wall))
            .filter(|&reads| reads <= 2)?;
        Some(())
    }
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
            agents: Arc::clone(&lock(&self.rec).agents),
            fixture_bytes: self.fixture_bytes.load(Ordering::SeqCst),
            wall_reads: self.fixture_wall_reads(),
            after_cache_done: self.after_cache_done.load(Ordering::Relaxed),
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
            agents: Arc::clone(&checkpoint.agents),
            ..Record::default()
        });
        self.fixture_bytes
            .store(checkpoint.fixture_bytes, Ordering::SeqCst);
        self.update_golden = false;
        self.wall_reads
            .store(checkpoint.wall_reads, Ordering::Relaxed);
        self.after_cache_done
            .store(checkpoint.after_cache_done, Ordering::Relaxed);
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

    pub(super) fn fixture_wall_reads(&self) -> u64 {
        self.wall_reads.load(Ordering::Relaxed)
    }

    pub(super) fn fixture_wall_clock(&self) -> WallClock {
        if self.replaying_prefix.load(Ordering::Acquire) {
            // The tape supplies language clock answers. Cache reconstruction may also
            // consult the host, but the fixture's clock is already at the cut.
            return self.inner.peek_wall_clock();
        }
        if self.cache_reactivation.swap(false, Ordering::AcqRel) {
            // The activation sample itself is bookkeeping. An immediate cache_done
            // cut still owes the live record's post-event reads. Their last
            // sample is the base for the restored cache expiration.
            let reads = self.after_cache_done.swap(0, Ordering::Relaxed);
            let mut reading = self.inner.peek_wall_clock();
            for _ in 0..reads {
                reading = self.inner.wall_clock();
            }
            self.wall_reads.fetch_add(reads, Ordering::Relaxed);
            return reading;
        }
        let reading = self.inner.wall_clock();
        self.wall_reads.fetch_add(1, Ordering::Relaxed);
        reading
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
