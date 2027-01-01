//! Evaluating a node: the dispatch on kinds of node, blocks and deferred statements.

use ratio_ir::Loc;

use super::Machine;
use super::state::{Branches, Exit, Held, Iter, K, Mode, Phase, Signal};
use crate::error::{Kind, raise};
use crate::fork::ForkKind;
use crate::labels::Labels;
use crate::prepare::{NodeId, PCallee, PItemKind, PKind, PPart, PStep, PStmt, Prepared};
use crate::value::Value;

impl Machine {
    // ---- evaluation ----

    /// Child `i` of a node gathered by [`K::Collect`], if it has one.
    pub(super) fn kid(&self, node: NodeId, i: u32) -> Option<NodeId> {
        let i = i as usize;
        match &self.p.node(node).kind {
            PKind::Concat(xs) | PKind::Tuple(xs) | PKind::Par(xs) => xs.get(i).copied(),
            PKind::Show(x, _)
            | PKind::Field(x, _)
            | PKind::Is(x, _, _)
            | PKind::Unary(_, x)
            | PKind::ToolSet(x)
            | PKind::Raise(x) => (i == 0).then_some(*x),
            PKind::Return(x) | PKind::Break(x) => x.filter(|_| i == 0),
            PKind::List(items) => items.get(i).map(|(_, x)| *x),
            PKind::Record { parts, .. } => parts.get(i).map(|part| match part {
                PPart::Field(_, x) | PPart::Spread(x) => *x,
            }),
            PKind::Map(entries) => entries.get(i).map(|(_, x)| *x),
            PKind::Variant { payload, .. } => payload.filter(|_| i == 0),
            PKind::Binary(_, a, b) | PKind::Index(a, b) => match i {
                0 => Some(*a),
                1 => Some(*b),
                _ => None,
            },
            PKind::Call { callee, args, .. } => match callee {
                PCallee::Value(f) => {
                    if i == 0 {
                        Some(*f)
                    } else {
                        args.get(i - 1).copied()
                    }
                }
                _ => args.get(i).copied(),
            },
            PKind::Effect { args, .. } => args.get(i).copied(),
            _ => None,
        }
    }

    /// Evaluates a node: the single dispatch on its kind. Leaves and small forms answer in
    /// place; a form with children pushes the frame that gathers them (`K::Collect` and the
    /// like) and evaluates the first; the larger forms are the `eval_*` methods below.
    pub(super) fn eval(&mut self, p: &Prepared, node: NodeId) {
        let n = p.node(node);
        let loc = n.loc;
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        match &n.kind {
            PKind::Const(v) | PKind::ToolName(v) => self.mode = Mode::Ret(v.clone()),
            PKind::Local(s) => match self.read_local(*s, loc) {
                Ok(v) => self.mode = Mode::Ret(v),
                Err(e) => self.fail(e),
            },
            PKind::Item(i) => self.eval_item(p, loc, *i),
            PKind::Builtin(b) => self.mode = Mode::Ret(Value::builtin(*b)),
            PKind::Unsupported(what) => {
                let e = raise(p, Kind::Unsupported, what, Labels::NONE, loc);
                self.fail(e);
            }
            PKind::Invalid(what) => {
                let e = raise(p, Kind::Invalid, what, Labels::NONE, loc);
                self.fail(e);
            }
            PKind::Closure(func) => self.eval_closure(p, loc, *func),
            PKind::Block(stmts) => self.eval_block(p, node, stmts),
            PKind::If(c, t, e) => {
                self.ctl.push(K::If(*t, *e));
                self.mode = Mode::Eval(*c);
            }
            PKind::IfLet { value, .. } => {
                self.ctl.push(K::IfLet(node));
                self.mode = Mode::Eval(*value);
            }
            PKind::And(a, b) => {
                self.ctl.push(K::And(*b));
                self.mode = Mode::Eval(*a);
            }
            PKind::Or(a, b) => {
                self.ctl.push(K::Or(*b));
                self.mode = Mode::Eval(*a);
            }
            PKind::Coalesce(a, b) => {
                self.ctl.push(K::Coalesce(*b));
                self.mode = Mode::Eval(*a);
            }
            PKind::OptChain(o, slot, then) => {
                self.ctl.push(K::Opt(*slot, *then));
                self.mode = Mode::Eval(*o);
            }
            PKind::Match(s, _) => {
                self.ctl.push(K::Match(node));
                self.mode = Mode::Eval(*s);
            }
            PKind::For(_, x, _) | PKind::Repeat(x, _) => {
                self.ctl.push(K::LoopInit(node));
                self.mode = Mode::Eval(*x);
            }
            PKind::While(..) | PKind::WhileLet { .. } => {
                self.ctl.push(K::Loop {
                    node,
                    iter: Iter::While(Labels::NONE),
                    phase: Phase::Cond,
                });
                self.loop_next(p, loc);
            }
            PKind::Loop(_) => self.eval_loop(p, node, loc),
            PKind::Continue => self.mode = Mode::Unwind(Signal::Continue),
            PKind::Break(None) => self.mode = Mode::Unwind(Signal::Break(Value::unit())),
            PKind::Return(None) => self.mode = Mode::Unwind(Signal::Return(Value::unit())),
            PKind::Try(body, _) => {
                self.ctl.push(K::Try(node));
                self.mode = Mode::Eval(*body);
            }
            PKind::Prompt { list, trusted } => self.eval_prompt(*list, *trusted),
            PKind::Race(xs) => self.eval_race(node, loc, xs),
            PKind::Par(xs) => self.eval_par(p, node, loc, xs),
            PKind::Timeout(d, _, _) => {
                self.ctl.push(K::TimeoutDur(node));
                self.mode = Mode::Eval(*d);
            }
            PKind::With(config, _) => {
                self.ctl.push(K::WithCfg(node));
                self.mode = Mode::Eval(*config);
            }
            PKind::Override(call) => self.mode = Mode::Eval(*call),
            _ => match self.kid(node, 0) {
                Some(first) => {
                    self.ctl.push(K::Collect {
                        node,
                        next: 1,
                        vals: Held::new(),
                    });
                    self.mode = Mode::Eval(first);
                }
                None => self.finish(p, node, Vec::new()),
            },
        }
    }

