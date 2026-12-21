//! Scoped agent admission and accounting for taped starts.

use ratio_ir::Loc;

use super::{Scheduler, TaskId};
use crate::error::RtError;
use crate::frame::FrameCtx;
use crate::host::EffectKey;
use crate::host::bridge::{self, Call};
use crate::machine::EffectRequest;

impl Scheduler {
    pub(super) fn agent_admission(
        &self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        call: &Call,
        loc: Loc,
    ) -> Result<(), RtError> {
        let Call::Op(operation) = call else {
            return Ok(());
        };
        let Some(count) = crate::model::agent_reports::spawn_count(operation) else {
            return Ok(());
        };
        // Prefix reconstruction already charged this logical spawn before parking it.
        if !self.reissuing.is_empty() && self.reissuing.contains(&key.to_string()) {
            return Ok(());
        }
        let exhausted = |node| self.machine_of(id).scoped_budget_error("agents", node, loc);
        if let Some(tape) = self.tape.as_ref().filter(|tape| tape.replaying()) {
            let admission = tape.replayed_agent_admission(key);
            if admission != Some(true) {
                if admission == Some(false)
                    || (tape.resuming() && tape.step_total(&self.tasks[id].label).is_some())
                {
                    // Keep a refused branch from taking its recorded sibling's slot.
                    return frame
                        .ledgers
                        .agent_cap(frame.node)
                        .map_or(Ok(()), |node| Err(exhausted(node)));
                }
                if tape.resuming() {
                    // An unissued frontier call reaches admission again after the barrier.
                    return Ok(());
                }
            }
        }
        frame
            .ledgers
            .start_agents(frame.node, count)
            .map_err(exhausted)
    }

    pub(super) fn deliver_cancelled_call(&mut self, id: TaskId, req: &EffectRequest) {
        let key = req.key();
        // A recorded cancellation can bypass admission even if the spawn already started.
        let admission = self
            .tape
            .as_ref()
            .and_then(|tape| tape.replayed_agent_admission(&key));
        if admission == Some(true)
            && let Err(error) =
                self.agent_admission(id, &key, &req.frame, &bridge::classify(req), req.loc)
        {
            return self.resume(id, Err(error));
        }
        self.deliver_closed_replay_call(id, req);
    }
}
