//! Driving a resumable built-in task (a `Task` that suspends for effects) one state at a time.

use ratio_ir::Loc;

use super::Machine;
use super::fast::FastEnd;
use super::state::{Branches, K, Mode};
use super::types::Cx;
use crate::builtins::{CallArgs, Class, Resume, Task, TaskStep, output_size};
use crate::labels::Labels;
use crate::prepare::Prepared;
use crate::value::Value;

impl Machine {
    /// Resumes the task on top of the stack.
    ///
    /// The task is a small state machine of its own: each resumption answers with the step it
    /// wants next. The steps that need nothing from the machine loop here (a charge, a
    /// callback that finishes at once); every other step parks the task on the stack and sets
    /// the machine's next mode.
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
                    self.park_task(task, class, n, loc);
                    let req = self.effect_request(e.builtin, e.args, e.site, loc, Some(e.spec));
                    self.mode = Mode::Effect(req);
                    return;
                }
                Ok(TaskStep::Host(h)) => {
                    self.park_task(task, class, n, loc);
                    return self.task_host(p, *h, loc);
                }
                Ok(TaskStep::Subtask(child)) => {
                    self.park_task(task, class, n, loc);
                    self.park_task(child, Class::Const, 0, loc);
                    return self.drive_task(p, Resume::Start);
                }
                Ok(TaskStep::Fit(f)) => {
                    self.park_task(task, class, n, loc);
                    self.frames.flush(self.steps);
                    let at = self.at_site(f.site, loc);
                    self.mode = Mode::Control(crate::control::ControlReq::Fit { at, rec: f.rec });
                    return;
                }
                Ok(TaskStep::Select(f)) => {
                    self.park_task(task, class, n, loc);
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
                    self.park_task(task, class, n, loc);
                    self.task_fork(*f, loc);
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
            match self.task_callback(p, task, class, n, loc, &f, args) {
                Some((resumed, v)) => {
                    task = resumed;
                    input = Resume::Value(v);
                }
                None => return,
            }
        }
    }

    /// A task's plain host call (its task already parked). A dispatch of calls that include
    /// Ratio tools (R-HL/S1) runs as a routing task above the parked one, whose answer it
    /// becomes; any other call is an effect.
    fn task_host(&mut self, p: &Prepared, h: crate::builtins::HostStep, loc: Loc) {
        if let Some(route) = self.route_task(&h.builtin, &h.args, h.site) {
            self.ctl.push(K::Task {
                task: route,
                class: Class::Const,
                n: 0,
                loc,
            });
            return self.drive_task(p, Resume::Start);
        }
        if let Err(e) =
            crate::model::agent_reports::check_authority(p, &self.frames.top().ctx, &h, loc)
        {
            return self.fail(e);
        }
        let req = self.effect_request(h.builtin, h.args, h.site, loc, None);
        self.mode = Mode::Effect(req);
    }

    /// Puts the task back on the stack, to resume when what it waits for arrives.
    pub(super) fn park_task(&mut self, task: Box<dyn Task>, class: Class, n: u64, loc: Loc) {
        self.ctl.push(K::Task {
            task,
            class,
            n,
            loc,
        });
    }

    /// A task's concurrent construct: its branches run, and a fold's step rides on the join.
    fn task_fork(&mut self, f: crate::model::Fork, loc: Loc) {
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
            fs.fold = Some(super::fold::FoldState { step, init });
        }
    }

    /// The callback `f` a task asked for. A simple one is evaluated directly: its value
    /// comes back (`Some`, with the task) to resume it at once, unless a checkpoint is due
    /// first; otherwise the task is parked and the machine's next mode is set (`None`).
    #[allow(
        clippy::too_many_arguments,
        reason = "a parked task's parts and the callback"
    )]
    fn task_callback(
        &mut self,
        p: &Prepared,
        task: Box<dyn Task>,
        class: Class,
        n: u64,
        loc: Loc,
        f: &Value,
        args: CallArgs,
    ) -> Option<(Box<dyn Task>, Value)> {
        let end = if let Some(func) = self.fast_target(p, f, &args) {
            self.fast_call(p, func, f, args, loc)
        } else {
            self.park_task(task, class, n, loc);
            self.invoke(p, f, args, &[], loc);
            return None;
        };
        if let FastEnd::Value(v) = end {
            return Some((task, v));
        }
        self.park_task(task, class, n, loc);
        match end {
            FastEnd::Raised(e) => self.fail(e),
            FastEnd::YieldAfter(v) => self.mode = Mode::Ret(v),
            FastEnd::Suspended(state) => {
                self.ctl.push(K::Fast(state));
                self.mode = Mode::Fast;
            }
            FastEnd::Value(_) => {}
        }
        None
    }
}