    /// The `Item` arm of [`Machine::eval`].
    fn eval_item(&mut self, p: &Prepared, loc: Loc, i: u32) {
        match &p.items[i as usize].kind {
            PItemKind::Func(_) | PItemKind::Slot { .. } => self.mode = Mode::Ret(Value::item(i)),
            PItemKind::Const { node: c, slots } => {
                if let Some(v) = &self.consts[i as usize] {
                    self.mode = Mode::Ret(v.clone());
                } else {
                    self.push_env(*slots, 0);
                    self.ctl.push(K::Const(i));
                    self.mode = Mode::Eval(*c);
                }
            }
            PItemKind::State { .. } => {
                let e = raise(
                    p,
                    Kind::Unsupported,
                    "package state needs the host (stage 11)",
                    Labels::NONE,
                    loc,
                );
                self.fail(e);
            }
        }
    }

    /// The `Closure` arm of [`Machine::eval`].
    fn eval_closure(&mut self, p: &Prepared, loc: Loc, func: u32) {
        let f = &p.funcs[func as usize];
        let mut captured = Vec::with_capacity(f.captures.len());
        for (outer, own) in &f.captures {
            let v = self.get(*outer).unwrap_or_default();
            // Capturing reads the local: a frame without `secrets` may not.
            if self.refuses_secret(&v) {
                let e = self.sees_refusal("a secret local was captured");
                return self.fail(e);
            }
            captured.push((*own, v));
        }
        match Value::new_closure(&self.heap, func, captured) {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(f) => self.fault_at(f, Labels::NONE, loc),
        }
    }

    /// The `Block` arm of [`Machine::eval`].
    fn eval_block(&mut self, p: &Prepared, node: NodeId, stmts: &[PStmt]) {
        if stmts.is_empty() {
            self.mode = Mode::Ret(Value::unit());
        } else {
            self.ctl.push(K::Block {
                node,
                next: 0,
                defers: Vec::new(),
            });
            self.block_next(p, Value::unit());
        }
    }

    /// The `Loop` arm of [`Machine::eval`].
    fn eval_loop(&mut self, p: &Prepared, node: NodeId, loc: Loc) {
        self.ctl.push(K::Loop {
            node,
            iter: Iter::Forever,
            phase: Phase::Body,
        });
        self.loop_next(p, loc);
    }

    /// The `Prompt` arm of [`Machine::eval`].
    fn eval_prompt(&mut self, list: u32, trusted: bool) {
        self.prompts.push(Vec::new());
        self.ctl.push(K::PromptRoot { trusted });
        self.ctl.push(K::PromptRun { list, idx: 0 });
        self.mode = Mode::Ret(Value::unit());
    }

    /// The `Race` arm of [`Machine::eval`].
    fn eval_race(&mut self, node: NodeId, loc: Loc, xs: &[NodeId]) {
        if xs.is_empty() {
            return self.invalid("an empty race", Labels::NONE, loc);
        }
        self.fork(
            node,
            ForkKind::Race,
            Branches::Nodes(xs.to_vec()),
            None,
            Labels::NONE,
            loc,
        );
    }

