//! Direct evaluation of simple callbacks.
//!
//! A built-in that calls a function back (`list.map`, `filter`, `fold`, `map.map_values`, …)
//! hands the machine a function value and its arguments ([`TaskStep::Invoke`]). When the
//! function is **simple** ([`FastBody`]), the machine evaluates its compiled body here instead of
//! entering it: no continuation frame per node, no vector of gathered operands, no trip through
//! [`Machine::run`] per node. What it does is the walk's, transition by transition:
//!
//! - the call: the callee's labels added to its value, the call-depth check before any slot is
//!   pushed, the callee's locals on the slot stack, one step per parameter pattern
//!   ([`Machine::matches`]);
//! - each node: its step as it is entered ([`Machine::charge`]), each gathered operand's heap
//!   slot (from the frame credit, [`super::Credit`]) and their return when the node is
//!   finished, the node's value through the functions the walk's `finish` calls
//!   ([`Machine::binary`], [`Machine::index_node`], [`super::unary_value`],
//!   [`super::field_value`], [`Machine::call_builtin`]), and the labels `and`, `or` and `??`
//!   add;
//! - a fault: raised as the walk raises it, after giving back what the walk's unwinding gives
//!   back (the gathered slots, the callee's locals and its call depth).
//!
//! It is resumable: when a charge makes a checkpoint due, it stops at the next point the walk
//! would return to [`Machine::run`] ([`K::Fast`], [`Mode::Fast`]), so yields and cancellations
//! happen where they did. A callee that is not simple, a call whose arguments do not fit its
//! parameters, the fast paths turned off ([`Prepared::fast_paths`]) or a pool that a built-in in
//! the body could run on all take the general walk.
//!
//! [`TaskStep::Invoke`]: crate::builtins::TaskStep::Invoke

use crate::builtins::CallArgs;
use crate::error::{Kind, RtError, raise};
use crate::heap::cost;
use crate::labels::Labels;
use crate::prepare::{FastOp, PCallee, PItemKind, PKind, Prepared};
use crate::value::{Repr, Value};

use super::Machine;
use super::helpers::{Short, arrange, field_value, unary_value};
use super::state::{K, Mode, Signal};
use super::types::fault;

/// A simple callback stopped at a checkpoint ([`K::Fast`]).
#[derive(Debug)]
pub(super) struct FastState {
    func: u32,
    /// The next op.
    pc: usize,
    stack: Vec<Value>,
    labels: Vec<Labels>,
    /// How many values on `stack` the nodes being finished hold (each charged a heap slot).
    pub(super) held: u64,
    /// The callee's own labels, which its value gets.
    callee: Labels,
}

/// How a simple callback's evaluation ended for now.
pub(super) enum FastEnd {
    /// Its value: the built-in resumes with it at once.
    Value(Value),
    /// Its value, with a checkpoint due: the built-in resumes after it.
    YieldAfter(Value),
    /// It raised (its frames are gone, as the walk's unwinding would leave them).
    Raised(RtError),
    /// A checkpoint is due before its next op.
    Suspended(Box<FastState>),
}

impl Machine {
    /// The function a built-in's callback `f` with `args` would enter, when the fast paths are
    /// on and its body may be evaluated directly ([`FastBody`]): every precondition the
    /// direct evaluation relies on is checked here, and any that fails takes the walk.
    ///
    /// [`FastBody`]: crate::prepare::FastBody
    pub(super) fn fast_target(&self, p: &Prepared, f: &Value, args: &CallArgs) -> Option<u32> {
        if !p.fast_paths() {
            return None;
        }
        let func = match &f.repr {
            Repr::Closure(c) => c.func,
            Repr::Item(i) => match p.items.get(*i as usize)?.kind {
                PItemKind::Func(func) => func,
                _ => return None,
            },
            _ => return None,
        };
        let pf = p.funcs.get(func as usize)?;
        let body = pf.fast.as_ref()?;
        // A built-in in the body that could go to the pool would suspend mid-body.
        if body.offloadable && self.offload.is_some() {
            return None;
        }
        // Missing or extra arguments: the walk raises or ignores them.
        if args.len() != pf.params.len() || args.iter().any(Option::is_none) {
            return None;
        }
        Some(func)
    }

