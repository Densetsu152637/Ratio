//! Returning a value to the frame below: the dispatch on kinds of continuation frame.

use ratio_ir::Loc;

use super::Machine;
use super::helpers::{Short, arm_of};
use super::state::Held;
use super::state::{Iter, K, Mode, Phase};
use super::types::Outcome;
use crate::builtins::CallArgs;
use crate::builtins::Class;
use crate::builtins::Resume;
use crate::builtins::Task;
use crate::error::{Kind, raise};
use crate::host::FrameOutcome;
use crate::labels::Labels;
use crate::prepare::NodeId;
use crate::prepare::PatId;
use crate::prepare::{PKind, PPrompt, Prepared};
use crate::value::{Repr, Value};

impl Machine {
    // ---- returning a value to the frame below ----

    /// Returns `v` to the frame on top of the stack: the single dispatch on the kind of
    /// frame, which is the machine's continuation. An empty stack ends the evaluation.
    ///
    /// The frames fall into phases, in the order of `K`:
    /// - gathering: `Collect`, `Assign` and `Section` collect the values of children, then
    ///   finish the node;
    /// - statements: `Block`, `Let`, `Var`, `Discard` and `Defers` run a block's statements
    ///   and its deferred ones;
    /// - branching: `If`, `IfLet`, `And`, `Or`, `Coalesce`, `Opt`, `Match`, `Guard` and
    ///   `AddLabels` choose a continuation from the value or relabel it;
    /// - loops: `LoopInit` and `Loop` start and advance iteration;
    /// - calls: `Entry` binds parameters, `CallRet` returns from a call, `Override` applies a
    ///   call's overrides, `Task` resumes a built-in task and `Try` passes the value through;
    /// - concurrency: `BranchRoot`, `Join`, `TimeoutDur` and `TimeoutScope`;
    /// - built-in answers: `Produce`, `MemoArg`, `StateInit`, `StateUpdate`, `Retry`,
    ///   and the waits the scheduler answers (`CacheWait`, `Clock`, `Sleep`, `Reading`,
    ///   `RetrySleep`), which a value never reaches;
    /// - constant-evaluation frames: `Const`;
    /// - prompts: `PromptRoot`, `PromptRun`, `PromptIf`, `PromptForInit`, `PromptFor`;
    /// - frames: `Open`, `WithCfg`, `FrameClose`;
    /// - `Effect` and `Fast`: a value never reaches them (the host's answer and a stopped
    ///   simple callback resume through their own paths).
    ///
    /// Arms of more than a few lines are the `ret_*` methods below.
    #[allow(clippy::too_many_lines, reason = "one arm per kind of frame")]
    pub(super) fn ret(&mut self, p: &Prepared, v: Value) {
        let Some(k) = self.ctl.pop() else {
            self.outcome = Some(Outcome::Returned(v));
            self.mode = Mode::Done;
            return;
        };
        match k {
            K::Collect { node, next, vals } => self.ret_collect(p, v, node, next, vals),
            K::Block { node, next, defers } => {
                self.ctl.push(K::Block { node, next, defers });
                self.block_next(p, v);
            }
            K::Let(pat) => self.ret_let(p, &v, pat),
            K::Var(slot) => {
                self.set(slot, v);
                self.block_next(p, Value::unit());
            }
            K::Assign {
                block,
                stmt,
                next,
                vals,
            } => self.ret_assign(p, v, block, stmt, next, vals),
            K::Discard => self.next_defer(),
            K::Defers { .. } => self.invalid(
                "a value returned to a defer frame",
                Labels::NONE,
                Loc::default(),
            ),
            K::If(then, else_) => self.ret_if(&v, then, else_),
            K::IfLet(node) => self.ret_if_let(p, &v, node),
            K::And(b) => self.short(Short::And, b, v),
            K::Or(b) => self.short(Short::Or, b, v),
            K::Coalesce(b) => self.short(Short::Coalesce, b, v),
            K::AddLabels(l) => self.mode = Mode::Ret(v.with_labels(l)),
            K::Opt(slot, then) => self.ret_opt(v, slot, then),
            K::Match(node) => self.match_arm(p, node, v, 0, false, Labels::NONE),
            K::Guard {
                node,
                value,
                arm,
                catch,
                seen,
            } => self.ret_guard(p, &v, node, value, arm, catch, seen),
            K::LoopInit(node) => self.ret_loop_init(p, &v, node),
            K::Loop { node, iter, phase } => self.ret_loop(p, &v, node, iter, phase),
            K::CallRet => {
                self.pop_env();
                self.depth = self.depth.saturating_sub(1);
                self.mode = Mode::Ret(v);
            }
            K::Open(o) => {
                self.opening = self.opening.saturating_sub(1);
                self.open_harness(p, &o, Some(&v));
            }
            K::WithCfg(node) => self.open_block(p, node, &v),
            K::Override { node, f, args } => {
                self.pending_override = Some(v);
                self.dispatch(p, node, f, args);
            }
            K::FrameClose => self.ret_frame_close(v),
            K::Entry { func, next, args } => self.ret_entry(p, &v, func, next, args),
            K::Task {
                task,
                class,
                n,
                loc,
            } => self.ret_task(p, v, task, class, n, loc),
            K::Try(_) => self.mode = Mode::Ret(v),
            K::BranchRoot => {
                self.outcome = Some(Outcome::Returned(v));
                self.mode = Mode::Done;
            }
            K::MemoArg { memo, arg, loc } => self.memo_lookup(&memo, arg, &v, loc),
            K::Produce { lookup, registered } => self.produced(&lookup, registered, v),
            K::StateInit { package, op, loc } => self.state_initialised(&package, *op, v, loc),
            K::StateUpdate { package, ty, loc } => self.state_updated(&package, ty, v, loc),
            // Which attempt's value this is depended on the retry's arguments.
            K::Retry(r) => self.mode = Mode::Ret(v.with_labels(r.labels())),
            K::CacheWait(_) | K::Clock { .. } | K::Sleep | K::Reading { .. } | K::RetrySleep(_) => {
                self.invalid(
                    "a value returned to a built-in waiting for the scheduler",
                    Labels::NONE,
                    Loc::default(),
                );
            }
            K::Join(_) => self.invalid(
                "a value returned to a construct waiting for its branches",
                Labels::NONE,
                Loc::default(),
            ),
            K::TimeoutDur(node) => self.enter_timeout(p, node, &v),
            K::TimeoutScope { .. } => self.mode = Mode::Ret(v),
            K::Const(i) => {
                self.pop_env();
                self.consts[i as usize] = Some(v.clone());
                self.mode = Mode::Ret(v);
            }
            K::PromptRoot { trusted } => {
                let sections = self.prompts.pop().unwrap_or_default();
                match Value::new_prompt(&self.heap, sections, trusted) {
                    Ok(v) => self.mode = Mode::Ret(v),
                    Err(f) => self.fault_at(f, Labels::NONE, Loc::default()),
                }
            }
            K::PromptRun { list, idx } => self.prompt_next(p, list, idx),
            K::Section { list, idx, vals } => self.ret_section(p, v, list, idx, vals),
            K::PromptIf(then, else_) => match v.as_bool() {
                Some(true) => self.push_prompt_run(then),
                Some(false) => self.push_prompt_run(else_),
                None => self.invalid("a prompt `if` that is not a Bool", v.labels, Loc::default()),
            },
            K::PromptForInit { list, idx } => self.ret_prompt_for_init(p, &v, list, idx),
            K::PromptFor { pat, body, iter } => {
                self.ctl.push(K::PromptFor { pat, body, iter });
                self.prompt_for_next(p);
            }
            K::Effect => self.invalid("an effect frame out of order", Labels::NONE, Loc::default()),
            K::Fast(_) => self.invalid(
                "a value returned to a callback evaluated directly",
                Labels::NONE,
                Loc::default(),
            ),
        }
    }

