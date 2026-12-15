//! Driving a resumable built-in task (a `Task` that suspends for effects) one state at a time.

use ratio_ir::Loc;

use super::Machine;
use super::fast::FastEnd;
use super::state::{Branches, K, Mode};
use super::types::Cx;
use crate::builtins::{CallArgs, Class, Resume, TaskStep, output_size};
use crate::labels::Labels;
use crate::prepare::Prepared;

impl Machine {
    /// Resumes the task on top of the stack.
    #[allow(
        clippy::too_many_lines,
        reason = "the task-resume state machine: one arm per task state"
    )]
    pub(super) fn drive_task(&mut self, p: &Prepared, input: Resume) {
        let Some(K::Task {
            mut task,
            class,
            n,
            loc,
        }) = self.ctl.pop()
        else {
            return self.invalid("no task to resume", Labels::NONE, Loc::default());
        };
        let mut input = input;
        loop {
            let mut cx = Cx {
                p,
                heap: &self.heap,
                loc,
                type_args: &[],
                debit: 0,
                cancel: &self.cancel,
                regex: None,
                steps_left: 0,
                work: 0,
            };
            let step = task.resume(&mut cx, input);
            let debit = cx.debit;
            let (f, args) = match step {
                Ok(TaskStep::Call(f, args)) => (f, CallArgs::from(args)),
                Ok(TaskStep::Invoke(f, args)) => (f, args),
                Ok(TaskStep::Charge(steps)) => {
                    if let Err(e) = self.charge(steps, loc) {
                        return self.fail(e);
                    }
                    input = Resume::Charged;
                    continue;
                }
                Ok(TaskStep::Model(e)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    let req = self.effect_request(e.builtin, e.args, e.site, loc, Some(e.spec));
                    self.mode = Mode::Effect(req);
                    return;
                }
                Ok(TaskStep::Host(h)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    let req = self.effect_request(h.builtin, h.args, h.site, loc, None);
                    self.mode = Mode::Effect(req);
                    return;
                }
                Ok(TaskStep::Fit(f)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    self.frames.flush(self.steps);
                    let at = self.at_site(f.site, loc);
                    self.mode = Mode::Control(crate::control::ControlReq::Fit { at, rec: f.rec });
                    return;
                }
                Ok(TaskStep::Select(f)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    self.frames.flush(self.steps);
                    let at = self.at_site(f.site, loc);
                    self.mode = Mode::Control(crate::control::ControlReq::Select {
                        at,
                        rec: f.rec,
                        labelled: f.labelled,
                    });
                    return;
                }
                Ok(TaskStep::Fork(f)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    let f = *f;
                    self.fork(
                        f.node,
                        f.kind,
                        Branches::Thunks(f.thunks),
                        f.limit,
                        f.own,
                        loc,
                    );
                    if let Some((step, init)) = f.fold
                        && let Some(K::Join(fs)) = self.ctl.last_mut()
                    {
                        fs.fold = Some(super::control::FoldState { step, init });
                    }
                    return;
                }
                Ok(TaskStep::Done(v)) => {
                    if class == Class::Linear
                        && let Err(e) = self.charge_output(n, output_size(&v), loc)
                    {
                        return self.fail(e);
                    }
                    self.mode = Mode::Ret(v);
                    return;
                }
                // A task that fails pays for the work it did, as a pure built-in does through
                // `debit`: no task gets unpaid work by failing.
                Err(e) => {
                    if debit > 0
                        && let Err(budget) = self.charge(debit, loc)
                    {
                        return self.fail(budget);
                    }
                    return self.fail(e);
                }
            };
            // The callback. A simple one is evaluated directly: its value resumes the
            // task at once, unless a checkpoint is due first.
            let end = if let Some(func) = self.fast_target(p, &f, &args) {
                self.fast_call(p, func, &f, args, loc)
            } else {
                self.ctl.push(K::Task {
                    task,
                    class,
                    n,
                    loc,
                });
                return self.invoke(p, &f, args, &[], loc);
            };
            if let FastEnd::Value(v) = end {
                input = Resume::Value(v);
                continue;
            }
            self.ctl.push(K::Task {
                task,
                class,
                n,
                loc,
            });
            match end {
                FastEnd::Raised(e) => self.fail(e),
                FastEnd::YieldAfter(v) => self.mode = Mode::Ret(v),
                FastEnd::Suspended(state) => {
                    self.ctl.push(K::Fast(state));
                    self.mode = Mode::Fast;
                }
                FastEnd::Value(_) => {}
            }
            return;
        }
    }
}
