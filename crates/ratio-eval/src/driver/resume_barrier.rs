//! Deterministic handoff of scheduler work deferred during prefix replay.

/// Orders pre-cut completions, post-cut completions, and skipped cancellations.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum DeferredOrder {
    RecordedCompletion(u64),
    UnrecordedCompletion { construct: Vec<u32>, branch: usize },
    Cancellation(Vec<u32>),
}

/// Holds deferred work until the scheduler commits to the switch.
pub(super) struct ResumeBarrier<Work> {
    deferred: Option<Vec<(DeferredOrder, Work)>>,
}

impl<Work> ResumeBarrier<Work> {
    /// Starts the barrier for one replay attempt.
    pub(super) fn new() -> Self {
        Self {
            deferred: Some(Vec::new()),
        }
    }

    /// Holds a completion or skipped cancellation during replay.
    ///
    /// The scheduler supplies a unique order key for each item. After the
    /// barrier finishes, the caller gets the work back.
    pub(super) fn defer(&mut self, order: DeferredOrder, work: Work) -> Result<(), Work> {
        let Some(deferred) = &mut self.deferred else {
            return Err(work);
        };
        deferred.push((order, work));
        Ok(())
    }

    /// Releases deferred work once in switch order, after the scheduler verifies
    /// the prefix is exhausted and switches the tape to live.
    pub(super) fn take_for_switch(&mut self) -> Option<Vec<Work>> {
        let mut ready = self.deferred.take()?;
        ready.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        Some(ready.into_iter().map(|(_, work)| work).collect())
    }
}
