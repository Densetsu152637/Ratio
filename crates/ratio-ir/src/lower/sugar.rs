//! Sugar that lowers to other forms: comprehensions, bind chains (`let x <- â€¦`), lambdas and
//! `?` propagation, and composition.

use super::expr::join_spans;
use super::{Lowerer, Res_, internal};
use crate::ir::{ArgFrom, Callee, Expr, ExprKind, Func, Param, Pattern, RecordPart, Stmt};
use ratio_check::{ArgSource, CallInfo, EnumId, Key, Origin, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, BinaryOp};

impl Lowerer<'_> {
    /// A call of a built-in the checker recorded at `key` for the functional syntax, with the
    /// written arguments in order: the call a program writing it out would lower to.
    pub(super) fn sugar_builtin(&mut self, key: Span, loc: Span, written: Vec<Expr>) -> Res_<Expr> {
        let Some(info) = self.table().calls.get(&Key::from(key)).cloned() else {
            return internal(format!(
                "a desugared call at {}:{} the checker did not record",
                key.line, key.col
            ));
        };
        let Some(r) = info.callee else {
            return internal("a desugared call of no built-in");
        };
        let order = info
            .args
            .iter()
            .map(|s| match s {
                ArgSource::Receiver => ArgFrom::Written(0),
                ArgSource::Arg(k) => ArgFrom::Written(u32::try_from(*k).unwrap_or(u32::MAX)),
                ArgSource::Default => ArgFrom::Default,
            })
            .collect();
        let type_args = self.type_list(&info.type_args)?;
        let ExprKind::Builtin(name) = self.item_ref(r)? else {
            return internal("a desugared call of no built-in");
        };
        Ok(self.expr_of(
            ExprKind::Call {
                callee: Callee::Builtin(name),
                args: written,
                order,
                type_args,
            },
            loc,
        ))
    }

    /// A one-parameter closure binding `pattern`, whose body `body` lowers in its frame.
    fn lambda(
        &mut self,
        pattern: &ast::Pattern,
        loc: Span,
        body: impl FnOnce(&mut Self) -> Res_<Expr>,
    ) -> Res_<Expr> {
        self.push_frame();
        let pattern = self.pattern(pattern, None)?;
        let body = body(self)?;
        let frame = self.pop_frame()?;
        Ok(self.expr_of(
            ExprKind::Closure(Box::new(Func {
                params: vec![Param {
                    pattern,
                    default: None,
                }],
                slots: frame.next,
                captures: frame.captures,
                body,
            })),
            loc,
        ))
    }

    /// The `for` clause heading `clauses`, its `if`s and the rest, as the checker resolved
    /// them (see `ratio_check`'s comprehension rules): `list.map`, `list.comprehend`,
    /// `list.flat_map`, or `list.flatten` of `list.comprehend`.
    pub(super) fn comp_group(
        &mut self,
        element: &ast::Expr,
        clauses: &[ast::CompClause],
    ) -> Res_<Expr> {
        // Each `for` clause nests a closure: one level, as the checker counts it.
        self.enter()?;
        let out = self.comp_group_inner(element, clauses);
        self.leave();
        out
    }

    fn comp_group_inner(&mut self, element: &ast::Expr, clauses: &[ast::CompClause]) -> Res_<Expr> {
        use ast::CompClauseKind as C;
        let Some((head, rest)) = clauses.split_first() else {
            return internal("a comprehension without a clause");
        };
        let C::For { pattern, iter } = &head.kind else {
            return internal("a comprehension that starts with no `for`");
        };
        let ifs = rest
            .iter()
            .take_while(|c| matches!(c.kind, C::If(_)))
            .count();
        let later = &rest[ifs..];
        let source = self.comp_source(pattern, iter)?;
        let element_fn = |l: &mut Self| {
            if later.is_empty() {
                l.expr(element)
            } else {
                l.comp_group(element, later)
            }
        };
        if ifs == 0 {
            let f = self.lambda(pattern, head.span, element_fn)?;
            return self.sugar_builtin(head.span, head.span, vec![source, f]);
        }
        let conds = &rest[..ifs];
        let keep = self.lambda(pattern, conds[0].span, |l| {
            let mut acc: Option<(Expr, Span)> = None;
            for c in conds {
                let C::If(x) = &c.kind else {
                    return internal("a condition clause without a condition");
                };
                let lowered = l.expr(x)?;
                acc = Some(match acc {
                    None => (lowered, x.span),
                    Some((lhs, at)) => {
                        let span = join_spans(at, x.span);
                        (
                            l.expr_of(ExprKind::And(Box::new(lhs), Box::new(lowered)), span),
                            span,
                        )
                    }
                });
            }
            acc.map(|(e, _)| e)
                .map_or_else(|| internal("no condition"), Ok)
        })?;
        let f = self.lambda(pattern, head.span, element_fn)?;
        let call = self.sugar_builtin(head.span, head.span, vec![source, keep, f])?;
        if later.is_empty() {
            return Ok(call);
        }
        self.sugar_builtin(conds[0].span, conds[0].span, vec![call])
    }

    /// A comprehension's source: the list, `map.entries(m)` or `list.range(a, b)` (the calls
    /// recorded at the pattern's span).
    fn comp_source(&mut self, pattern: &ast::Pattern, iter: &ast::Expr) -> Res_<Expr> {
        if let ast::ExprKind::Binary {
            op: BinaryOp::Range,
            lhs,
            rhs,
        } = &iter.kind
        {
            let written = vec![self.expr(lhs)?, self.expr(rhs)?];
            return self.sugar_builtin(pattern.span, iter.span, written);
        }
        let is_map = self
            .type_at(iter.span)
            .is_some_and(|t| matches!(self.checked.types.get(t), Ty::Map(..)));
        let source = self.expr(iter)?;
        if is_map {
            return self.sugar_builtin(pattern.span, iter.span, vec![source]);
        }
        Ok(source)
    }

    /// A chain block: the statements before its first bind, then the bind's
    /// `and_then`. With no statement before the bind it is the call itself.
    pub(super) fn chain(&mut self, block: &ast::Block) -> Res_<Expr> {
        let first = block
            .stmts
            .iter()
            .position(|s| matches!(s.kind, ast::StmtKind::Bind { .. }))
            .unwrap_or(0);
        if first == 0 {
            return self.chain_from(&block.stmts);
        }
        let mut stmts = block
            .stmts
            .iter()
            .take(first)
            .map(|s| self.stmt(s))
            .collect::<Res_<Vec<_>>>()?;
        let call = self.chain_from(&block.stmts[first..])?;
        stmts.push(Stmt::Expr(call));
        Ok(self.expr_of(ExprKind::Block(stmts), block.span))
    }

    /// `either.and_then(source, |p| rest)` (or `maybe.and_then`) for the bind heading `stmts`.
    fn chain_from(&mut self, stmts: &[ast::Stmt]) -> Res_<Expr> {
        // Each bind nests a closure: one level, as the checker counts it.
        self.enter()?;
        let out = self.chain_from_inner(stmts);
        self.leave();
        out
    }

    fn chain_from_inner(&mut self, stmts: &[ast::Stmt]) -> Res_<Expr> {
        let Some((bind, rest)) = stmts.split_first() else {
            return internal("an empty chain");
        };
        let ast::StmtKind::Bind { pattern, value } = &bind.kind else {
            return internal("a chain that starts with no bind");
        };
        let result = match self.table().calls.get(&Key::from(bind.span)) {
            Some(CallInfo {
                callee: Some(r), ..
            }) => self.checked.builtin_name(*r).as_deref() == Some("either.and_then"),
            _ => return internal("a bind the checker did not resolve"),
        };
        let source = self.expr(value)?;
        let f = self.lambda(pattern, bind.span, |l| l.chain_body(rest, result))?;
        self.sugar_builtin(bind.span, bind.span, vec![source, f])
    }

    /// The body of a bind's closure: the statements up to the next bind, then that bind's
    /// call or the chain's value; a block only when there are such statements.
    fn chain_body(&mut self, rest: &[ast::Stmt], result: bool) -> Res_<Expr> {
        let next = rest
            .iter()
            .position(|s| matches!(s.kind, ast::StmtKind::Bind { .. }));
        let upto = next.unwrap_or(rest.len().saturating_sub(1));
        // In written order: the statements, then the bind or the value (which may use them).
        let mut stmts = rest
            .iter()
            .take(upto)
            .map(|s| self.stmt(s))
            .collect::<Res_<Vec<_>>>()?;
        let tail = match next {
            Some(i) => self.chain_from(&rest[i..])?,
            None => match rest.last().map(|s| &s.kind) {
                Some(ast::StmtKind::Expr(e)) => self.chain_value(e, result)?,
                _ => return internal("a chain without a value"),
            },
        };
        if stmts.is_empty() {
            return Ok(tail);
        }
        stmts.push(Stmt::Expr(tail));
        let span = join_spans(rest[0].span, rest[rest.len() - 1].span);
        Ok(self.expr_of(ExprKind::Block(stmts), span))
    }

    /// A chain's value: `Ok { value: e }` for a `Result` chain, `e` for an option chain.
    fn chain_value(&mut self, e: &ast::Expr, result: bool) -> Res_<Expr> {
        let value = self.expr(e)?;
        if !result {
            return Ok(value);
        }
        let Some(en) = self.prelude_enum("Result") else {
            return internal("no `Result` enum");
        };
        let def = self.checked.types.enum_def(en);
        let Some(index) = def.variant("Ok") else {
            return internal("`Result` has no `Ok`");
        };
        let Some(payload) = def.variants[index].payload else {
            return internal("`Ok` has no payload");
        };
        let enum_ = self.enum_index(en)?;
        let ty = self.type_index(payload)?;
        let record = self.expr_of(
            ExprKind::Record {
                parts: vec![RecordPart::Field("value".to_owned(), value)],
                ty,
            },
            e.span,
        );
        Ok(self.expr_of(
            ExprKind::Variant {
                enum_,
                index: u32::try_from(index).unwrap_or(u32::MAX),
                payload: Some(Box::new(record)),
            },
            e.span,
        ))
    }

    /// The prelude's enum `name`.
    fn prelude_enum(&self, name: &str) -> Option<EnumId> {
        self.checked
            .enum_items
            .iter()
            .enumerate()
            .find(|(i, r)| {
                r.origin == Origin::Std(0)
                    && self
                        .checked
                        .types
                        .enum_def(EnumId(u32::try_from(*i).unwrap_or(u32::MAX)))
                        .name
                        == name
            })
            .map(|(i, _)| EnumId(u32::try_from(i).unwrap_or(u32::MAX)))
    }

    /// The closure `|a…| g(f(a…))` of `n` parameters: `g` is local `n` and `f` local `n + 1`,
    /// captured from the outer slots `(g, f)`.
    fn compose_closure(&mut self, span: Span, n: u32, outer: (u32, u32)) -> Expr {
        let (second, first) = (n, n + 1);
        let args: Vec<Expr> = (0..n)
            .map(|i| self.expr_of(ExprKind::Local(i), span))
            .collect();
        let inner = self.call_local(first, args, (0..n).map(ArgFrom::Written).collect(), span);
        let outer_call = self.call_local(second, vec![inner], vec![ArgFrom::Written(0)], span);
        self.expr_of(
            ExprKind::Closure(Box::new(Func {
                params: (0..n)
                    .map(|slot| Param {
                        pattern: Pattern::Bind { slot, sub: None },
                        default: None,
                    })
                    .collect(),
                slots: n + 2,
                captures: vec![(outer.0, second), (outer.1, first)],
                body: outer_call,
            })),
            span,
        )
    }

    /// A call of the function value in local `slot`.
    fn call_local(&mut self, slot: u32, args: Vec<Expr>, order: Vec<ArgFrom>, span: Span) -> Expr {
        let callee = self.expr_of(ExprKind::Local(slot), span);
        self.expr_of(
            ExprKind::Call {
                callee: Callee::Value(Box::new(callee)),
                args,
                order,
                type_args: Vec::new(),
            },
            span,
        )
    }

    /// `f.then(g)` and `g.compose(f)`: the receiver and the argument into fresh locals, in
    /// written order, then the closure `|a…| g(f(a…))` capturing them.
    pub(super) fn compose(
        &mut self,
        e: &ast::Expr,
        object: &ast::Expr,
        arg: &ast::Expr,
        then: bool,
    ) -> Res_<Expr> {
        let receiver = self.expr(object)?;
        let argument = self.expr(arg)?;
        let (r_slot, a_slot) = (self.fresh_slot()?, self.fresh_slot()?);
        let first_at = if then { object.span } else { arg.span };
        let arity = match self.type_at(first_at).map(|t| self.checked.types.get(t)) {
            Some(Ty::Fn(ps, _)) => ps.len(),
            _ => return internal("a composition of something that is not a function"),
        };
        let n = u32::try_from(arity).unwrap_or(u32::MAX);
        let (first_outer, second_outer) = if then {
            (r_slot, a_slot)
        } else {
            (a_slot, r_slot)
        };
        // Numbered as a closure written `|a| g(f(a))` numbers them: by first reference, the
        // outer callee first.
        let closure = self.compose_closure(e.span, n, (second_outer, first_outer));
        let stmts = vec![
            Stmt::Let {
                pattern: Pattern::Bind {
                    slot: r_slot,
                    sub: None,
                },
                value: receiver,
            },
            Stmt::Let {
                pattern: Pattern::Bind {
                    slot: a_slot,
                    sub: None,
                },
                value: argument,
            },
            Stmt::Expr(closure),
        ];
        Ok(self.expr_of(ExprKind::Block(stmts), e.span))
    }
}
