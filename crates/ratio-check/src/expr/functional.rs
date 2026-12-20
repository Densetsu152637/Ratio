//! The functional syntax: comprehensions, chains, implicit parameters and propagation.

use std::collections::HashSet;

use ratio_syntax::Span;
use ratio_syntax::ast::{self, BinaryOp, Expr, ExprKind};

use crate::body::{Body, Chain, ChainKind, FnCx, Warn};
use crate::call::{Lambda, LambdaBody, SArg};
use crate::check::Checker;
use crate::diag::Code;
use crate::pattern::{Binder, PatCx};
use crate::types::{Ty, TypeId};

impl Checker<'_> {
    /// An implicit `_` closure: a one-parameter closure whose parameter is the
    /// `_` at `hole`. `param` is the parameter's type when the caller knows it (a pipe stage).
    pub(crate) fn implicit(
        &mut self,
        b: &mut Body,
        hole: Span,
        body: &Expr,
        expected: Option<TypeId>,
        param: Option<TypeId>,
    ) -> TypeId {
        let expected = expected.map(|t| self.strip_option(t));
        let shape = expected.and_then(|t| match self.types.get(t) {
            Ty::Fn(ps, r) if ps.len() == 1 => Some((ps[0], Some(*r))),
            _ => None,
        });
        let shape = param.map(|p| (p, None)).or(shape);
        b.push_scope();
        b.fns.push(FnCx::sugar("a `_` closure".to_owned()));
        b.chains.push(Chain::Off);
        let ty = match shape.map(|(p, _)| self.types.resolve(p)) {
            Some(h) if !matches!(self.types.get(h), Ty::Var(_)) => h,
            _ => {
                self.report(
                    b.origin(),
                    Code::CannotInfer,
                    hole,
                    "the type of `_` cannot be inferred here; write a closure with an annotated \
                     parameter"
                        .to_owned(),
                );
                TypeId::ERROR
            }
        };
        let binder = Binder {
            name: "_".to_owned(),
            span: hole,
            key: hole,
            ty,
        };
        let id = self.declare(b, &binder, false, Warn::Plain);
        b.holes.push(id);
        let want = shape.and_then(|(_, r)| r).map(|r| self.types.resolve(r));
        let got = self.expr(b, body, want);
        b.holes.pop();
        b.chains.pop();
        b.fns.pop();
        b.pop_scope();
        self.types.function(vec![ty], got)
    }

    /// A closure the functional syntax makes (a comprehension's clause or element, a chain's
    /// bind): checked as the closure literal it lowers to would be, with no `return`, `break`
    /// or `continue` leaving it. Returns the closure's type and the locals its pattern bound.
    pub(crate) fn lambda(
        &mut self,
        b: &mut Body,
        lam: &Lambda<'_>,
        expected: Option<TypeId>,
        prev: &[(String, crate::tables::LocalId)],
    ) -> (TypeId, Vec<(String, crate::tables::LocalId)>) {
        // Each clause or bind nests one closure: counted as one level, as an expression is.
        if !self.enter(b.origin(), lam.pattern.span) {
            return (TypeId::ERROR, Vec::new());
        }
        let out = self.lambda_inner(b, lam, expected, prev);
        self.leave();
        out
    }

    fn lambda_inner(
        &mut self,
        b: &mut Body,
        lam: &Lambda<'_>,
        expected: Option<TypeId>,
        prev: &[(String, crate::tables::LocalId)],
    ) -> (TypeId, Vec<(String, crate::tables::LocalId)>) {
        let expected = expected.map(|t| self.strip_option(t));
        let shape = expected.and_then(|t| match self.types.get(t) {
            Ty::Fn(ps, r) if ps.len() == 1 => Some((ps[0], *r)),
            _ => None,
        });
        b.push_scope();
        b.fns.push(FnCx::sugar(lam.what.clone()));
        let hinted = shape.map(|(p, _)| self.types.resolve(p));
        let ty = match hinted {
            Some(h) if !matches!(self.types.get(h), Ty::Var(_)) => h,
            _ => {
                if !lam.reuse {
                    self.report(
                        b.origin(),
                        Code::CannotInfer,
                        lam.pattern.span,
                        "the type of this binding cannot be inferred".to_owned(),
                    );
                }
                TypeId::ERROR
            }
        };
        let bound = if lam.reuse {
            prev.iter()
                .map(|(name, id)| {
                    b.reuse(name, *id);
                    (name.clone(), *id)
                })
                .collect()
        } else {
            self.lambda_binders(b, lam, ty)
        };
        let want = shape.map(|(_, r)| self.types.resolve(r));
        let Some(got) = self.lambda_body(b, lam, want) else {
            b.fns.pop();
            b.pop_scope();
            return (TypeId::ERROR, bound);
        };
        b.fns.pop();
        b.pop_scope();
        (self.types.function(vec![ty], got), bound)
    }

    /// The locals a closure's own pattern binds, each name once.
    fn lambda_binders(
        &mut self,
        b: &mut Body,
        lam: &Lambda<'_>,
        ty: TypeId,
    ) -> Vec<(String, crate::tables::LocalId)> {
        let mut bound = Vec::new();
        let mut binders: Vec<Binder> = Vec::new();
        let shape = self.pattern(b, lam.pattern, ty, PatCx::Irrefutable, &mut binders);
        self.irrefutable(b, shape, ty, lam.pattern.span);
        let mut seen: HashSet<String> = HashSet::new();
        for binder in &binders {
            if !seen.insert(binder.name.clone()) {
                self.report(
                    b.origin(),
                    Code::Duplicate,
                    binder.span,
                    format!("`{}` is bound twice in this pattern", binder.name),
                );
                continue;
            }
            let id = self.declare(b, binder, false, Warn::Plain);
            bound.push((binder.name.clone(), id));
        }
        bound
    }

    /// The type of a closure's body; `None` where the depth limit stopped the conditions.
    fn lambda_body(
        &mut self,
        b: &mut Body,
        lam: &Lambda<'_>,
        want: Option<TypeId>,
    ) -> Option<TypeId> {
        Some(match &lam.body {
            LambdaBody::Expr(e) => {
                b.chains.push(Chain::Off);
                let t = self.expr(b, e, want);
                b.chains.pop();
                t
            }
            LambdaBody::Conds(conds) => {
                // The conditions join with `and` into a chain as deep as they are many: each
                // counts a level, as each link of a written `and` chain does.
                let mut entered = 0usize;
                for c in conds {
                    if !self.enter(b.origin(), c.span) {
                        break;
                    }
                    entered += 1;
                }
                for _ in 0..entered {
                    self.leave();
                }
                if entered < conds.len() {
                    return None;
                }
                b.chains.push(Chain::Off);
                let t = if let [one] = conds.as_slice() {
                    self.expr(b, one, want)
                } else {
                    for c in conds {
                        self.expect(b, c, TypeId::BOOL);
                    }
                    TypeId::BOOL
                };
                b.chains.pop();
                t
            }
            LambdaBody::Comp { element, clauses } => {
                b.chains.push(Chain::Off);
                let t = self.comp_group(b, element, clauses, want);
                b.chains.pop();
                t
            }
            LambdaBody::Chain { stmts, kind, end } => {
                b.chains.push(Chain::On(*kind));
                let t = self.chain_rest(b, stmts, Some(*kind), want, *end);
                b.chains.pop();
                t
            }
        })
    }

    /// A comprehension: checked as the calls it lowers to, with no jump leaving
    /// it.
    pub(super) fn comprehension(
        &mut self,
        b: &mut Body,
        element: &Expr,
        clauses: &[ast::CompClause],
        expected: Option<TypeId>,
    ) -> TypeId {
        b.fns.push(FnCx::sugar("a comprehension".to_owned()));
        let t = self.comp_group(b, element, clauses, expected);
        b.fns.pop();
        t
    }

    /// The `for` clause at the head of `clauses`, its `if`s, and the rest:
    /// `list.map(xs, |p| e)`, `list.comprehend(xs, |p| c, |p| e)` with the `if`s joined by
    /// `and`, `list.flat_map(xs, |p| [e for …])`, or, with both `if`s and later clauses,
    /// `list.flatten(list.comprehend(xs, |p| c, |p| [e for …]))`. The calls are recorded at the
    /// `for` clause's span (the `flatten` at its first `if`'s).
    pub(crate) fn comp_group(
        &mut self,
        b: &mut Body,
        element: &Expr,
        clauses: &[ast::CompClause],
        expected: Option<TypeId>,
    ) -> TypeId {
        use ast::CompClauseKind as C;
        let Some((head, rest)) = clauses.split_first() else {
            return TypeId::ERROR;
        };
        let C::For { pattern, iter } = &head.kind else {
            return TypeId::ERROR;
        };
        let ifs = rest
            .iter()
            .take_while(|c| matches!(c.kind, C::If(_)))
            .count();
        let conds: Vec<&Expr> = rest[..ifs]
            .iter()
            .filter_map(|c| match &c.kind {
                C::If(x) => Some(x),
                C::For { .. } => None,
            })
            .collect();
        let later = &rest[ifs..];
        let Some(source) = self.comp_source(b, pattern, iter) else {
            return TypeId::ERROR;
        };
        let body = |reuse| {
            if later.is_empty() {
                Lambda {
                    pattern,
                    body: LambdaBody::Expr(element),
                    what: "a comprehension".to_owned(),
                    reuse,
                }
            } else {
                Lambda {
                    pattern,
                    body: LambdaBody::Comp {
                        element,
                        clauses: later,
                    },
                    what: "a comprehension".to_owned(),
                    reuse,
                }
            }
        };
        if conds.is_empty() {
            let name = if later.is_empty() { "map" } else { "flat_map" };
            return self.sugar_call(
                b,
                head.span,
                ("list", name),
                &[source, SArg::Lambda(body(false))],
                expected,
            );
        }
        let keep = Lambda {
            pattern,
            body: LambdaBody::Conds(conds),
            what: "a comprehension".to_owned(),
            reuse: false,
        };
        let flatten = !later.is_empty();
        let want = if flatten { None } else { expected };
        let t = self.sugar_call(
            b,
            head.span,
            ("list", "comprehend"),
            &[source, SArg::Lambda(keep), SArg::Lambda(body(true))],
            want,
        );
        if !flatten {
            return t;
        }
        let at = rest[0].span;
        self.sugar_call(
            b,
            at,
            ("list", "flatten"),
            &[SArg::Typed(t, head.span)],
            expected,
        )
    }

    /// A comprehension's source as the list argument of the call: the list itself, a map's
    /// `map.entries(m)` (recorded at the pattern's span), or for `a..b` written out,
    /// `list.range(a, b)` (likewise). Any other range, or what is not iterable, is refused.
    fn comp_source<'x>(
        &mut self,
        b: &mut Body,
        pattern: &ast::Pattern,
        iter: &'x Expr,
    ) -> Option<SArg<'x>> {
        if let ExprKind::Binary {
            op: BinaryOp::Range,
            lhs,
            rhs,
        } = &iter.kind
        {
            let t = self.sugar_call(
                b,
                pattern.span,
                ("list", "range"),
                &[SArg::Expr(lhs), SArg::Expr(rhs)],
                None,
            );
            self.record_type(b.module, iter.span, TypeId::RANGE);
            return Some(SArg::Typed(t, iter.span));
        }
        let t = self.expr(b, iter, None);
        let t = self.types.resolve(t);
        match self.types.get(t).clone() {
            Ty::List(_) | Ty::Error => Some(SArg::Typed(t, iter.span)),
            Ty::Map(..) => {
                let t = self.sugar_call(
                    b,
                    pattern.span,
                    ("map", "entries"),
                    &[SArg::Typed(t, iter.span)],
                    None,
                );
                Some(SArg::Typed(t, iter.span))
            }
            _ => {
                let shown = self.types.display(t);
                let hint = if t == TypeId::RANGE {
                    " (a comprehension takes a range written `a..b`, or `list.range(a, b)`)"
                } else {
                    ""
                };
                self.report(
                    b.origin(),
                    Code::Mismatch,
                    iter.span,
                    format!(
                        "a comprehension iterates a list, a map or `a..b`, not `{shown}`{hint}"
                    ),
                );
                None
            }
        }
    }

    /// A chain block: the statements before the first bind run in order, then
    /// each bind is `either.and_then` (or `maybe.and_then`) of its source with a closure of the
    /// rest. `return`, `break` and `continue` may not leave it, and it may not assign a `var`
    /// declared outside it.
    pub(super) fn chain_block(
        &mut self,
        b: &mut Body,
        block: &ast::Block,
        expected: Option<TypeId>,
    ) -> TypeId {
        b.push_scope();
        b.fns.push(FnCx::sugar("a chain block".to_owned()));
        b.chains.push(Chain::Pending(Vec::new()));
        let t = self.chain_rest(b, &block.stmts, None, expected, block.span);
        b.chains.pop();
        b.fns.pop();
        b.pop_scope();
        t
    }

    /// The statements of a chain from `stmts` on; `kind` is the chain's, once its first bind is
    /// read.
    pub(crate) fn chain_rest(
        &mut self,
        b: &mut Body,
        stmts: &[ast::Stmt],
        kind: Option<ChainKind>,
        expected: Option<TypeId>,
        end: Span,
    ) -> TypeId {
        for (i, stmt) in stmts.iter().enumerate() {
            let last = i + 1 == stmts.len();
            match &stmt.kind {
                ast::StmtKind::Bind { pattern, value } => {
                    let t = self.expr(b, value, None);
                    let Some(found) = self.chain_kind_of(t) else {
                        let resolved = self.types.resolve(t);
                        if resolved != TypeId::ERROR {
                            let shown = self.types.display(t);
                            self.report(
                                b.origin(),
                                Code::ChainKind,
                                value.span,
                                format!(
                                    "a bind's source is a `Result` or an option, not `{shown}`"
                                ),
                            );
                        }
                        return TypeId::ERROR;
                    };
                    let chain = kind.unwrap_or(found);
                    if found != chain {
                        self.report(
                            b.origin(),
                            Code::ChainKind,
                            value.span,
                            format!(
                                "this chain block chains {} (its first bind's), not {}: convert \
                                 with `.ok()` or `.ok_or(err)`",
                                chain.name(),
                                found.name()
                            ),
                        );
                        return TypeId::ERROR;
                    }
                    // What was dropped before the first bind, once the chain's kind is known.
                    if kind.is_none()
                        && let Some(Chain::Pending(drops)) = b.chains.last_mut()
                    {
                        let drops = std::mem::take(drops);
                        b.chains.push(Chain::On(chain));
                        for (t, at) in drops {
                            self.dropped(b, t, at);
                        }
                        b.chains.pop();
                    }
                    let module = match chain {
                        ChainKind::Result => "either",
                        ChainKind::Option => "maybe",
                    };
                    let what = format!("the bind at {}:{}", stmt.span.line, stmt.span.col);
                    return self.sugar_call(
                        b,
                        stmt.span,
                        (module, "and_then"),
                        &[
                            SArg::Typed(t, value.span),
                            SArg::Lambda(Lambda {
                                pattern,
                                body: LambdaBody::Chain {
                                    stmts: &stmts[i + 1..],
                                    kind: chain,
                                    end: stmt.span,
                                },
                                what,
                                reuse: false,
                            }),
                        ],
                        expected,
                    );
                }
                ast::StmtKind::Expr(e) if last && kind.is_some() => {
                    return self.chain_final(b, e, kind, expected);
                }
                _ => {
                    let t = self.stmt(b, stmt, None);
                    if let ast::StmtKind::Expr(e) = &stmt.kind {
                        self.dropped(b, t, e.span);
                    }
                }
            }
        }
        let at = stmts.last().map_or(end, |s| s.span);
        self.report(
            b.origin(),
            Code::ChainKind,
            at,
            "a chain block ends with its value, an expression after its last bind".to_owned(),
        );
        TypeId::ERROR
    }

    /// A chain's final expression: `Ok { value: e }` for a `Result` chain, `e` itself for an
    /// option chain (an option passes through: `T??` is `T?`). A `Result` there is refused:
    /// wrapping would nest it.
    fn chain_final(
        &mut self,
        b: &mut Body,
        e: &Expr,
        kind: Option<ChainKind>,
        expected: Option<TypeId>,
    ) -> TypeId {
        if kind != Some(ChainKind::Result) {
            return self.expr(b, e, expected);
        }
        let Some(result) = self.prelude_enum("Result") else {
            return TypeId::ERROR;
        };
        let target = expected.map(|t| self.strip_option(t));
        let (ty, fresh) = self.enum_instance(result, target);
        let index = self.types.enum_def(result).variant("Ok").unwrap_or(0);
        let field = self
            .types
            .payload(ty, index)
            .and_then(|p| match self.types.get(p) {
                Ty::Record(fields) => fields.first().map(|f| f.ty),
                _ => None,
            });
        let got = self.expr(b, e, field);
        if self.chain_kind_of(got) == Some(ChainKind::Result) {
            self.report(
                b.origin(),
                Code::ChainValueDropped,
                e.span,
                "a `Result` chain's value is wrapped in `Ok`, so a `Result` here would nest: \
                 bind it (`x <- e; x`)"
                    .to_owned(),
            );
        }
        if let Some(want) = field {
            self.mismatch(b, e.span, got, want);
        }
        let ty = self.types.resolve(ty);
        if fresh {
            self.unbound_args(b, ty, e.span);
        }
        self.types.resolve(ty)
    }

    /// `e?`: `either.or_raise(e)`, recorded at the `?` expression's span. Only on a
    /// `Result`.
    pub(super) fn propagate(
        &mut self,
        b: &mut Body,
        span: Span,
        inner: &Expr,
        expected: Option<TypeId>,
    ) -> TypeId {
        let t = self.expr(b, inner, None);
        match self.chain_kind_of(t) {
            Some(ChainKind::Result) => self.sugar_call(
                b,
                span,
                ("either", "or_raise"),
                &[SArg::Typed(t, inner.span)],
                expected,
            ),
            found => {
                let resolved = self.types.resolve(t);
                if resolved != TypeId::ERROR {
                    let shown = self.types.display(t);
                    let hint = if found == Some(ChainKind::Option) {
                        ": an option has no error to raise; write `x ?? d`, or `x.ok_or(err)?`"
                    } else {
                        ""
                    };
                    self.report(
                        b.origin(),
                        Code::PropagateNotResult,
                        span,
                        format!("`?` takes a `Result`, not `{shown}`{hint}"),
                    );
                }
                TypeId::ERROR
            }
        }
    }
}