    /// Calls the simple function `func` (the value `f`) with `args`, as [`Machine::invoke`]
    /// would, evaluating its body directly.
    pub(super) fn fast_call(
        &mut self,
        p: &Prepared,
        func: u32,
        f: &Value,
        mut args: CallArgs,
        loc: ratio_ir::Loc,
    ) -> FastEnd {
        let pf = &p.funcs[func as usize];
        self.fast_count += 1;
        // `enter_as`: overrides are for harness calls only.
        self.pending_override = None;
        if self.depth >= self.limits.call_depth {
            return FastEnd::Raised(raise(
                p,
                Kind::Budget("call_depth"),
                "the call depth limit was reached",
                Labels::NONE,
                loc,
            ));
        }
        self.depth += 1;
        self.push_env(pf.slots, self.level);
        if let Repr::Closure(c) = &f.repr {
            for (s, v) in &c.captured {
                if let Some(slot) = self.slots.get_mut(self.base + *s as usize) {
                    slot.value = v.clone();
                }
            }
        }
        // `bind_params`: one step per pattern node (a binding or `_`).
        for (i, (pat, _)) in pf.params.iter().enumerate() {
            let v = args.get_mut(i).and_then(Option::take).unwrap_or_default();
            match self.matches(p, *pat, &v, loc) {
                Ok(true) => {}
                Ok(false) => {
                    let e = raise(
                        p,
                        Kind::Invalid,
                        "an argument does not match its parameter",
                        v.labels,
                        loc,
                    );
                    return self.fast_unwind(0, e);
                }
                Err(e) => return self.fast_unwind(0, e),
            }
        }
        self.fast_stack.clear();
        self.fast_labels.clear();
        if let Some(body) = &pf.fast {
            self.fast_stack.reserve(body.depth as usize);
        }
        self.fast_run(p, func, 0, 0, f.labels)
    }

    /// Continues the simple callback stopped on top of the stack ([`Mode::Fast`]).
    pub(super) fn fast_resume(&mut self, p: &Prepared) {
        let Some(K::Fast(state)) = self.ctl.pop() else {
            return self.invalid(
                "no callback to resume",
                Labels::NONE,
                ratio_ir::Loc::default(),
            );
        };
        let FastState {
            func,
            pc,
            stack,
            labels,
            held,
            callee,
        } = *state;
        self.fast_stack = stack;
        self.fast_labels = labels;
        match self.fast_run(p, func, pc, held, callee) {
            FastEnd::Value(v) => self.drive_task(p, crate::builtins::Resume::Value(v)),
            FastEnd::YieldAfter(v) => self.mode = Mode::Ret(v),
            FastEnd::Raised(e) => self.fail(e),
            FastEnd::Suspended(state) => {
                self.ctl.push(K::Fast(state));
                self.mode = Mode::Fast;
            }
        }
    }

    /// What the walk's unwinding through a simple callback's frames gives back: the slots its
    /// nodes hold, its locals and its call depth.
    fn fast_unwind(&mut self, held: u64, e: RtError) -> FastEnd {
        self.credit.give(slots_of_u64(held));
        self.fast_stack.clear();
        self.fast_labels.clear();
        self.pop_env();
        self.depth = self.depth.saturating_sub(1);
        FastEnd::Raised(e)
    }

    /// Runs the ops of `func`'s body from `pc` on.
    fn fast_run(
        &mut self,
        p: &Prepared,
        func: u32,
        mut pc: usize,
        mut held: u64,
        callee: Labels,
    ) -> FastEnd {
        let Some(body) = p.funcs.get(func as usize).and_then(|f| f.fast.as_ref()) else {
            let e = raise(
                p,
                Kind::Invalid,
                "a callback lost its body",
                Labels::NONE,
                ratio_ir::Loc::default(),
            );
            return self.fast_unwind(held, e);
        };
        while let Some(&op) = body.ops.get(pc) {
            // The walk returns to `run` between any two of its transitions: a checkpoint due
            // is taken here.
            if self.yield_due {
                return FastEnd::Suspended(Box::new(FastState {
                    func,
                    pc,
                    stack: std::mem::take(&mut self.fast_stack),
                    labels: std::mem::take(&mut self.fast_labels),
                    held,
                    callee,
                }));
            }
            pc += 1;
            if let Err(e) = self.fast_op(p, op, &mut pc, &mut held) {
                return self.fast_unwind(held, e);
            }
        }
        let v = self.fast_stack.pop().unwrap_or_default();
        // `CallRet`, then the callee's labels (`K::AddLabels`).
        self.pop_env();
        self.depth = self.depth.saturating_sub(1);
        let v = if callee.is_empty() {
            v
        } else {
            v.with_labels(callee)
        };
        if self.yield_due {
            FastEnd::YieldAfter(v)
        } else {
            FastEnd::Value(v)
        }
    }

