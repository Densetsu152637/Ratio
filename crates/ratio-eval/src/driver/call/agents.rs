//! Scoped agent admission and accounting for taped starts.

use ratio_ir::Loc;

use super::{Scheduler, TaskId};
use crate::error::{Class, RtError};
use crate::frame::FrameCtx;
use crate::host::EffectKey;
use crate::host::bridge::{self, Call};
use crate::machine::EffectRequest;
use crate::model::agent_reports::{SpawnCount, spawn_count};
use crate::tape::Event;

impl Scheduler {
    /// Applies a recorded denial before the effect can take a cancellation or admission path.
    pub(super) fn replay_agent_refusal(&mut self, id: TaskId, req: &EffectRequest) -> bool {
        let Some(tape) = self.tape.as_ref().filter(|tape| tape.replaying()) else {
            return false;
        };
        let key = req.key();
        let Some(limiter) = tape.replayed_agent_refusal(&key) else {
            return false;
        };
        let machine = self.machine_of(id);
        let node = machine.open_nodes().into_iter().find(|&node| {
            machine.path_of(node).is_some_and(|path| &*path == limiter)
                && req.frame.ledgers.is_agent_cap_on_path(req.frame.node, node)
        });
        let spawn = matches!(bridge::classify(req), Call::Op(op) if spawn_count(&op).is_some());
        let error = match node {
            Some(node) if spawn && tape.consume_agent_refusal(&key, limiter) => {
                machine.scoped_budget_error("agents", node, req.loc)
            }
            _ => self.diverged(
                id,
                &format!("agent refusal for `{key}` mismatches the spawn or cap `{limiter}`"),
                req.loc,
            ),
        };
        let cancel_after_refusal = error.class != Class::Replay && self.replay_due(id).is_some();
        self.resume(id, Err(error));
        if cancel_after_refusal {
            self.deliver_replay(id);
        }
        true
    }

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
        let count = match spawn_count(operation) {
            Some(SpawnCount::Known(count)) => Some(count),
            Some(SpawnCount::Unknown) => None,
            None => return Ok(()),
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
        let Err(node) = frame.ledgers.start_agents(frame.node, count) else {
            return Ok(());
        };
        if !self.replaying() && frame.ledgers.is_agent_cap_on_path(frame.node, node) {
            let limiter = self
                .machine_of(id)
                .path_of(node)
                .ok_or_else(|| self.fatal("the denying agent cap has no active frame path"))?;
            self.record(Event::AgentRefuse {
                key: key.to_string(),
                limiter: limiter.to_string(),
            });
        }
        Err(exhausted(node))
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
