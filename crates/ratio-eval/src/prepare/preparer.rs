//! The walk that prepares functions, expressions and statements.

use std::collections::HashMap;
use std::sync::Arc;

use ratio_ir as ir;

use crate::value::Value;

use super::kinds::builtin_ref;
use super::nodes::{FuncKind, NodeId, PArm, PFunc, PKind, PNode, PStep, PStmt};
use super::program::Prepared;

pub(super) struct Preparer<'a> {
    pub(super) program: &'a ir::Program,
    pub(super) out: Prepared,
    pub(super) item_index: HashMap<ir::ItemId, u32>,
    pub(super) depth: usize,
    pub(super) max_depth: usize,
    pub(super) too_deep: bool,
}

pub(super) fn lit_value(l: &ir::Lit) -> Value {
    match l {
        ir::Lit::Unit => Value::unit(),
        ir::Lit::None => Value::none(),
        ir::Lit::Bool(b) => Value::bool(*b),
        ir::Lit::Int(i) => Value::int(*i),
        ir::Lit::Float(f) => Value::float(*f),
        ir::Lit::Duration(d) => Value::duration(*d),
        ir::Lit::Money(m) => Value::money(*m),
        ir::Lit::Str(s) => Value::text(s),
    }
}

impl Preparer<'_> {
    pub(super) fn push(&mut self, kind: PKind, e: &ir::Expr) -> NodeId {
        let id = u32::try_from(self.out.nodes.len()).unwrap_or(u32::MAX);
        self.out.nodes.push(PNode {
            kind,
            loc: e.loc,
            site: e.id,
        });
        id
    }

    pub(super) fn item(&self, id: ir::ItemId) -> Option<u32> {
        self.item_index.get(&id).copied()
    }

    pub(super) fn func(&mut self, f: &ir::Func, kind: FuncKind, name: Arc<str>) -> u32 {
        let params = f
            .params
            .iter()
            .map(|p| {
                (
                    self.pat(&p.pattern),
                    p.default.as_ref().map(|d| self.expr(d)),
                )
            })
            .collect();
        let body = self.expr(&f.body);
        let id = u32::try_from(self.out.funcs.len()).unwrap_or(u32::MAX);
        self.out.funcs.push(PFunc {
            params,
            slots: f.slots,
            captures: f.captures.clone().into_boxed_slice(),
            body,
            kind,
            name,
            config: None,
            fast: None,
        });
        id
    }

    pub(super) fn exprs(&mut self, xs: &[ir::Expr]) -> Box<[NodeId]> {
        xs.iter().map(|x| self.expr(x)).collect()
    }

    /// Enters one level of the tree; `false` (and the preparation refused) beyond the bound.
    pub(super) fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.too_deep = true;
        }
        !self.too_deep
    }

    pub(super) fn expr(&mut self, e: &ir::Expr) -> NodeId {
        let id = if self.enter() {
            self.expr_inner(e)
        } else {
            self.push(PKind::Unsupported("nested too deeply"), e)
        };
        self.depth -= 1;
        id
    }

    /// The node of `e` once its children are prepared. One arm per kind of expression, each
    /// preparing its children in source order through the method of that kind (`kinds`), so
    /// the match stays exhaustive over the IR.
    fn expr_inner(&mut self, e: &ir::Expr) -> NodeId {
        use ir::ExprKind as E;
        let kind = match &e.kind {
            E::Lit(l) => PKind::Const(lit_value(l)),
            E::Local(s) => PKind::Local(*s),
            E::Item(id) => self.item_ref(*id),
            E::Builtin(name) => builtin_ref(name),
            E::Concat(xs) => PKind::Concat(self.exprs(xs)),
            E::Show { value, spec } => self.show(value, spec.as_deref()),
            E::Tuple(xs) => PKind::Tuple(self.exprs(xs)),
            E::List(items) => self.list(items),
            E::Record { parts, ty } => self.record(parts, *ty),
            E::Map(entries) => self.map(entries),
            E::Variant {
                enum_,
                index,
                payload,
            } => self.variant(*enum_, *index, payload.as_deref()),
            E::Block(stmts) => PKind::Block(stmts.iter().map(|s| self.stmt(s)).collect()),
            E::Unary(op, x) => PKind::Unary(*op, self.expr(x)),
            E::Binary(op, a, b) => self.pair_with(a, b, |a, b| PKind::Binary(*op, a, b)),
            E::And(a, b) => self.pair_with(a, b, PKind::And),
            E::Or(a, b) => self.pair_with(a, b, PKind::Or),
            E::Coalesce(a, b) => self.pair_with(a, b, PKind::Coalesce),
            E::Is {
                value,
                enum_,
                index,
            } => PKind::Is(self.expr(value), *enum_, *index),
            E::Call {
                callee,
                args,
                order,
                type_args,
            } => self.call(callee, args, order, type_args),
            E::Effect {
                builtin,
                args,
                order,
                type_args,
                trusted_prompt_result,
            } => self.effect(builtin, args, order, type_args, *trusted_prompt_result),
            E::Field { object, name } => PKind::Field(self.expr(object), Arc::from(name.as_str())),
            E::OptChain { object, slot, then } => {
                self.pair_with(object, then, |o, t| PKind::OptChain(o, *slot, t))
            }
            E::Index { object, index } => self.pair_with(object, index, PKind::Index),
            E::If { cond, then, else_ } => self.if_kind(cond, then, else_.as_deref()),
            E::IfLet {
                pattern,
                value,
                unwrap,
                then,
                else_,
            } => self.if_let(pattern, value, *unwrap, then, else_.as_deref()),
            E::Match { scrutinee, arms } => {
                let s = self.expr(scrutinee);
                PKind::Match(s, self.arms(arms))
            }
            E::For {
                pattern,
                iter,
                body,
            } => self.for_loop(pattern, iter, body),
            E::While { cond, body } => self.pair_with(cond, body, PKind::While),
            E::WhileLet {
                pattern,
                value,
                unwrap,
                body,
            } => self.while_let(pattern, value, *unwrap, body),
            E::Loop(b) => PKind::Loop(self.expr(b)),
            E::Repeat { count, body } => self.pair_with(count, body, PKind::Repeat),
            E::Break(x) => PKind::Break(x.as_ref().map(|x| self.expr(x))),
            E::Continue => PKind::Continue,
            E::Return(x) => PKind::Return(x.as_ref().map(|x| self.expr(x))),
            E::Raise(x) => PKind::Raise(self.expr(x)),
            E::Try { body, catch } => self.try_kind(body, catch),
            E::Closure(f) => PKind::Closure(self.func(f, FuncKind::Closure, Arc::from("closure"))),
            E::Prompt { parts, trusted } => PKind::Prompt {
                list: self.prompt(parts),
                trusted: *trusted,
            },
            E::Par(xs) => PKind::Par(self.exprs(xs)),
            E::Race(xs) => PKind::Race(self.exprs(xs)),
            E::WithTimeout {
                duration,
                body,
                else_,
            } => self.with_timeout(duration, body, else_.as_deref()),
            E::With { config, body } => {
                let c = self.config_expr(config);
                PKind::With(c, self.expr(body))
            }
            E::Override { call, config } => self.override_call(call, config),
            E::ToolName(n) => PKind::ToolName(Value::tool(crate::value::Str::plain(n))),
            E::ToolSet(x) => self.tool_set(x),
        };
        self.push(kind, e)
    }

    /// A configuration record (declared, override or block). One with a spread is refused
    /// (`C0047`): its record is built from the written fields only, so a spread would drop
    /// what it brings in (a narrower `budget` or `sees`) without a word.
    pub(super) fn config_expr(&mut self, e: &ir::Expr) -> NodeId {
        if let ir::ExprKind::Record { parts, .. } = &e.kind
            && parts.iter().any(|x| matches!(x, ir::RecordPart::Spread(_)))
        {
            return self.push(
                PKind::Invalid("a spread in a configuration record (the checker refuses it)"),
                e,
            );
        }
        self.expr(e)
    }

    pub(super) fn arms(&mut self, arms: &[ir::Arm]) -> Box<[PArm]> {
        arms.iter()
            .map(|a| PArm {
                pat: self.pat(&a.pattern),
                guard: a.guard.as_ref().map(|g| self.expr(g)),
                body: self.expr(&a.body),
            })
            .collect()
    }

    pub(super) fn stmt(&mut self, s: &ir::Stmt) -> PStmt {
        match s {
            ir::Stmt::Let { pattern, value } => {
                let v = self.expr(value);
                PStmt::Let(self.pat(pattern), v)
            }
            ir::Stmt::Var { slot, value } => PStmt::Var(*slot, self.expr(value)),
            ir::Stmt::Assign {
                slot,
                path,
                op,
                value,
                loc,
            } => PStmt::Assign {
                slot: *slot,
                path: path
                    .iter()
                    .map(|p| match p {
                        ir::PlaceStep::Field(n) => PStep::Field(Arc::from(n.as_str())),
                        ir::PlaceStep::Index(x) => PStep::Index(self.expr(x)),
                    })
                    .collect(),
                op: *op,
                value: self.expr(value),
                loc: *loc,
            },
            ir::Stmt::Defer(x) => PStmt::Defer(self.expr(x)),
            ir::Stmt::Expr(x) => PStmt::Expr(self.expr(x)),
        }
    }
}
