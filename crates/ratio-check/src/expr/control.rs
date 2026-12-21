//! Control flow and closures: conditions, matches, loops, jumps and function expressions.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Catch, Condition, Else, Expr, Lit};

use crate::body::{Body, Chain, FnCx, LoopCx, Ret, Warn};
use crate::check::Checker;
use crate::diag::Code;
use crate::exhaust::Outcome;
use crate::pattern::{Binder, PatCx};
use crate::types::{Ty, TypeId};

impl Checker<'_> {
    /// The head of an `if` or `while`; `let` bindings go into the current scope.
    pub(super) fn condition(&mut self, b: &mut Body, cond: &Condition) {
        match cond {
            Condition::Expr(e) => {
                let t = self.expr(b, e, Some(TypeId::BOOL));
                let t = self.types.resolve(t);
                // Branching on a secret `Bool` is allowed (chapter 03): that implicit flow is
                // outside the guarantee, as for taint.
                let t = match self.types.get(t) {
                    Ty::Secret(inner) if *inner == TypeId::BOOL => TypeId::BOOL,
                    _ => t,
                };
                self.mismatch(b, e.span, t, TypeId::BOOL);
            }
            Condition::Let { pattern, value } => {
                let t = self.expr(b, value, None);
                let t = self.types.resolve(t);
                let unwrap = !matches!(pattern.kind, ast::PatternKind::Lit(Lit::None));
                let against = if unwrap { self.strip_option(t) } else { t };
                let mut binders = Vec::new();
                self.pattern(b, pattern, against, PatCx::Refutable, &mut binders);
                self.declare_all(b, &binders, Warn::Plain);
            }
        }
    }

    pub(super) fn if_expr(
        &mut self,
        b: &mut Body,
        cond: &Condition,
        then: &ast::Block,
        else_: Option<&Else>,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        b.push_scope();
        self.condition(b, cond);
        let Some(else_) = else_ else {
            let t = self.block(b, then, None);
            let at = then.stmts.last().map_or(then.span, |s| s.span);
            self.dropped(b, t, at);
            b.pop_scope();
            return TypeId::UNIT;
        };
        let first = self.block(b, then, expected);
        b.pop_scope();
        let (second, at) = match else_ {
            Else::If(e) => (self.expr(b, e, expected), e.span),
            Else::Block(block) => (self.block(b, block, expected), block.span),
        };
        self.join_all(b, &[(first, then.span), (second, at)], expected, span)
    }

    pub(super) fn match_expr(
        &mut self,
        b: &mut Body,
        scrutinee: &Expr,
        arms: &[ast::Arm],
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let st = self.expr(b, scrutinee, None);
        let st = self.types.resolve(st);
        let mut found = Vec::with_capacity(arms.len());
        let mut shapes = Vec::new();
        for arm in arms {
            b.push_scope();
            let mut binders = Vec::new();
            let shape = self.pattern(b, &arm.pattern, st, PatCx::Refutable, &mut binders);
            self.declare_all(b, &binders, Warn::Plain);
            if let Some(guard) = &arm.guard {
                self.expect(b, guard, TypeId::BOOL);
            } else {
                shapes.push(shape);
            }
            found.push((self.expr(b, &arm.body, expected), arm.body.span));
            b.pop_scope();
        }
        match self.exhaustive(shapes, st) {
            Outcome::Exhaustive => {}
            Outcome::Missing(case) => self.report(
                b.origin(),
                Code::NonExhaustive,
                span,
                format!("this `match` does not cover `{case}`"),
            ),
            Outcome::TooComplex => self.report(
                b.origin(),
                Code::MatchTooComplex,
                span,
                "this `match` is too large to check for exhaustiveness".to_owned(),
            ),
        }
        if found.is_empty() {
            return TypeId::NEVER;
        }
        self.join_all(b, &found, expected, span)
    }

    /// The element type `for` binds when iterating `iter`.
    pub(super) fn iterated(&mut self, b: &mut Body, iter: &Expr) -> TypeId {
        let t = self.expr(b, iter, None);
        let t = self.types.resolve(t);
        match self.types.get(t).clone() {
            Ty::List(elem) => elem,
            Ty::Range => TypeId::INT,
            Ty::Map(k, v) => self.types.tuple(vec![k, v]),
            Ty::Error => TypeId::ERROR,
            _ => {
                let shown = self.types.display(t);
                self.report(
                    b.origin(),
                    Code::Mismatch,
                    iter.span,
                    format!("`for` iterates a list, range or map, not `{shown}`"),
                );
                TypeId::ERROR
            }
        }
    }

    /// Binds an irrefutable pattern (`for`, closure parameters) in the current scope.
    pub(crate) fn irrefutable_binding(&mut self, b: &mut Body, pattern: &ast::Pattern, ty: TypeId) {
        let mut binders: Vec<Binder> = Vec::new();
        let shape = self.pattern(b, pattern, ty, PatCx::Irrefutable, &mut binders);
        self.irrefutable(b, shape, ty, pattern.span);
        self.declare_all(b, &binders, Warn::Plain);
    }

    /// A loop body; returns the common type of `break` values for `loop`.
    pub(super) fn loop_body(
        &mut self,
        b: &mut Body,
        body: &ast::Block,
        value: bool,
        expected: Option<TypeId>,
    ) -> Option<TypeId> {
        b.fn_cx().loops.push(LoopCx {
            value,
            brk: None,
            expected,
        });
        let t = self.block(b, body, None);
        let at = body.stmts.last().map_or(body.span, |s| s.span);
        self.dropped(b, t, at);
        b.fn_cx().loops.pop().and_then(|l| l.brk)
    }

    pub(super) fn try_expr(
        &mut self,
        b: &mut Body,
        body: &ast::Block,
        catch: &Catch,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let mut found = vec![(self.block(b, body, expected), body.span)];
        let error = self.known_type("Error");
        match catch {
            Catch::Arms(arms) => {
                for arm in arms {
                    b.push_scope();
                    let mut binders = Vec::new();
                    self.pattern(b, &arm.pattern, error, PatCx::Refutable, &mut binders);
                    self.declare_all(b, &binders, Warn::Plain);
                    if let Some(guard) = &arm.guard {
                        self.expect(b, guard, TypeId::BOOL);
                    }
                    found.push((self.expr(b, &arm.body, expected), arm.body.span));
                    b.pop_scope();
                }
            }
            Catch::Bind { name, body } => {
                b.push_scope();
                let binder = Binder {
                    name: name.name.clone(),
                    span: name.span,
                    key: name.span,
                    ty: error,
                };
                self.declare(b, &binder, false, Warn::Plain);
                found.push((self.block(b, body, expected), body.span));
                b.pop_scope();
            }
        }
        self.join_all(b, &found, expected, span)
    }

    pub(super) fn return_expr(&mut self, b: &mut Body, value: Option<&Expr>, span: Span) {
        if let Some(what) = b.fns.last().and_then(|f| f.sugar.clone()) {
            if let Some(v) = value {
                self.expr(b, v, None);
            }
            self.report(
                b.origin(),
                Code::MisplacedJump,
                span,
                format!(
                    "`return` cannot leave {what}, whose body becomes a closure (`return` keeps \
                     its meaning of leaving the function)"
                ),
            );
            return;
        }
        let ret = b.fns.last().map_or(Ret::Forbidden, |f| f.ret);
        match ret {
            Ret::Forbidden => {
                if let Some(v) = value {
                    self.expr(b, v, None);
                }
                self.report(
                    b.origin(),
                    Code::MisplacedJump,
                    span,
                    "`return` outside a function".to_owned(),
                );
            }
            Ret::Known(want) => match value {
                Some(v) => {
                    self.expect(b, v, want);
                }
                None => {
                    self.mismatch(b, span, TypeId::UNIT, want);
                }
            },
            Ret::Infer(acc) => {
                let t = match value {
                    Some(v) => self.expr(b, v, acc),
                    None => TypeId::UNIT,
                };
                let joined = match acc {
                    None => t,
                    Some(prev) => self.join_all(b, &[(prev, span), (t, span)], None, span),
                };
                b.fn_cx().ret = Ret::Infer(Some(joined));
            }
        }
    }

    pub(super) fn break_expr(&mut self, b: &mut Body, value: Option<&Expr>, span: Span) {
        // A loop written inside the form's body may be left; only leaving the form is refused.
        if let Some(what) = b
            .fns
            .last()
            .filter(|f| f.loops.is_empty())
            .and_then(|f| f.sugar.clone())
        {
            if let Some(v) = value {
                self.expr(b, v, None);
            }
            self.report(
                b.origin(),
                Code::MisplacedJump,
                span,
                format!(
                    "`break` cannot leave {what}, whose body becomes a closure; use a `for` loop"
                ),
            );
            return;
        }
        let Some(&LoopCx {
            value: takes,
            brk,
            expected,
        }) = b.fns.last().and_then(|f| f.loops.last())
        else {
            if let Some(v) = value {
                self.expr(b, v, None);
            }
            self.report(
                b.origin(),
                Code::MisplacedJump,
                span,
                "`break` outside a loop".to_owned(),
            );
            return;
        };
        let t = match value {
            Some(v) => {
                let t = self.expr(b, v, brk.or(expected));
                if !takes {
                    self.report(
                        b.origin(),
                        Code::MisplacedJump,
                        span,
                        "only `loop` takes a value with `break`".to_owned(),
                    );
                    return;
                }
                t
            }
            None => TypeId::UNIT,
        };
        let joined = match brk {
            None => t,
            Some(prev) => self.join_all(b, &[(prev, span), (t, span)], None, span),
        };
        if let Some(l) = b.fn_cx().loops.last_mut() {
            l.brk = Some(joined);
        }
    }

    pub(super) fn closure(
        &mut self,
        b: &mut Body,
        params: &[ast::ClosureParam],
        body: &Expr,
        expected: Option<TypeId>,
    ) -> TypeId {
        // An optional function parameter (`until: (fn(ModelReply) -> Bool)? = none`) shapes a
        // closure as the function it holds.
        let expected = expected.map(|t| self.strip_option(t));
        let hint = b.closure_hint.take();
        let shape = expected.and_then(|t| match self.types.get(t) {
            Ty::Fn(ps, r) | Ty::Harness(ps, r) if ps.len() == params.len() => {
                Some((ps.to_vec(), Some(*r)))
            }
            _ => None,
        });
        let shape = shape.or_else(|| hint.map(|h| (vec![h], None)));
        b.push_scope();
        b.fns.push(FnCx::new(Ret::Infer(None)));
        b.chains.push(Chain::Off);
        let mut param_types = Vec::with_capacity(params.len());
        for (i, p) in params.iter().enumerate() {
            let hinted = shape.as_ref().map(|(ps, _)| self.types.resolve(ps[i]));
            let ty = match (&p.ty, hinted) {
                (Some(t), _) => self.lower_type(b.origin(), &b.tparams.clone(), t),
                (None, Some(h)) if !matches!(self.types.get(h), Ty::Var(_)) => h,
                _ => {
                    self.report(
                        b.origin(),
                        Code::CannotInfer,
                        p.pattern.span,
                        "the type of this closure parameter cannot be inferred; annotate it"
                            .to_owned(),
                    );
                    TypeId::ERROR
                }
            };
            self.irrefutable_binding(b, &p.pattern, ty);
            param_types.push(ty);
        }
        let want = shape.and_then(|(_, r)| r).map(|r| self.types.resolve(r));
        let got = self.expr(b, body, want);
        let ret = match b.fns.pop().map(|f| f.ret) {
            Some(Ret::Infer(Some(returned))) => self.join_all(
                b,
                &[(returned, body.span), (got, body.span)],
                None,
                body.span,
            ),
            _ => got,
        };
        b.chains.pop();
        b.pop_scope();
        self.types.function(param_types, ret)
    }

    pub(super) fn fn_expr(
        &mut self,
        b: &mut Body,
        params: &[ast::Param],
        ret: Option<&ast::Type>,
        body: &ast::Block,
    ) -> TypeId {
        let tparams = b.tparams.clone();
        let declared = ret.map(|t| self.lower_type(b.origin(), &tparams, t));
        b.push_scope();
        b.fns
            .push(FnCx::new(declared.map_or(Ret::Infer(None), Ret::Known)));
        b.chains.push(Chain::Off);
        let mut param_types = Vec::with_capacity(params.len());
        for p in params {
            let ty = self.lower_type(b.origin(), &tparams, &p.ty);
            if let Some(default) = &p.default {
                self.expect(b, default, ty);
            }
            let binder = Binder {
                name: p.name.name.clone(),
                span: p.name.span,
                key: p.name.span,
                ty,
            };
            self.declare(b, &binder, false, Warn::Plain);
            param_types.push(ty);
        }
        let got = self.block(b, body, declared);
        let ret = match (declared, b.fns.pop().map(|f| f.ret)) {
            (Some(want), _) => {
                self.mismatch(b, body.span, got, want);
                want
            }
            (None, Some(Ret::Infer(Some(returned)))) => self.join_all(
                b,
                &[(returned, body.span), (got, body.span)],
                None,
                body.span,
            ),
            _ => got,
        };
        b.chains.pop();
        b.pop_scope();
        self.types.function(param_types, ret)
    }
}