    /// One transition of the walk.
    fn fast_op(
        &mut self,
        p: &Prepared,
        op: FastOp,
        pc: &mut usize,
        held: &mut u64,
    ) -> Result<(), RtError> {
        match op {
            FastOp::Leaf(node) => {
                let n = p.node(node);
                self.charge(1, n.loc)?;
                let v = match &n.kind {
                    PKind::Const(v) => v.clone(),
                    PKind::Local(s) => self.read_local(*s, n.loc)?,
                    _ => return Err(not_simple(p, n.loc)),
                };
                self.fast_stack.push(v);
            }
            FastOp::Open(node) => self.charge(1, p.node(node).loc)?,
            // `eval` of the block, then `block_next` of its one statement, in one transition.
            FastOp::Block(node) => {
                let loc = p.node(node).loc;
                self.charge(1, loc)?;
                self.charge(1, loc)?;
            }
            FastOp::Hold(node) => {
                self.credit
                    .take(&self.heap, cost::SLOT)
                    .map_err(|f| fault(p, f, Labels::NONE, p.node(node).loc))?;
                *held += 1;
            }
            FastOp::Finish(node, n) => {
                self.credit
                    .take(&self.heap, cost::SLOT)
                    .map_err(|f| fault(p, f, Labels::NONE, p.node(node).loc))?;
                // The node's operands are given back as it is finished.
                let n = u64::from(n);
                self.credit.give(slots_of_u64(n));
                *held = held.saturating_sub(n - 1);
                let v = self.fast_finish(p, node, n)?;
                self.fast_stack.push(v);
            }
            FastOp::Call0(node) => {
                self.charge(1, p.node(node).loc)?;
                let v = self.fast_finish(p, node, 0)?;
                self.fast_stack.push(v);
            }
            FastOp::Test(node, end) => {
                let a = self.fast_stack.pop().unwrap_or_default();
                let short = match &p.node(node).kind {
                    PKind::And(..) => Short::And,
                    PKind::Or(..) => Short::Or,
                    PKind::Coalesce(..) => Short::Coalesce,
                    _ => return Err(not_simple(p, p.node(node).loc)),
                };
                if short.decides(&a) {
                    self.fast_stack.push(a);
                    *pc = end as usize;
                } else {
                    // Which side was taken depends on the left side.
                    self.fast_labels.push(a.labels);
                }
            }
            FastOp::Join => {
                let b = self.fast_stack.pop().unwrap_or_default();
                let l = self.fast_labels.pop().unwrap_or_default();
                self.fast_stack.push(b.with_labels(l));
            }
        }
        Ok(())
    }

    /// The value of `node` from its `n` operands on top of the value stack, as the walk's
    /// `finish` makes it.
    fn fast_finish(&mut self, p: &Prepared, node: u32, n: u64) -> Result<Value, RtError> {
        let pn = p.node(node);
        let loc = pn.loc;
        match &pn.kind {
            PKind::Unary(op, _) => {
                let v = self.fast_stack.pop().unwrap_or_default();
                unary_value(p, *op, &v, loc)
            }
            PKind::Field(_, name) => {
                let v = self.fast_stack.pop().unwrap_or_default();
                field_value(p, &v, name, loc)
            }
            PKind::Binary(op, _, _) => {
                let b = self.fast_stack.pop().unwrap_or_default();
                let a = self.fast_stack.pop().unwrap_or_default();
                self.binary(p, *op, &a, &b, loc)
            }
            PKind::Index(_, _) => {
                let k = self.fast_stack.pop().unwrap_or_default();
                let c = self.fast_stack.pop().unwrap_or_default();
                self.index_node(&c, &k, loc)
            }
            PKind::Call {
                callee: PCallee::Builtin(b),
                order,
                type_args,
                ..
            } => {
                let at = self
                    .fast_stack
                    .len()
                    .saturating_sub(usize::try_from(n).unwrap_or(usize::MAX));
                let vals = self.fast_stack.split_off(at);
                let args = arrange(order, vals);
                // `dispatch`.
                self.site_hint = pn.site;
                self.node_hint = node;
                self.call_builtin(p, *b, &args, type_args, loc);
                match std::mem::replace(&mut self.mode, Mode::Done) {
                    Mode::Ret(v) => Ok(v),
                    Mode::Unwind(Signal::Raise(e)) => Err(e),
                    // A pure built-in that is not on the pool returns or raises: anything else
                    // is a defect, refused rather than carried on from.
                    _ => Err(not_simple(p, loc)),
                }
            }
            _ => Err(not_simple(p, loc)),
        }
    }
}

fn slots_of_u64(n: u64) -> u64 {
    cost::SLOT.saturating_mul(n)
}

/// A body the preparation compiled holds a node direct evaluation does not know (a defect).
fn not_simple(p: &Prepared, loc: ratio_ir::Loc) -> RtError {
    raise(
        p,
        Kind::Invalid,
        "a callback compiled for direct evaluation holds a node it cannot evaluate",
        Labels::NONE,
        loc,
    )
}
