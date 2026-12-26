//! Attempt lifecycle. Unknown sends retain their original attempt and slot until reconciled.

use super::budget::{Refusal, covers};
use super::{
    Attempt, Charge, Control, Deadlines, Dispatch, Disposition, Id, Ledger, Phase, Receipt, Request,
    Transfer,
};

struct Settlement {
    source: Request,
    verdict: &'static str,
}

impl Ledger {
    /// Acquire a hold before any simulated queue, approval or send can proceed.
    pub(crate) fn grant(&mut self, id: Id, request: Request, now: u64) -> String {
        match self.reserve(id, request, now) {
            Ok(()) => "granted".into(),
            Err(reason) => reason.wire(),
        }
    }

    fn reserve(&mut self, id: Id, request: Request, now: u64) -> Result<(), Refusal> {
        if self.attempts.contains_key(id)
            || request.held[3].saturating_add(request.held[4]) > 1
        {
            return Err(Refusal::Binding);
        }
        match request.control {
            Control::Guarded => {}
            Control::Unguarded => return Err(Refusal::Unguarded),
            Control::Unsupported => return Err(Refusal::Unsupported),
        }
        let deadlines = request
            .durations
            .and_then(|durations| Deadlines::admit(now, durations))
            .ok_or(Refusal::Timing)?;
        self.check(request, None, deadlines)?;
        self.attempts.insert(
            id,
            Attempt {
                request,
                deadlines,
                phase: Phase::Queued,
            },
        );
        Ok(())
    }