    /// The `Collect` arm of [`Machine::ret`].
    fn ret_collect(&mut self, p: &Prepared, v: Value, node: NodeId, next: u32, mut vals: Held) {
        if let Err(f) = vals.push(&mut self.credit, &self.heap, v) {
            vals.release(&mut self.credit);
            return self.fault_at(f, Labels::NONE, p.node(node).loc);
        }
        if let Some(x) = self.kid(node, next) {
            self.ctl.push(K::Collect {
                node,
                next: next + 1,
                vals,
            });
            self.mode = Mode::Eval(x);
        } else {
            let vals = vals.into_vals(&mut self.credit);
            self.finish(p, node, vals);
        }
    }

    /// The `Let` arm of [`Machine::ret`].
    fn ret_let(&mut self, p: &Prepared, v: &Value, pat: PatId) {
        let loc = Loc::default();
        match self.matches(p, pat, v, loc) {
            Ok(true) => self.block_next(p, Value::unit()),
            Ok(false) => self.invalid("a `let` pattern did not match", v.labels, loc),
            Err(e) => self.fail(e),
        }
    }

    /// The `Assign` arm of [`Machine::ret`].
    fn ret_assign(
        &mut self,
        p: &Prepared,
        v: Value,
        block: NodeId,
        stmt: u32,
        next: u32,
        mut vals: Held,
    ) {
        if let Err(f) = vals.push(&mut self.credit, &self.heap, v) {
            vals.release(&mut self.credit);
            return self.fault_at(f, Labels::NONE, Loc::default());
        }
        self.ctl.push(K::Assign {
            block,
            stmt,
            next,
            vals,
        });
        self.assign_next(p);
    }

