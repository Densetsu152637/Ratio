//! Unwinding the continuation stack for a signal (a raised error, `return`, `break`, `continue`).

use ratio_ir::Loc;

use super::Machine;
use super::state::{Exit, K, Mode, Signal};
use super::types::Outcome;
use crate::builtins::Resume;
use crate::error::{Class as ErrClass, Kind, raise};
use crate::host::FrameOutcome;
use crate::labels::Labels;
use crate::prepare::{NodeId, PCatch, PKind, Prepared};
use crate::value::Value;

impl Machine {
    // ---- unwinding ----
    //
    // A signal (a raised error, `return`, `break` or `continue`) pops the continuation stack
    // one frame at a time until a frame takes it. `unwind_frame` is the single dispatch on the
    // kind of frame; it answers the signal to carry on with (the frame passed it through,
    // possibly rewritten) or `None` when the frame took it and set the machine's next mode.

    /// Unwinds for `s` until a frame takes it or the stack is empty.
    pub(super) fn unwind(&mut self, p: &Prepared, mut s: Signal) {
        // An in-place update is made only when nothing can fail before its assignment.
        debug_assert!(
            self.retired.is_empty(),
            "an unwind between an in-place update and its assignment"
        );
        self.retired.clear();
        loop {
            let Some(k) = self.ctl.pop() else {
                return self.unwound_all(s);
            };
            match self.unwind_frame(p, k, s) {
                Some(carried) => s = carried,
                None => return,
            }
        }
    }

    /// What the signal does to the frame `k` it reaches: `Some` carries it on, `None` ends the
    /// unwinding (the frame set the next mode).
    fn unwind_frame(&mut self, p: &Prepared, k: K, s: Signal) -> Option<Signal> {
        match k {
            K::Collect { vals, .. } | K::Assign { vals, .. } | K::Section { vals, .. } => {
                vals.release(&mut self.credit);
                Some(s)
            }
            // A simple callback's frames: what its nodes hold, then its call (`CallRet`).
            K::Fast(state) => {
                self.credit
                    .give(crate::heap::cost::SLOT.saturating_mul(state.held));
                self.pop_env();
                self.depth = self.depth.saturating_sub(1);
                Some(s)
            }
            K::Block { defers, .. } if !defers.is_empty() => {
                self.exit_scope(defers, Exit::Signal(s));
                None
            }
            K::Defers { pending, exit } => {
                self.unwind_defers(pending, exit, s);
                None
            }
            k @ K::Loop { node, .. } => {
                self.unwind_loop(p, node, k, s);
                None
            }
            K::CallRet => {
                self.unwind_call_ret(s);
                None
            }
            K::Const(_) | K::StateInit { .. } => {
                self.pop_env();
                Some(s)
            }
            K::Task {
                task,
                class,
                n,
                loc,
            } => self.unwind_task(
                p,
                K::Task {
                    task,
                    class,
                    n,
                    loc,
                },
                s,
            ),
            K::Try(node) => self.unwind_try(p, node, s),
            K::BranchRoot => {
                self.unwind_branch_root(s);
                None
            }
            K::Produce { lookup, registered } => {
                self.unwind_produce(&lookup, registered, &s);
                Some(s)
            }
            K::Retry(r) => match s {
                Signal::Raise(e) => {
                    self.retry_raised(r, e);
                    None
                }
                other => Some(other),
            },
            K::TimeoutScope { node, scope } => {
                if let Signal::Raise(e) = &s
                    && e.class == ErrClass::Cancelled
                    && e.scope == scope.id
                {
                    self.timed_out(p, node);
                    return None;
                }
                Some(s)
            }
            K::FrameClose => {
                self.unwind_frame_close(s);
                None
            }
            K::PromptRoot => {
                self.prompts.pop();
                Some(s)
            }
            K::Open(o) => Some(self.unwind_open(o.func, s)),
            // A join, a retry's sleep, a cache wait: nothing to undo.
            _ => Some(s),
        }
    }

    /// The stack is empty: the signal becomes the evaluation's outcome.
    fn unwound_all(&mut self, s: Signal) {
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
    }

    /// A `defer` block raised or jumped: the first error is kept, and the remaining defers
    /// still run.
    fn unwind_defers(&mut self, pending: Vec<NodeId>, exit: Exit, s: Signal) {
        let exit = match (exit, s) {
            (Exit::Signal(Signal::Raise(first)), _) => Exit::Signal(Signal::Raise(first)),
            (_, s) => Exit::Signal(s),
        };
        self.ctl.push(K::Defers { pending, exit });
        self.next_defer();
    }

