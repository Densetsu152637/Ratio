//! Construct decisions held until a resumed evaluation has consumed its prefix.

use std::collections::{BTreeSet, HashSet};

use super::resume_barrier::{BarrierDecision, DeferredOrder, ReplayProgress, ResumeBarrier};
use super::{ErrClass, ForkKind, RtError, Scheduler, TaskId, Value};

enum Decision {
    Complete {
        parent: TaskId,
        index: u32,
        was_cancelled: bool,
        before_cut: bool,
    },
    CancelChildren {
        parent: TaskId,
        before_cut: bool,
    },
}

pub(super) struct ResumeDecisions {
    barrier: ResumeBarrier<Decision>,
    pending: BTreeSet<TaskId>,
    cancellations: BTreeSet<TaskId>,
}

impl Default for ResumeDecisions {
    fn default() -> Self {
        Self {
            barrier: ResumeBarrier::new(),
            pending: BTreeSet::new(),
            cancellations: BTreeSet::new(),
        }
    }
}

impl Scheduler {
    /// Read the completion's order before matching its recorded steps.
    pub(super) fn resume_completion_sequence(&self, id: TaskId) -> Option<u64> {
        let tape = self.tape.as_ref().filter(|tape| tape.resuming())?;
        tape.resume_steps_sequence(&self.tasks[id].label)
    }

    /// Save a deciding branch result without settling it in replay order.
    pub(super) fn defer_resume_completion(
        &mut self,
        parent: TaskId,
        index: u32,
        result: &Result<Value, RtError>,
        was_cancelled: bool,
        sequence: Option<u64>,
    ) -> bool {
        let Some(tape) = self.tape.as_ref().filter(|tape| tape.resuming()) else {
            return false;
        };
        let task = &mut self.tasks[parent];
        let Some(fork) = &mut task.fork else {
            return false;
        };
        let recorded = recorded_join(tape.as_ref(), fork);
        if recorded || !would_decide(fork.info.kind, result, was_cancelled) {
            return false;
        }
        let order = sequence.map_or_else(
            || DeferredOrder::UnrecordedCompletion {
                construct: task.order.clone(),
                branch: index as usize,
            },
            DeferredOrder::RecordedCompletion,
        );
        let decision = Decision::Complete {
            parent,
            index,
            was_cancelled,
            before_cut: sequence.is_some(),
        };
        if self
            .resume_decisions
            .barrier
            .defer(order, decision)
            .is_err()
        {
            return false;
        }
        fork.set_result(index, result.clone());
        self.resume_decisions.pending.insert(parent);
        true
    }

    /// Hold sibling cancellation without closing the construct during replay.
    pub(super) fn defer_resume_cancellation(&mut self, parent: TaskId) -> bool {
        let Some(tape) = self.tape.as_ref().filter(|tape| tape.resuming()) else {
            return false;
        };
        let task = &self.tasks[parent];
        let Some(fork) = &task.fork else {
            return true;
        };
        if recorded_join(tape.as_ref(), fork)
            || self.resume_decisions.cancellations.contains(&parent)
        {
            return true;
        }
        let order = DeferredOrder::Cancellation(task.order.clone());
        let decision = Decision::CancelChildren {
            parent,
            before_cut: task.cancelled && task.replay_cancel.is_some(),
        };
        if self
            .resume_decisions
            .barrier
            .defer(order, decision)
            .is_err()
        {
            return false;
        }
        self.resume_decisions.cancellations.insert(parent);
        self.resume_decisions.pending.insert(parent);
        true
    }

    pub(super) fn has_resume_decisions(&self, parent: TaskId) -> bool {
        self.resume_decisions.pending.contains(&parent)
    }

    /// Settle saved completions on the live paths before allowing their constructs to join.
    pub(super) fn apply_resume_decisions(&mut self) {
        let BarrierDecision::Switch(decisions) = self
            .resume_decisions
            .barrier
            .advance(ReplayProgress::PrefixConsumed)
        else {
            return;
        };
        for decision in decisions {
            let (parent, before_cut) = match decision {
                Decision::Complete {
                    parent,
                    index,
                    was_cancelled,
                    before_cut,
                } => {
                    if !self.settle_resume_completion(parent, index, was_cancelled) {
                        continue;
                    }
                    (parent, before_cut)
                }
                Decision::CancelChildren { parent, before_cut } => (parent, before_cut),
            };
            self.apply_resume_cancellation(parent, before_cut);
        }
        self.resume_decisions.cancellations.clear();
        let mut parents: Vec<_> = std::mem::take(&mut self.resume_decisions.pending)
            .into_iter()
            .collect();
        parents.sort_unstable_by(|a, b| self.tasks[*a].order.cmp(&self.tasks[*b].order));
        for parent in parents {
            self.queue_next(parent);
            if self.is_fold(parent) {
                self.fold_next(parent);
            }
            self.maybe_join(parent);
        }
    }

    fn apply_resume_cancellation(&mut self, parent: TaskId, before_cut: bool) {
        let already_cancelled = before_cut.then(|| {
            self.tasks
                .iter()
                .enumerate()
                .filter_map(|(id, task)| task.cancelled.then_some(id))
                .collect::<HashSet<_>>()
        });
        self.cancel_children(parent);
        if let Some(already_cancelled) = already_cancelled {
            self.drop_cancelled_resume_outputs(&already_cancelled);
        }
    }

    fn settle_resume_completion(
        &mut self,
        parent: TaskId,
        index: u32,
        was_cancelled: bool,
    ) -> bool {
        let Some(fork) = &mut self.tasks[parent].fork else {
            return false;
        };
        let Some(result) = fork.results.get(index as usize).cloned().flatten() else {
            return false;
        };
        fork.settle(index, &result, was_cancelled, false)
    }
}

fn recorded_join(tape: &dyn super::Tape, fork: &super::ForkRun) -> bool {
    match fork.info.kind {
        ForkKind::All => tape.first_failure(&fork.id).is_some(),
        ForkKind::Race => tape.winner(&fork.id).is_some(),
        _ => false,
    }
}

fn would_decide(kind: ForkKind, result: &Result<Value, RtError>, was_cancelled: bool) -> bool {
    match (result, kind) {
        (_, ForkKind::Fold { .. }) => false,
        (Err(error), _) if error.class == ErrClass::Replay => false,
        (Err(error), _) if error.class == ErrClass::Fatal => true,
        (Err(_), ForkKind::All) | (Ok(_), ForkKind::Race) => !was_cancelled,
        (Err(error), ForkKind::Race) => !was_cancelled && error.class != ErrClass::Catchable,
        _ => false,
    }
}