    /// The `If` arm of [`Machine::ret`].
    fn ret_if(&mut self, v: &Value, then: NodeId, else_: Option<NodeId>) {
        match v.as_bool() {
            // The value carries the condition's own labels (chapter 03).
            Some(true) => self.branch(then, v.labels),
            Some(false) => match else_ {
                Some(e) => self.branch(e, v.labels),
                None => self.mode = Mode::Ret(Value::unit().with_labels(v.labels)),
            },
            None => self.invalid(
                "an `if` condition that is not a Bool",
                v.labels,
                Loc::default(),
            ),
        }
    }

    /// The `IfLet` arm of [`Machine::ret`].
    fn ret_if_let(&mut self, p: &Prepared, v: &Value, node: NodeId) {
        let pn = p.node(node);
        let PKind::IfLet {
            pat,
            unwrap,
            then,
            else_,
            ..
        } = &pn.kind
        else {
            return;
        };
        let mut seen = Labels::NONE;
        let hit = self.test_let(p, *pat, *unwrap, v, pn.loc, &mut seen);
        match hit {
            Ok(true) => self.branch(*then, seen),
            Ok(false) => match else_ {
                Some(e) => self.branch(*e, seen),
                None => self.mode = Mode::Ret(Value::unit().with_labels(seen)),
            },
            Err(e) => self.fail(e),
        }
    }

    /// The `Opt` arm of [`Machine::ret`].
    fn ret_opt(&mut self, v: Value, slot: u32, then: NodeId) {
        if v.is_none() {
            self.mode = Mode::Ret(v);
        } else {
            self.ctl.push(K::AddLabels(v.labels));
            self.set(slot, v);
            self.mode = Mode::Eval(then);
        }
    }

    /// The `Guard` arm of [`Machine::ret`].
    #[allow(clippy::too_many_arguments, reason = "the fields of a guard frame")]
    fn ret_guard(
        &mut self,
        p: &Prepared,
        v: &Value,
        node: NodeId,
        value: Value,
        arm: u32,
        catch: bool,
        seen: Labels,
    ) {
        // Every guard result evaluated decides the value (chapter 03).
        let seen = seen | v.labels;
        match v.as_bool() {
            Some(true) => {
                let body = arm_of(p, node, arm, catch).map(|a| a.body);
                match body {
                    Some(b) => self.branch(b, seen),
                    None => {
                        self.invalid("an arm out of range", Labels::NONE, Loc::default());
                    }
                }
            }
            _ => self.match_arm(p, node, value, arm + 1, catch, seen),
        }
    }

    /// The `LoopInit` arm of [`Machine::ret`].
    fn ret_loop_init(&mut self, p: &Prepared, v: &Value, node: NodeId) {
        let pn = p.node(node);
        let iter = match &pn.kind {
            PKind::Repeat(..) => match v.as_int() {
                Some(n) => Ok(Iter::Repeat(n.max(0))),
                None => Err(raise(
                    p,
                    Kind::Invalid,
                    "`repeat` needs an Int",
                    v.labels,
                    pn.loc,
                )),
            },
            _ => match &v.repr {
                Repr::List(l) => Ok(Iter::List(l.cursor(), v.labels)),
                Repr::Map(m) => Ok(Iter::Map(m.cursor(), v.labels)),
                Repr::Range(r) => Ok(Iter::Range {
                    next: i128::from(r.start),
                    end: i128::from(r.end) + i128::from(r.inclusive),
                    labels: v.labels,
                }),
                _ => Err(raise(
                    p,
                    Kind::Invalid,
                    "`for` iterates lists, ranges and maps",
                    v.labels,
                    pn.loc,
                )),
            },
        };
        match iter {
            Ok(iter) => {
                self.ctl.push(K::Loop {
                    node,
                    iter,
                    phase: Phase::Body,
                });
                self.loop_next(p, pn.loc);
            }
            Err(e) => self.fail(e),
        }
    }

