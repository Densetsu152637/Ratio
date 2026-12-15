//! Calling built-ins: what a call pays before it runs, running it, and finishing pure calls.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::{BuiltinWork, K, Mode, Paid, Ran, Waiting, large, output_part, run_pure};
use super::types::{Cx, fault};
use crate::builtins::{Builtin, Class, Compiled, Imp, Resume, output_size, pre_work};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::labels::Labels;
use crate::ops::steps_for;
use crate::pool::PoolSession;
use crate::prepare::Prepared;
use crate::value::{Fault, Value};

impl Machine {
    /// What a built-in call pays before it runs, in order: its pattern compiled (a `re`
    /// built-in's program size is part of the charge), the characters sizing reads, the part of
    /// the charge the arguments fix, and its working memory, held until it finishes. `None`
    /// when a charge failed (the machine is then raising).
    pub(super) fn pay_builtin(
        &mut self,
        builtin: Builtin,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Option<Paid> {
        let regex = if builtin.regex() {
            match self.compiled(args, loc) {
                Ok(r) => r,
                Err(e) => {
                    self.fail(e);
                    return None;
                }
            }
        } else {
            None
        };
        let scan = builtin.scan_chars(args).div_ceil(64);
        if scan > 0
            && let Err(e) = self.charge(scan, loc)
        {
            self.fail(e);
            return None;
        }
        let sizes = builtin.sizes(args, regex.as_deref());
        let pre = steps_for(pre_work(builtin.class, sizes));
        if let Err(e) = self.charge(pre, loc) {
            self.fail(e);
            return None;
        }
        let Ok(scratch) = self.heap.alloc(sizes.scratch) else {
            self.fault_at(Fault::Heap, Labels::NONE, loc);
            return None;
        };
        Some(Paid {
            regex,
            n: sizes.n,
            pre,
            scratch,
        })
    }

    /// Runs a built-in its call has paid for ([`Machine::pay_builtin`]).
    pub(super) fn run_builtin(
        &mut self,
        p: &Prepared,
        builtin: Builtin,
        args: &[Option<Value>],
        type_args: &[u32],
        loc: Loc,
        paid: Paid,
    ) {
        match builtin.imp {
            Imp::Pure(_) => self.run_pure_builtin(p, builtin, args, type_args, loc, paid),
            Imp::Task(mk) => {
                let Paid { n, scratch, .. } = paid;
                drop(scratch);
                let mut cx = Cx {
                    p,
                    heap: &self.heap,
                    loc,
                    type_args,
                    debit: 0,
                    cancel: &self.cancel,
                    regex: None,
                    steps_left: 0,
                    work: 0,
                };
                let made = mk(&mut cx, args);
                match made {
                    Ok(mut task) => {
                        task.bind(self.node_hint, self.site_hint);
                        self.ctl.push(K::Task {
                            task,
                            class: builtin.class,
                            n,
                            loc,
                        });
                        self.drive_task(p, Resume::Start);
                    }
                    Err(e) => self.fail(e),
                }
            }
        }
    }

    /// Runs a pure built-in: on the pool when it is large enough to be worth offloading, else
    /// here.
    fn run_pure_builtin(
        &mut self,
        p: &Prepared,
        builtin: Builtin,
        args: &[Option<Value>],
        type_args: &[u32],
        loc: Loc,
        paid: Paid,
    ) {
        let Imp::Pure(f) = builtin.imp else {
            return;
        };
        let Paid {
            regex,
            n,
            pre,
            scratch,
        } = paid;
        // What the frame (and every enclosing scope) has left, not only the turn.
        let steps_left = self.frames.step_limit.saturating_sub(self.steps);
        if let Some(session) = self.offload_for(builtin, args, pre, steps_left) {
            let p = Arc::clone(&self.p);
            let heap = self.heap.clone();
            let cancel = self.cancel.clone();
            let args = args.to_vec();
            let type_args = type_args.to_vec();
            let job = session.submit(move || {
                // The arguments and the working memory stay charged until the job
                // ends, whether or not anyone still waits for it.
                let _scratch = scratch;
                if cancel.is_cancelled() {
                    // Cancelled while it was queued: it ends without running.
                    return Ran {
                        result: Err(raise(
                            &p,
                            Kind::Cancelled,
                            "the evaluation was cancelled",
                            Labels::NONE,
                            loc,
                        )),
                        debit: 0,
                        work: 0,
                    };
                }
                run_pure(
                    f, &p, &heap, &cancel, loc, &type_args, regex, steps_left, &args,
                )
            });
            self.mode = Mode::Wait(Box::new(Waiting {
                job,
                builtin,
                n,
                pre,
                loc,
            }));
        } else {
            let ran = run_pure(
                f,
                p,
                &self.heap,
                &self.cancel,
                loc,
                type_args,
                regex,
                steps_left,
                args,
            );
            drop(scratch);
            self.finish_pure(builtin, n, pre, loc, ran, false);
        }
    }

    /// The session to run this call on, when there is a pool and the call is large: an
    /// argument past the thresholds, a charge before running of more than
    /// [`crate::pool::OFFLOAD_STEPS`] (a heavy pattern over a short text), or a built-in that
    /// debits as it goes (an iteration over matches) when the steps left could pay for more.
    pub(super) fn offload_for(
        &self,
        builtin: Builtin,
        args: &[Option<Value>],
        pre: u64,
        steps_left: u64,
    ) -> Option<PoolSession> {
        let session = self.offload.as_ref()?;
        if !builtin.offloadable() {
            return None;
        }
        let t = session.thresholds();
        let heavy = pre > t.steps || (builtin.debits_as_it_goes() && steps_left > t.steps);
        (heavy || args.iter().flatten().any(|v| large(v, t))).then(|| session.clone())
    }

    /// The compiled pattern of a `re` call (its first argument), from the call site's cache.
    pub(super) fn compiled(
        &mut self,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Result<Option<Arc<Compiled>>, RtError> {
        let Some(pattern) = args
            .first()
            .and_then(Option::as_ref)
            .and_then(Value::as_text)
        else {
            return Ok(None);
        };
        self.re_cache
            .get(loc, pattern, &self.heap)
            .map(Some)
            .map_err(|_| fault(&self.p, Fault::Heap, Labels::NONE, loc))
    }

    /// Charges what a pure built-in's return still costs (the steps it debited as it worked,
    /// a `linear` built-in's output part) and returns or raises its result.
    pub(super) fn finish_pure(
        &mut self,
        builtin: Builtin,
        n: u64,
        pre: u64,
        loc: Loc,
        ran: Ran,
        pooled: bool,
    ) {
        let Ran {
            result,
            debit,
            work,
        } = ran;
        let mut charged = pre;
        if debit > 0 {
            if let Err(budget) = self.charge(debit, loc) {
                return self.fail(budget);
            }
            charged += debit;
        }
        match result {
            Ok(v) => {
                if builtin.class == Class::Linear {
                    let extra = output_part(n, output_size(&v));
                    if let Err(e) = self.charge(extra, loc) {
                        return self.fail(e);
                    }
                    charged += extra;
                }
                self.log_work(builtin.name, charged, work, pooled);
                self.mode = Mode::Ret(v);
            }
            Err(mut e) => {
                self.log_work(builtin.name, charged, work, pooled);
                // A built-in that ran out of the steps left (it debits as it goes) ran out of
                // the binding scope's: its caller may catch it as it would the machine's own.
                if e.class == ErrClass::Budget
                    && e.scope == 0
                    && e.budget(&self.p).as_deref() == Some("steps")
                {
                    e.scope = self.frames.step_scope;
                }
                self.fail(e);
            }
        }
    }

    #[cfg(debug_assertions)]
    pub(super) fn log_work(&mut self, name: &'static str, steps: u64, work: u64, offloaded: bool) {
        self.work_log.push(BuiltinWork {
            name,
            steps,
            work,
            offloaded,
        });
    }

    #[cfg(not(debug_assertions))]
    pub(super) fn log_work(&mut self, _: &'static str, _: u64, _: u64, _: bool) {}

    /// The output part of a `linear` charge.
    pub(super) fn charge_output(&mut self, n: u64, m: u64, loc: Loc) -> Result<(), RtError> {
        self.charge(output_part(n, m), loc)
    }
}
