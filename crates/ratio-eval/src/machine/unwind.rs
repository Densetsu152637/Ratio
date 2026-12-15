//! Unwinding the continuation stack for a signal (a raised error, `return`, `break`, `continue`).

use ratio_ir::Loc;

use super::Machine;
use super::state::{Exit, K, Mode, Signal};
use super::types::Outcome;
use crate::builtins::Resume;
use crate::error::{Class as ErrClass, Kind, raise};
use crate::host::FrameOutcome;
use crate::labels::Labels;
use crate::prepare::{PCatch, PKind, Prepared};
use crate::value::Value;

impl Machine {
    // ---- unwinding ----

    #[allow(clippy::too_many_lines, reason = "one arm per kind of frame")]
    pub(super) fn unwind(&mut self, p: &Prepared, mut s: Signal) {
        // An in-place update is made only when nothing can fail before its assignment.
        debug_assert!(
            self.retired.is_empty(),
            "an unwind between an in-place update and its assignment"
        );
        self.retired.clear();
        loop {
            let Some(k) = self.ctl.pop() else {
                match s {
                    Signal::Raise(e) => self.outcome = Some(Outcome::Raised(e)),
                    Signal::Return(v) => self.outcome = Some(Outcome::Returned(v)),
                    Signal::Break(_) | Signal::Continue => {
                        let e = raise(
                            &self.p,
                            Kind::Invalid,
                            "`break` or `continue` outside a loop",
                            Labels::NONE,
                            Loc::default(),
                        );
                        self.outcome = Some(Outcome::Raised(e));
                    }
                }
                self.mode = Mode::Done;
                return;
            };
            match k {
                K::Collect { vals, .. } | K::Assign { vals, .. } | K::Section { vals, .. } => {
                    vals.release(&mut self.credit);
                }
                // A simple callback's frames: what its nodes hold, then its call (`CallRet`).
                K::Fast(state) => {
                    self.credit
                        .give(crate::heap::cost::SLOT.saturating_mul(state.held));
                    self.pop_env();
                    self.depth = self.depth.saturating_sub(1);
                }
                K::Block { defers, .. } if !defers.is_empty() => {
                    return self.exit_scope(defers, Exit::Signal(s));
                }
                K::Defers { pending, exit } => {
                    // A `defer` block raised or jumped: the first error is kept, and the
                    // remaining defers still run.
                    let exit = match (exit, s) {
                        (Exit::Signal(Signal::Raise(first)), _) => {
                            Exit::Signal(Signal::Raise(first))
                        }
                        (_, s) => Exit::Signal(s),
                    };
                    self.ctl.push(K::Defers { pending, exit });
                    return self.next_defer();
                }
                K::Loop { node, iter, phase } => match s {
                    Signal::Break(v) => {
                        let value = if matches!(self.p.node(node).kind, PKind::Loop(_)) {
                            v
                        } else {
                            Value::unit()
                        };
                        self.mode = Mode::Ret(value);
                        return;
                    }
                    Signal::Continue => {
                        let loc = self.p.node(node).loc;
                        self.ctl.push(K::Loop { node, iter, phase });
                        return self.loop_next(p, loc);
                    }
                    other => return self.unwind_on(other),
                },
                K::CallRet => {
                    self.pop_env();
                    self.depth = self.depth.saturating_sub(1);
                    match s {
                        Signal::Return(v) => {
                            self.mode = Mode::Ret(v);
                            return;
                        }
                        Signal::Raise(e) => return self.unwind_on(Signal::Raise(e)),
                        Signal::Break(_) | Signal::Continue => {
                            let e = raise(
                                &self.p,
                                Kind::Invalid,
                                "`break` or `continue` crossed a call",
                                Labels::NONE,
                                Loc::default(),
                            );
                            return self.unwind_on(Signal::Raise(e));
                        }
                    }
                }
                K::Const(_) => {
                    self.pop_env();
                }
                K::Task {
                    task,
                    class,
                    n,
                    loc,
                } => {
                    if let Signal::Raise(e) = s {
                        if task.catches() && e.class == ErrClass::Catchable {
                            self.ctl.push(K::Task {
                                task,
                                class,
                                n,
                                loc,
                            });
                            return self.drive_task(p, Resume::Raised(e));
                        }
                        return self.unwind_on(Signal::Raise(e));
                    }
                }
                K::Try(node) => {
                    if let Signal::Raise(e) = s {
                        if e.class != ErrClass::Catchable {
                            return self.unwind_on(Signal::Raise(e));
                        }
                        let PKind::Try(_, catch) = &p.node(node).kind else {
                            return;
                        };
                        match catch {
                            PCatch::Bind(slot, body) => {
                                self.set(*slot, e.value);
                                self.mode = Mode::Eval(*body);
                            }
                            PCatch::Arms(_) => {
                                self.match_arm(p, node, e.value, 0, true, Labels::NONE);
                            }
                        }
                        return;
                    }
                }
                K::BranchRoot => {
                    let e = match s {
                        Signal::Raise(e) => e,
                        Signal::Return(_) | Signal::Break(_) | Signal::Continue => raise(
                            &self.p,
                            Kind::Invalid,
                            "`return`, `break` or `continue` cannot leave a concurrent branch",
                            Labels::NONE,
                            Loc::default(),
                        ),
                    };
                    self.outcome = Some(Outcome::Raised(e));
                    self.mode = Mode::Done;
                    return;
                }
                K::Join(_) => {}
                K::Produce { lookup, registered } => {
                    let e = match &s {
                        Signal::Raise(e) => e.clone(),
                        // A jump out of the producer's function fails it too.
                        _ => raise(
                            &self.p,
                            Kind::Invalid,
                            "a jump",
                            Labels::NONE,
                            Loc::default(),
                        ),
                    };
                    self.produce_failed(&lookup, registered, &e);
                }
                K::Retry(r) => {
                    if let Signal::Raise(e) = s {
                        return self.retry_raised(r, e);
                    }
                }
                K::StateInit { .. } => {
                    self.pop_env();
                }
                K::TimeoutScope { node, scope } => {
                    if let Signal::Raise(e) = &s
                        && e.class == ErrClass::Cancelled
                        && e.scope == scope.id
                    {
                        return self.timed_out(p, node);
                    }
                }
                K::FrameClose => {
                    if self.fence_holds() {
                        self.ctl.push(K::FrameClose);
                        self.mode = Mode::Unwind(s);
                        return;
                    }
                    let index = self.frames.index();
                    let outcome = match &s {
                        Signal::Raise(e) if e.class == ErrClass::Cancelled => {
                            FrameOutcome::Cancelled
                        }
                        Signal::Raise(_) => FrameOutcome::Raised,
                        _ => FrameOutcome::Returned,
                    };
                    // An error leaving an authored harness carries none of its text as
                    // trusted (stage 21).
                    let authored = self.p.is_authored(&self.frames.top().ctx.origin);
                    self.close_top(outcome);
                    let s = match s {
                        Signal::Raise(e) if authored => {
                            Signal::Raise(crate::error::from_authored(&self.p, e))
                        }
                        s => s,
                    };
                    return self.unwind_on(self.crossing(s, index));
                }
                K::PromptRoot => {
                    self.prompts.pop();
                }
                K::Open(o) => {
                    self.opening = self.opening.saturating_sub(1);
                    // An error raised while an authored harness's defaults or declared
                    // configuration are evaluated, before its frame opens, is rewritten as
                    // one leaving its frame would be (stage 21).
                    if self.p.is_authored(&self.p.harness_origin(o.func)) {
                        s = match s {
                            Signal::Raise(e) => {
                                Signal::Raise(crate::error::from_authored(&self.p, e))
                            }
                            other => other,
                        };
                    }
                }
                _ => {}
            }
        }
    }

    pub(super) fn unwind_on(&mut self, s: Signal) {
        self.mode = Mode::Unwind(s);
    }
}