    /// Start the permission phase or continue directly toward dispatch.
    pub(crate) fn leave_queue(&mut self, id: Id, now: u64) -> &'static str {
        let Some(attempt) = self.attempts.get_mut(id) else {
            return "bad-binding";
        };
        if !matches!(attempt.phase, Phase::Queued) {
            return "wrong-phase";
        }
        if now > attempt.deadlines.queue {
            return self.release(id, "expired");
        }
        if attempt.request.needs_approval {
            attempt.phase = Phase::Approval;
            "pending"
        } else {
            attempt.phase = Phase::Ready;
            "ready"
        }
    }

    /// Permission denial leaves an associated requirement uncovered.
    pub(crate) fn approval(&mut self, id: Id, allowed: bool, now: u64) -> &'static str {
        let Some(attempt) = self.attempts.get_mut(id) else {
            return "bad-binding";
        };
        if !matches!(attempt.phase, Phase::Approval) {
            return "wrong-phase";
        }
        if !allowed {
            return self.release(id, "approval-denied");
        }
        if now > attempt.deadlines.approval {
            return self.release(id, "expired");
        }
        attempt.phase = Phase::Ready;
        "ready"
    }

    /// Refuse an extension without changing the original hold or its clock.
    pub(crate) fn extend(&mut self, id: Id, held: Charge) -> String {
        let Some(attempt) = self.attempts.get(&id).copied() else {
            return "bad-binding".into();
        };
        if !matches!(attempt.phase, Phase::Queued | Phase::Approval | Phase::Ready) {
            return "wrong-phase".into();
        }
        if held
            .into_iter()
            .zip(attempt.request.held)
            .any(|(next, previous)| next < previous)
            || held[3..] != attempt.request.held[3..]
        {
            return "bad-binding".into();
        }
        let request = Request {
            held,
            ..attempt.request
        };
        if let Err(reason) = self.check(request, Some(id), attempt.deadlines) {
            return reason.wire();
        }
        self.attempts.get_mut(id).expect("existing attempt").request = request;
        "extended".into()
    }

    /// Revalidate the hold against forecasts at the physical dispatch boundary.
    pub(crate) fn send(&mut self, id: Id, event: Id, now: u64) -> String {
        let Some(attempt) = self.attempts.get(&id).copied() else {
            return "bad-binding".into();
        };
        if !matches!(attempt.phase, Phase::Ready) {
            return "wrong-phase".into();
        }
        if now > attempt.deadlines.approval {
            return self.release(id, "expired").into();
        }
        if let Err(reason) = self.check(attempt.request, Some(id), attempt.deadlines) {
            self.release(id, "superseded");
            return reason.wire();
        }
        self.attempts.get_mut(id).expect("existing attempt").phase = Phase::Sent(Dispatch {
            event,
            at: now,
            cancelled: false,
            missing: false,
        });
        "sent".into()
    }

    /// Only work proven unsent can release its hold immediately on cancellation.
    pub(crate) fn cancel(&mut self, id: Id) -> &'static str {
        let Some(attempt) = self.attempts.get_mut(id) else {
            return "bad-binding";
        };
        match &mut attempt.phase {
            Phase::Queued | Phase::Approval | Phase::Ready => self.release(id, "cancelled-unsent"),
            Phase::Sent(dispatch) if dispatch.cancelled => "duplicate",
            Phase::Sent(dispatch) => {
                dispatch.cancelled = true;
                "draining"
            }
            Phase::Settled(_) | Phase::Released => "wrong-phase",
        }
    }

    /// Record loss without guessing whether the provider actually charged.
    pub(crate) fn missing(&mut self, id: Id) -> &'static str {
        let Some(attempt) = self.attempts.get_mut(id) else {
            return "bad-binding";
        };
        let Phase::Sent(dispatch) = &mut attempt.phase else {
            return "wrong-phase";
        };
        if dispatch.missing {
            return "duplicate";
        }
        dispatch.missing = true;
        "uncertain"
    }

    fn release(&mut self, id: Id, verdict: &'static str) -> &'static str {
        self.attempts.get_mut(id).expect("existing attempt").phase = Phase::Released;
        self.epoch += 1;
        verdict
    }

    /// Commit the actual charge and any replacement hold before publishing the release epoch.
    pub(crate) fn settle(
        &mut self,
        id: Id,
        receipt: Receipt,
        transfer: Option<Transfer>,
        now: u64,
    ) -> String {
        let settled = match self.reconcile(id, receipt, now) {
            Ok(settled) => settled,
            Err(verdict) => return verdict.into(),
        };
        let verdict = match transfer {
            Some(next)
                if settled.verdict == "settled" && receipt.disposition == Disposition::Retry =>
            {
                self.transfer(settled.source, next, now)
            }
            _ => settled.verdict.into(),
        };
        self.epoch += 1;
        verdict
    }

    fn transfer(&mut self, source: Request, next: Transfer, now: u64) -> String {
        if source.requirement.is_some_and(|id| id != next.requirement) {
            return "settled/bad-binding".into();
        }
        let request = Request {
            held: next.held,
            requirement: Some(next.requirement),
            ..source
        };
        match self.reserve(next.attempt, request, now) {
            Ok(()) => "transferred".into(),
            Err(reason) => format!("settled/{}", reason.wire()),
        }
    }

    // The receipt may arrive late, but its charge is still real.
    fn reconcile(&mut self, id: Id, receipt: Receipt, now: u64) -> Result<Settlement, &'static str> {
        let attempt = self.attempts.get_mut(id).ok_or("bad-binding")?;
        let dispatch = match attempt.phase {
            Phase::Sent(dispatch) => dispatch,
            Phase::Settled(prior) if prior == receipt => return Err("duplicate"),
            Phase::Settled(_) => return Err("bad-binding"),
            Phase::Queued | Phase::Approval | Phase::Ready | Phase::Released => {
                return Err("wrong-phase");
            }
        };
        let held = attempt.request.held;
        if receipt.node != attempt.request.node
            || receipt.send != dispatch.event
            || !(dispatch.at..=now).contains(&receipt.finished)
            || receipt.actual[3] < held[3]
            || receipt.actual[4] < held[4]
        {
            return Err("bad-binding");
        }
        let overrun = receipt.finished > attempt.deadlines.execution
            || now > attempt.deadlines.settlement
            || receipt
                .actual
                .into_iter()
                .zip(held)
                .any(|(used, reserved)| used > reserved);
        attempt.phase = Phase::Settled(receipt);
        self.breach |= overrun;
        let verdict = if overrun {
            "breach"
        } else if dispatch.cancelled {
            "drained"
        } else if receipt.disposition == Disposition::Success
            && let Some(requirement) = attempt.request.requirement
        {
            let required = self
                .requirements
                .get_mut(requirement)
                .expect("bound requirement");
            required.done = covers(required.forecast, held);
            if required.done {
                "settled"
            } else {
                "settled-incomplete"
            }
        } else {
            "settled"
        };
        Ok(Settlement {
            source: attempt.request,
            verdict,
        })
    }
}