    /// A signal reaches a loop (`frame` is its `K::Loop`): `break` ends it, `continue` runs
    /// its next iteration, the rest pass through.
    fn unwind_loop(&mut self, p: &Prepared, node: NodeId, frame: K, s: Signal) {
        match s {
            Signal::Break(v) => {
                let value = if matches!(self.p.node(node).kind, PKind::Loop(_)) {
                    v
                } else {
                    Value::unit()
                };
                self.mode = Mode::Ret(value);
            }
            Signal::Continue => {
                let loc = self.p.node(node).loc;
                self.ctl.push(frame);
                self.loop_next(p, loc);
            }
            other => self.unwind_on(other),
        }
    }

    /// A signal leaves a call: `return` is its value, an error passes, a jump is an error.
    fn unwind_call_ret(&mut self, s: Signal) {
        self.pop_env();
        self.depth = self.depth.saturating_sub(1);
        match s {
            Signal::Return(v) => self.mode = Mode::Ret(v),
            Signal::Raise(e) => self.unwind_on(Signal::Raise(e)),
            Signal::Break(_) | Signal::Continue => {
                let e = raise(
                    &self.p,
                    Kind::Invalid,
                    "`break` or `continue` crossed a call",
                    Labels::NONE,
                    Loc::default(),
                );
                self.unwind_on(Signal::Raise(e));
            }
        }
    }

    /// A signal reaches a running built-in task (`frame` is its `K::Task`): a task that
    /// catches resumes with a catchable error, any other error passes.
    fn unwind_task(&mut self, p: &Prepared, frame: K, s: Signal) -> Option<Signal> {
        let Signal::Raise(e) = s else {
            return Some(s);
        };
        let K::Task { task, .. } = &frame else {
            return None;
        };
        if task.catches() && e.class == ErrClass::Catchable {
            self.ctl.push(frame);
            self.drive_task(p, Resume::Raised(e));
        } else {
            self.unwind_on(Signal::Raise(e));
        }
        None
    }

    /// A signal reaches a `try`: a catchable error runs the catch, any other passes.
    fn unwind_try(&mut self, p: &Prepared, node: NodeId, s: Signal) -> Option<Signal> {
        let Signal::Raise(e) = s else {
            return Some(s);
        };
        if e.class != ErrClass::Catchable {
            self.unwind_on(Signal::Raise(e));
            return None;
        }
        let PKind::Try(_, catch) = &p.node(node).kind else {
            return None;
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
        None
    }

    /// A signal reaches the bottom of a concurrent branch: its error is the branch's outcome.
    fn unwind_branch_root(&mut self, s: Signal) {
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
    }

    /// A cache producer's function raised or jumped: the producer failed.
    fn unwind_produce(&mut self, lookup: &crate::control::Lookup, registered: bool, s: &Signal) {
        let e = match s {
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
        self.produce_failed(lookup, registered, &e);
    }

    /// A signal reaches the boundary of an open frame: the frame closes (unless the fence
    /// holds it) and the signal crosses to the caller's frame.
    fn unwind_frame_close(&mut self, s: Signal) {
        if self.fence_holds() {
            self.ctl.push(K::FrameClose);
            self.mode = Mode::Unwind(s);
            return;
        }
        let index = self.frames.index();
        let outcome = match &s {
            Signal::Raise(e) if e.class == ErrClass::Cancelled => FrameOutcome::Cancelled,
            Signal::Raise(_) => FrameOutcome::Raised,
            _ => FrameOutcome::Returned,
        };
        // An error leaving an authored harness carries none of its text as trusted (stage 21).
        let authored = self.p.is_authored(&self.frames.top().ctx.origin);
        self.close_top(outcome);
        let s = match s {
            Signal::Raise(e) if authored => Signal::Raise(crate::error::from_authored(&self.p, e)),
            s => s,
        };
        self.unwind_on(self.crossing(s, index));
    }

    /// A signal reaches a harness call still evaluating its defaults or configuration (`func`
    /// is the harness).
    fn unwind_open(&mut self, func: u32, s: Signal) -> Signal {
        self.opening = self.opening.saturating_sub(1);
        // An error raised while an authored harness's defaults or declared configuration are
        // evaluated, before its frame opens, is rewritten as one leaving its frame would be
        // (stage 21).
        if self.p.is_authored(&self.p.harness_origin(func)) {
            return match s {
                Signal::Raise(e) => Signal::Raise(crate::error::from_authored(&self.p, e)),
                other => other,
            };
        }
        s
    }

    pub(super) fn unwind_on(&mut self, s: Signal) {
        self.mode = Mode::Unwind(s);
    }
}
