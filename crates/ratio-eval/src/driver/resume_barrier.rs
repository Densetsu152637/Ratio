//! Deterministic handoff of scheduler work deferred during prefix replay.

/// The scheduler's ability to continue matching the prefix.
pub(super) enum ReplayProgress<'a> {
    PrefixConsumed,
    Runnable,
    Quiescent { first_unreached: &'a str },
}

/// Orders pre-cut completions, post-cut completions, and skipped cancellations.
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub(super) enum DeferredOrder {
    RecordedCompletion(u64),
    UnrecordedCompletion { construct: Vec<u32>, branch: usize },
    Cancellation(Vec<u32>),
}

/// The outcome of advancing the replay barrier.
#[derive(Debug, PartialEq, Eq)]
#[must_use]
pub(super) enum BarrierDecision<'a, Work> {
    Replay,
    Switch(Vec<Work>),
    Diverged { first_unreached: &'a str },
    Finished,
}

/// Holds deferred work until the prefix is consumed or replay diverges.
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

    /// Releases work once, in switch order, or drops it on divergence.
    ///
    /// Report quiescence only after exhausting work that could consume the
    /// prefix. Apply the returned work on the live scheduler paths before
    /// resolving interrupted calls or releasing parked effects.
    pub(super) fn advance<'a>(
        &mut self,
        progress: ReplayProgress<'a>,
    ) -> BarrierDecision<'a, Work> {
        let Some(deferred) = &mut self.deferred else {
            return BarrierDecision::Finished;
        };
        match progress {
            ReplayProgress::Runnable => BarrierDecision::Replay,
            ReplayProgress::Quiescent { first_unreached } => {
                self.deferred = None;
                BarrierDecision::Diverged { first_unreached }
            }
            ReplayProgress::PrefixConsumed => {
                let mut ready = std::mem::take(deferred);
                self.deferred = None;
                ready.sort_unstable_by(|left, right| left.0.cmp(&right.0));
                BarrierDecision::Switch(ready.into_iter().map(|(_, work)| work).collect())
            }
        }
    }
}