    /// The `Par` arm of [`Machine::eval`].
    fn eval_par(&mut self, p: &Prepared, node: NodeId, loc: Loc, xs: &[NodeId]) {
        if xs.is_empty() {
            return self.finish(p, node, Vec::new());
        }
        self.fork(
            node,
            ForkKind::All,
            Branches::Nodes(xs.to_vec()),
            None,
            Labels::NONE,
            loc,
        );
    }

    /// Runs the next statement of the block on top of the stack (after `last`, the previous
    /// statement's value).
    pub(super) fn block_next(&mut self, p: &Prepared, last: Value) {
        let node = match self.ctl.last() {
            Some(K::Block { node, .. }) => *node,
            _ => return self.invalid("no block to continue", Labels::NONE, Loc::default()),
        };
        let pn = p.node(node);
        let PKind::Block(stmts) = &pn.kind else {
            return self.invalid("a block frame on something else", Labels::NONE, pn.loc);
        };
        loop {
            let i = match self.ctl.last_mut() {
                Some(K::Block { next, .. }) => {
                    let i = *next as usize;
                    *next += 1;
                    i
                }
                _ => return,
            };
            let Some(stmt) = stmts.get(i) else {
                // The block's value: its last statement's, when that is an expression.
                let value = match stmts.last() {
                    Some(PStmt::Expr(_)) => last,
                    _ => Value::unit(),
                };
                let Some(K::Block { defers, .. }) = self.ctl.pop() else {
                    return;
                };
                return self.exit_scope(defers, Exit::Value(value));
            };
            if let Err(e) = self.charge(1, pn.loc) {
                return self.fail(e);
            }
            match stmt {
                PStmt::Defer(b) => {
                    if let Some(K::Block { defers, .. }) = self.ctl.last_mut() {
                        defers.push(*b);
                    }
                    continue;
                }
                PStmt::Let(pat, v) => {
                    self.ctl.push(K::Let(*pat));
                    self.mode = Mode::Eval(*v);
                }
                PStmt::Var(slot, v) => {
                    self.ctl.push(K::Var(*slot));
                    self.mode = Mode::Eval(*v);
                }
                PStmt::Assign { .. } => {
                    self.ctl.push(K::Assign {
                        block: node,
                        stmt: u32::try_from(i).unwrap_or(u32::MAX),
                        next: 0,
                        vals: Held::new(),
                    });
                    self.assign_next(p);
                }
                PStmt::Expr(x) => self.mode = Mode::Eval(*x),
            }
            return;
        }
    }

    /// Leaves a scope: runs its `defer` blocks in reverse order, then continues with `exit`.
    pub(super) fn exit_scope(&mut self, defers: Vec<NodeId>, exit: Exit) {
        if defers.is_empty() {
            self.mode = match exit {
                Exit::Value(v) => Mode::Ret(v),
                Exit::Signal(s) => Mode::Unwind(s),
            };
            return;
        }
        self.ctl.push(K::Defers {
            pending: defers,
            exit,
        });
        self.next_defer();
    }

    pub(super) fn next_defer(&mut self) {
        let Some(K::Defers { pending, .. }) = self.ctl.last_mut() else {
            return;
        };
        if let Some(b) = pending.pop() {
            self.ctl.push(K::Discard);
            self.mode = Mode::Eval(b);
        } else {
            let Some(K::Defers { exit, .. }) = self.ctl.pop() else {
                return;
            };
            self.mode = match exit {
                Exit::Value(v) => Mode::Ret(v),
                Exit::Signal(s) => Mode::Unwind(s),
            };
        }
    }

    /// The assignment on top of the stack: gathers its index values, then its value.
    pub(super) fn assign_next(&mut self, p: &Prepared) {
        let Some(K::Assign {
            block, stmt, next, ..
        }) = self.ctl.last_mut()
        else {
            return;
        };
        let (block, stmt_i) = (*block, *stmt);
        let PKind::Block(stmts) = &p.node(block).kind else {
            return;
        };
        let Some(PStmt::Assign { path, value, .. }) = stmts.get(stmt_i as usize) else {
            return;
        };
        let indexes: Vec<NodeId> = path
            .iter()
            .filter_map(|s| match s {
                PStep::Index(x) => Some(*x),
                PStep::Field(_) => None,
            })
            .collect();
        let i = *next as usize;
        *next += 1;
        if let Some(x) = indexes.get(i) {
            self.mode = Mode::Eval(*x);
        } else if i == indexes.len() {
            self.mode = Mode::Eval(*value);
        } else {
            let Some(K::Assign { vals, .. }) = self.ctl.pop() else {
                return;
            };
            let vals = vals.into_vals(&mut self.credit);
            self.assign(p, block, stmt_i, vals);
        }
    }
}