    /// The `Loop` arm of [`Machine::ret`].
    fn ret_loop(&mut self, p: &Prepared, v: &Value, node: NodeId, mut iter: Iter, phase: Phase) {
        let pn = p.node(node);
        if phase == Phase::Cond {
            let go = match &pn.kind {
                PKind::While(..) => match v.as_bool() {
                    Some(b) => Ok(b),
                    None => Err(raise(
                        p,
                        Kind::Invalid,
                        "a `while` condition that is not a Bool",
                        v.labels,
                        pn.loc,
                    )),
                },
                PKind::WhileLet { pat, unwrap, .. } => {
                    let mut seen = Labels::NONE;
                    let hit = self.test_let(p, *pat, *unwrap, v, pn.loc, &mut seen);
                    if let Iter::While(acc) = &mut iter {
                        *acc |= seen;
                    }
                    hit
                }
                _ => Ok(false),
            };
            match go {
                Ok(true) => {
                    let body = match &pn.kind {
                        PKind::While(_, b) | PKind::WhileLet { body: b, .. } => *b,
                        _ => return,
                    };
                    self.ctl.push(K::Loop {
                        node,
                        iter,
                        phase: Phase::Body,
                    });
                    self.mode = Mode::Eval(body);
                }
                Ok(false) => {
                    let labels = match iter {
                        Iter::While(acc) => acc,
                        _ => Labels::NONE,
                    };
                    self.mode = Mode::Ret(Value::unit().with_labels(labels));
                }
                Err(e) => self.fail(e),
            }
        } else {
            self.ctl.push(K::Loop { node, iter, phase });
            self.loop_next(p, pn.loc);
        }
    }

    /// The `FrameClose` arm of [`Machine::ret`].
    fn ret_frame_close(&mut self, v: Value) {
        if self.fence_holds() {
            self.ctl.push(K::FrameClose);
            self.mode = Mode::Ret(v);
            return;
        }
        self.close_top(FrameOutcome::Returned);
        if self.refuses_secret(&v) {
            let e = self.sees_refusal("a harness returned a secret");
            return self.fail(e);
        }
        self.mode = Mode::Ret(v);
    }

    /// The `Entry` arm of [`Machine::ret`].
    fn ret_entry(&mut self, p: &Prepared, v: &Value, func: u32, next: u32, args: CallArgs) {
        let pat = p.funcs[func as usize]
            .params
            .get(next as usize)
            .map(|(pat, _)| *pat);
        let loc = Loc::default();
        match pat.map(|pat| self.matches(p, pat, v, loc)) {
            Some(Ok(true)) => self.bind_params(p, func, next + 1, args, loc),
            Some(Ok(false)) | None => {
                self.invalid("a default does not match its parameter", v.labels, loc);
            }
            Some(Err(e)) => self.fail(e),
        }
    }

    /// The `Task` arm of [`Machine::ret`].
    fn ret_task(
        &mut self,
        p: &Prepared,
        v: Value,
        task: Box<dyn Task>,
        class: Class,
        n: u64,
        loc: Loc,
    ) {
        self.ctl.push(K::Task {
            task,
            class,
            n,
            loc,
        });
        self.drive_task(p, Resume::Value(v));
    }

    /// The `Section` arm of [`Machine::ret`].
    fn ret_section(&mut self, p: &Prepared, v: Value, list: u32, idx: u32, mut vals: Held) {
        if let Err(f) = vals.push(&mut self.credit, &self.heap, v) {
            vals.release(&mut self.credit);
            return self.fault_at(f, Labels::NONE, Loc::default());
        }
        self.section_next(p, list, idx, vals);
    }

    /// The `PromptForInit` arm of [`Machine::ret`].
    fn ret_prompt_for_init(&mut self, p: &Prepared, v: &Value, list: u32, idx: u32) {
        let Some(PPrompt::For(pat, _, body)) = p.prompts[list as usize].get(idx as usize) else {
            return;
        };
        let iter = match &v.repr {
            Repr::List(l) => Iter::List(l.cursor(), v.labels),
            Repr::Map(m) => Iter::Map(m.cursor(), v.labels),
            Repr::Range(r) => Iter::Range {
                next: i128::from(r.start),
                end: i128::from(r.end) + i128::from(r.inclusive),
                labels: v.labels,
            },
            _ => {
                return self.invalid(
                    "a prompt `for` over something that is not iterable",
                    v.labels,
                    Loc::default(),
                );
            }
        };
        self.ctl.push(K::PromptFor {
            pat: *pat,
            body: *body,
            iter,
        });
        self.prompt_for_next(p);
    }
}
