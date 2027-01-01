//! Expressions: the walker over the checked tree, names, members, literals and operators.

use super::{Lowerer, Res_, internal};
use crate::ir::{
    Arm, BinOp, Catch, Expr, ExprKind, Func, ItemId, ListItem, Lit, Param, Pattern, RecordPart,
    UnOp,
};
use ratio_check::{Coercion, ItemRef, Key, Origin, PatRes, Res, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, BinaryOp, Condition, Else, PatternKind, StrPart, UnaryOp};

/// A span from the start of `a` to the end of `b`.
pub(super) fn join_spans(a: Span, b: Span) -> Span {
    Span {
        start: a.start,
        end: b.end,
        line: a.line,
        col: a.col,
        end_line: b.end_line,
        end_col: b.end_col,
    }
}

/// Whether `e` is a method stage of a pipe (`.m(a)`): its innermost object is the piped value.
fn stage_receiver(mut e: &ast::Expr) -> bool {
    loop {
        match &e.kind {
            ast::ExprKind::Receiver => return true,
            ast::ExprKind::Member { object, .. }
            | ast::ExprKind::Index { object, .. }
            | ast::ExprKind::Propagate(object) => e = object,
            ast::ExprKind::Call { callee, .. } => e = callee,
            _ => return false,
        }
    }
}

impl Lowerer<'_> {
    pub(super) fn expr(&mut self, e: &ast::Expr) -> Res_<Expr> {
        self.enter()?;
        let out = self.expr_inner(e);
        self.leave();
        out
    }

    fn boxed(&mut self, e: &ast::Expr) -> Res_<Box<Expr>> {
        Ok(Box::new(self.expr(e)?))
    }

    pub(super) fn res(&self, span: Span) -> Option<Res> {
        self.table().res.get(&Key::from(span)).cloned()
    }

    fn expr_inner(&mut self, e: &ast::Expr) -> Res_<Expr> {
        use ast::ExprKind as K;
        let kind = match &e.kind {
            K::Error => return internal("an error node in a clean program"),
            K::Lit(lit) => return self.literal(lit, e.span),
            K::Name(id) => self.name(id.span, e.span)?,
            K::Paren(inner) => return self.expr(inner),
            K::Tuple(items) => ExprKind::Tuple(self.exprs(items)?),
            K::List(items) => return self.list_expr(items, e.span),
            K::Record(lit) => return self.record_lit(lit, e.span),
            K::Variant { fields, .. } => self.variant_literal(e.span, fields)?,
            K::Do(b) => return self.do_block(b),
            K::Block(b) => return self.block(b),
            K::Unary { op, operand } => self.unary(*op, operand)?,
            K::Binary { op, lhs, rhs } => self.binary(e, *op, lhs, rhs)?,
            K::Call { callee, args, .. } => return self.call(e, callee, args),
            K::Member {
                object,
                name,
                optional,
            } => return self.member(e, object, &name.name, *optional),
            K::Index { object, index } => self.index_expr(object, index)?,
            K::WithOverride { call, config } => self.override_expr(call, config)?,
            K::If { cond, then, else_ } => {
                return self.if_expr(e, cond, then, else_.as_deref());
            }
            K::Match { scrutinee, arms } => self.match_expr(scrutinee, arms)?,
            K::For {
                pattern,
                iter,
                body,
            } => self.for_loop(pattern, iter, body)?,
            K::While { cond, body } => self.while_loop(cond, body)?,
            K::Loop(b) => ExprKind::Loop(Box::new(self.block(b)?)),
            K::Repeat { count, body } => self.repeat_expr(count, body)?,
            K::Try { body, catch } => self.try_expr(body, catch)?,
            K::Par(xs) => ExprKind::Par(self.exprs(xs)?),
            K::Race(xs) => ExprKind::Race(self.exprs(xs)?),
            K::WithTimeout {
                duration,
                body,
                else_,
            } => self.timeout_expr(duration, body, else_.as_ref())?,
            K::With { config, body } => self.with_expr(config, body)?,
            K::Closure { params, body } => self.closure_expr(params, body)?,
            K::FnExpr { params, body, .. } => self.fn_expr(params, body)?,
            K::Prompt(body) => {
                let trusted = self
                    .type_at(e.span)
                    .is_some_and(|ty| matches!(self.checked.types.get(ty), Ty::TrustedPrompt));
                return self.prompt_expr(body, trusted);
            }
            K::Return(x) => ExprKind::Return(self.opt(x.as_deref())?),
            K::Break(x) => ExprKind::Break(self.opt(x.as_deref())?),
            K::Continue => ExprKind::Continue,
            K::Raise(x) => ExprKind::Raise(self.boxed(x)?),
            K::Comprehension { element, clauses } => return self.comp_group(element, clauses),
            K::Placeholder => self.name(e.span, e.span)?,
            K::Implicit { hole, body } => self.implicit_closure(*hole, body)?,
            K::Receiver => return self.receiver(),
            K::Propagate(x) => return self.propagate(e.span, x),
        };
        Ok(self.expr_of(kind, e.span))
    }

    /// A `do` block: a chain when it has a bind, else a plain block.
    fn do_block(&mut self, b: &ast::Block) -> Res_<Expr> {
        if b.stmts
            .iter()
            .any(|s| matches!(s.kind, ast::StmtKind::Bind { .. }))
        {
            self.chain(b)
        } else {
            self.block(b)
        }
    }

    fn index_expr(&mut self, object: &ast::Expr, index: &ast::Expr) -> Res_<ExprKind> {
        Ok(ExprKind::Index {
            object: self.boxed(object)?,
            index: self.boxed(index)?,
        })
    }

    fn fn_expr(&mut self, params: &[ast::Param], body: &ast::Block) -> Res_<ExprKind> {
        Ok(ExprKind::Closure(Box::new(self.func(params, body, None)?)))
    }

    fn unary(&mut self, op: UnaryOp, operand: &ast::Expr) -> Res_<ExprKind> {
        let op = match op {
            UnaryOp::Neg => UnOp::Neg,
            UnaryOp::Not => UnOp::Not,
        };
        Ok(ExprKind::Unary(op, self.boxed(operand)?))
    }

    fn override_expr(&mut self, call: &ast::Expr, config: &ast::RecordLit) -> Res_<ExprKind> {
        Ok(ExprKind::Override {
            call: self.boxed(call)?,
            config: Box::new(self.record_lit(config, config.span)?),
        })
    }

    fn match_expr(&mut self, scrutinee: &ast::Expr, arms: &[ast::Arm]) -> Res_<ExprKind> {
        Ok(ExprKind::Match {
            scrutinee: self.boxed(scrutinee)?,
            arms: self.arms(arms)?,
        })
    }

    fn repeat_expr(&mut self, count: &ast::Expr, body: &ast::Block) -> Res_<ExprKind> {
        Ok(ExprKind::Repeat {
            count: self.boxed(count)?,
            body: Box::new(self.block(body)?),
        })
    }

    fn with_expr(&mut self, config: &ast::RecordLit, body: &ast::Block) -> Res_<ExprKind> {
        Ok(ExprKind::With {
            config: Box::new(self.record_lit(config, config.span)?),
            body: Box::new(self.block(body)?),
        })
    }

    /// The object of the method stage being lowered.
    fn receiver(&mut self) -> Res_<Expr> {
        match self.stages.last_mut().and_then(Option::take) {
            Some(x) => Ok(x),
            None => internal("a method stage's object outside its pipe"),
        }
    }

    fn propagate(&mut self, span: Span, x: &ast::Expr) -> Res_<Expr> {
        let inner = self.expr(x)?;
        self.sugar_builtin(span, span, vec![inner])
    }

    /// A list literal; a list the checker coerced to a tool set is one.
    fn list_expr(&mut self, items: &[ast::ListItem], span: Span) -> Res_<Expr> {
        let out = items
            .iter()
            .map(|item| {
                let x = self.expr(&item.expr)?;
                Ok(if item.spread {
                    ListItem::Spread(x)
                } else {
                    ListItem::One(x)
                })
            })
            .collect::<Res_<Vec<_>>>()?;
        let list = self.expr_of(ExprKind::List(out), span);
        if self.table().coercions.get(&Key::from(span)) == Some(&Coercion::ToolSet) {
            Ok(self.expr_of(ExprKind::ToolSet(Box::new(list)), span))
        } else {
            Ok(list)
        }
    }

    /// A variant literal `V { … }`, with its payload record when the variant has one.
    fn variant_literal(&mut self, span: Span, fields: &ast::RecordLit) -> Res_<ExprKind> {
        let Some(Res::Variant(en, index)) = self.res(span) else {
            return internal("a variant literal the checker did not resolve");
        };
        let enum_ = self.enum_index(en)?;
        let payload_ty = self.checked.types.enum_def(en).variants[index].payload;
        let payload = match payload_ty {
            Some(t) => {
                let ty = self.type_index(t)?;
                let parts = self.record_parts(fields)?;
                Some(Box::new(
                    self.expr_of(ExprKind::Record { parts, ty }, fields.span),
                ))
            }
            None => None,
        };
        Ok(ExprKind::Variant {
            enum_,
            index: u32::try_from(index).unwrap_or(u32::MAX),
            payload,
        })
    }

    /// `if c { … } else { … }`; an `if let` declares its pattern's bindings before its branch.
    fn if_expr(
        &mut self,
        e: &ast::Expr,
        cond: &Condition,
        then: &ast::Block,
        else_: Option<&Else>,
    ) -> Res_<Expr> {
        if let Condition::Let { .. } = cond {
            return self.if_let(e, cond, then, else_);
        }
        let Condition::Expr(c) = cond else {
            return internal("an if without a condition");
        };
        let cond = self.boxed(c)?;
        let then = Box::new(self.block(then)?);
        let kind = ExprKind::If {
            cond,
            then,
            else_: self.else_branch(else_)?,
        };
        Ok(self.expr_of(kind, e.span))
    }

    /// `for p in xs { … }`.
    fn for_loop(
        &mut self,
        pattern: &ast::Pattern,
        iter: &ast::Expr,
        body: &ast::Block,
    ) -> Res_<ExprKind> {
        let iter = self.boxed(iter)?;
        let pattern = self.pattern(pattern, None)?;
        Ok(ExprKind::For {
            pattern,
            iter,
            body: Box::new(self.block(body)?),
        })
    }

    /// `while c { … }` and `while let p = v { … }`.
    fn while_loop(&mut self, cond: &Condition, body: &ast::Block) -> Res_<ExprKind> {
        Ok(match cond {
            Condition::Expr(c) => ExprKind::While {
                cond: self.boxed(c)?,
                body: Box::new(self.block(body)?),
            },
            Condition::Let { pattern, value } => {
                let unwrap = self.unwraps(pattern, value);
                let value = self.boxed(value)?;
                let pattern = self.pattern(pattern, None)?;
                ExprKind::WhileLet {
                    pattern,
                    value,
                    unwrap,
                    body: Box::new(self.block(body)?),
                }
            }
        })
    }

    /// `try { … } catch …`, with arms or a bound error.
    fn try_expr(&mut self, body: &ast::Block, catch: &ast::Catch) -> Res_<ExprKind> {
        let body = Box::new(self.block(body)?);
        let catch = match catch {
            ast::Catch::Arms(arms) => Catch::Arms(self.arms(arms)?),
            ast::Catch::Bind { name, body } => {
                let slot = self.bound_at(name.span)?;
                Catch::Bind(slot, Box::new(self.block(body)?))
            }
        };
        Ok(ExprKind::Try { body, catch })
    }

    /// `with timeout d { … } else { … }`.
    fn timeout_expr(
        &mut self,
        duration: &ast::Expr,
        body: &ast::Block,
        else_: Option<&ast::Block>,
    ) -> Res_<ExprKind> {
        Ok(ExprKind::WithTimeout {
            duration: self.boxed(duration)?,
            body: Box::new(self.block(body)?),
            else_: match else_ {
                Some(b) => Some(Box::new(self.block(b)?)),
                None => None,
            },
        })
    }

    /// `|a, b| body`: a closure in its own frame.
    fn closure_expr(&mut self, params: &[ast::ClosureParam], body: &ast::Expr) -> Res_<ExprKind> {
        self.push_frame();
        let ps = params
            .iter()
            .map(|p| {
                Ok(Param {
                    pattern: self.pattern(&p.pattern, None)?,
                    default: None,
                })
            })
            .collect::<Res_<Vec<_>>>()?;
        let body = self.expr(body)?;
        let frame = self.pop_frame()?;
        Ok(ExprKind::Closure(Box::new(Func {
            params: ps,
            slots: frame.next,
            captures: frame.captures,
            body,
        })))
    }

    /// The one-parameter closure a `_` in an expression makes: `hole` is the `_`'s span.
    fn implicit_closure(&mut self, hole: Span, body: &ast::Expr) -> Res_<ExprKind> {
        self.push_frame();
        let slot = self.bound_at(hole)?;
        let body = self.expr(body)?;
        let frame = self.pop_frame()?;
        Ok(ExprKind::Closure(Box::new(Func {
            params: vec![Param {
                pattern: Pattern::Bind { slot, sub: None },
                default: None,
            }],
            slots: frame.next,
            captures: frame.captures,
            body,
        })))
    }

    fn opt(&mut self, x: Option<&ast::Expr>) -> Res_<Option<Box<Expr>>> {
        match x {
            Some(x) => Ok(Some(self.boxed(x)?)),
            None => Ok(None),
        }
    }

    fn exprs(&mut self, xs: &[ast::Expr]) -> Res_<Vec<Expr>> {
        xs.iter().map(|x| self.expr(x)).collect()
    }

    fn arms(&mut self, arms: &[ast::Arm]) -> Res_<Vec<Arm>> {
        arms.iter()
            .map(|a| {
                let pattern = self.pattern(&a.pattern, None)?;
                let guard = match &a.guard {
                    Some(g) => Some(self.expr(g)?),
                    None => None,
                };
                Ok(Arm {
                    pattern,
                    guard,
                    body: self.expr(&a.body)?,
                })
            })
            .collect()
    }

    /// Whether `if let pattern = value` matches the present value of an option.
    fn unwraps(&self, pattern: &ast::Pattern, value: &ast::Expr) -> bool {
        let is_option = self
            .type_at(value.span)
            .is_some_and(|t| matches!(self.checked.types.get(t), Ty::Option(_)));
        let none_pattern = matches!(pattern.kind, PatternKind::Lit(ast::Lit::None))
            && !matches!(
                self.table().patterns.get(&Key::from(pattern.span)),
                Some(PatRes::Variant(..))
            );
        is_option && !none_pattern
    }

    fn else_branch(&mut self, else_: Option<&Else>) -> Res_<Option<Box<Expr>>> {
        Ok(match else_ {
            Some(Else::If(x)) => Some(self.boxed(x)?),
            Some(Else::Block(b)) => Some(Box::new(self.block(b)?)),
            None => None,
        })
    }

    fn if_let(
        &mut self,
        e: &ast::Expr,
        cond: &Condition,
        then: &ast::Block,
        else_: Option<&Else>,
    ) -> Res_<Expr> {
        let Condition::Let { pattern, value } = cond else {
            return internal("if_let without a let condition");
        };
        let unwrap = self.unwraps(pattern, value);
        let value = self.boxed(value)?;
        let pattern = self.pattern(pattern, None)?;
        let then = Box::new(self.block(then)?);
        let else_ = self.else_branch(else_)?;
        Ok(self.expr_of(
            ExprKind::IfLet {
                pattern,
                value,
                unwrap,
                then,
                else_,
            },
            e.span,
        ))
    }

    fn literal(&mut self, lit: &ast::Lit, span: Span) -> Res_<Expr> {
        let kind = match lit {
            ast::Lit::Int(v) | ast::Lit::Quantity(v) => ExprKind::Lit(Lit::Int(*v)),
            ast::Lit::Float(v) => ExprKind::Lit(Lit::Float(*v)),
            ast::Lit::Duration(v) => ExprKind::Lit(Lit::Duration(*v)),
            ast::Lit::Money(v) => ExprKind::Lit(Lit::Money(*v)),
            ast::Lit::Bool(v) => ExprKind::Lit(Lit::Bool(*v)),
            ast::Lit::None => match self.res(span) {
                Some(Res::Variant(en, index)) => ExprKind::Variant {
                    enum_: self.enum_index(en)?,
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                    payload: None,
                },
                _ => ExprKind::Lit(Lit::None),
            },
            ast::Lit::Str(s) => return self.string(s, span),
        };
        Ok(self.expr_of(kind, span))
    }

    fn string(&mut self, s: &ast::StringLit, span: Span) -> Res_<Expr> {
        let plain = s.parts.iter().all(|p| matches!(p, StrPart::Text(_)));
        if plain {
            let text: String = s
                .parts
                .iter()
                .map(|p| match p {
                    StrPart::Text(t) => t.as_str(),
                    StrPart::Interp { .. } => "",
                })
                .collect();
            let coercion = self.table().coercions.get(&Key::from(span)).copied();
            return Ok(match coercion {
                Some(Coercion::ModelName) => self.model_name(text, span)?,
                Some(Coercion::ToolPattern) => self.expr_of(ExprKind::ToolName(text), span),
                _ => self.expr_of(ExprKind::Lit(Lit::Str(text)), span),
            });
        }
        let parts = s
            .parts
            .iter()
            .filter_map(|p| match p {
                StrPart::Text(t) if t.is_empty() => None,
                StrPart::Text(t) => {
                    Some(Ok(self.expr_of(ExprKind::Lit(Lit::Str(t.clone())), span)))
                }
                StrPart::Interp { expr, spec, span } => Some(self.boxed(expr).map(|value| {
                    self.expr_of(
                        ExprKind::Show {
                            value,
                            spec: spec.clone(),
                        },
                        *span,
                    )
                })),
            })
            .collect::<Res_<Vec<_>>>()?;
        Ok(self.expr_of(ExprKind::Concat(parts), span))
    }

    /// A string literal where a `ModelRef` is expected: `ModelRef.Named { id }`.
    fn model_name(&mut self, text: String, span: Span) -> Res_<Expr> {
        let Some(t) = self.type_at(span) else {
            return internal("a model name without a type");
        };
        let t = match self.checked.types.get(t) {
            Ty::Option(inner) => *inner,
            _ => t,
        };
        let Some(en) = self.checked.types.as_enum(t) else {
            return internal("a model name whose type is not an enum");
        };
        let Some(index) = self.checked.types.enum_def(en).variant("Named") else {
            return internal("ModelRef has no Named variant");
        };
        let payload_ty = self.checked.types.enum_def(en).variants[index].payload;
        let enum_ = self.enum_index(en)?;
        let ty = match payload_ty {
            Some(p) => self.type_index(p)?,
            None => return internal("ModelRef.Named has no payload"),
        };
        let id = self.expr_of(ExprKind::Lit(Lit::Str(text)), span);
        let payload = self.expr_of(
            ExprKind::Record {
                parts: vec![RecordPart::Field("id".to_owned(), id)],
                ty,
            },
            span,
        );
        Ok(self.expr_of(
            ExprKind::Variant {
                enum_,
                index: u32::try_from(index).unwrap_or(u32::MAX),
                payload: Some(Box::new(payload)),
            },
            span,
        ))
    }

    /// A name expression at `span` (the identifier's span is `id_span`).
    pub(super) fn name(&mut self, id_span: Span, span: Span) -> Res_<ExprKind> {
        let res = self.res(span).or_else(|| self.res(id_span));
        self.resolved(res, span)
    }

    fn resolved(&mut self, res: Option<Res>, span: Span) -> Res_<ExprKind> {
        Ok(match res {
            Some(Res::Local(id)) => ExprKind::Local(self.local(id)?),
            Some(Res::Item(r)) => self.item_ref(r)?,
            Some(Res::Variant(en, index)) => ExprKind::Variant {
                enum_: self.enum_index(en)?,
                index: u32::try_from(index).unwrap_or(u32::MAX),
                payload: None,
            },
            Some(Res::Tool(name)) => ExprKind::ToolName(name),
            other => {
                return internal(format!(
                    "a name at {}:{} resolved to {other:?}",
                    span.line, span.col
                ));
            }
        })
    }

    pub(super) fn item_ref(&mut self, r: ItemRef) -> Res_<ExprKind> {
        Ok(match r.origin {
            Origin::Module(m) => ExprKind::Item(ItemId {
                module: u32::try_from(m.0).unwrap_or(u32::MAX),
                item: u32::try_from(r.index).unwrap_or(u32::MAX),
            }),
            Origin::Std(_) => match self.checked.builtin_name(r) {
                #[cfg(feature = "r6-token-pilot")]
                Some(name)
                    if self.in_test_body
                        && matches!(
                            name.as_str(),
                            "r6_token.check_write"
                                | "r6_token.check_edit"
                                | "r6_token.write"
                                | "r6_token.edit"
                        ) =>
                {
                    ExprKind::Builtin(name)
                }
                Some(name) if name.starts_with("r6_token.") => {
                    return internal("the R6 token pilot has no executable lowering");
                }
                Some(name) => ExprKind::Builtin(name),
                None => return internal("a built-in with no name"),
            },
        })
    }

    fn member(
        &mut self,
        e: &ast::Expr,
        object: &ast::Expr,
        name: &str,
        optional: bool,
    ) -> Res_<Expr> {
        let res = self.res(e.span);
        match res {
            Some(Res::Field(_)) | None => {
                let obj = self.expr(object)?;
                if optional {
                    let slot = self.fresh_slot()?;
                    let local = self.expr_of(ExprKind::Local(slot), object.span);
                    let then = self.expr_of(
                        ExprKind::Field {
                            object: Box::new(local),
                            name: name.to_owned(),
                        },
                        e.span,
                    );
                    Ok(self.expr_of(
                        ExprKind::OptChain {
                            object: Box::new(obj),
                            slot,
                            then: Box::new(then),
                        },
                        e.span,
                    ))
                } else {
                    Ok(self.expr_of(
                        ExprKind::Field {
                            object: Box::new(obj),
                            name: name.to_owned(),
                        },
                        e.span,
                    ))
                }
            }
            other => {
                let kind = self.resolved(other, e.span)?;
                Ok(self.expr_of(kind, e.span))
            }
        }
    }

    fn binary(
        &mut self,
        e: &ast::Expr,
        op: BinaryOp,
        lhs: &ast::Expr,
        rhs: &ast::Expr,
    ) -> Res_<ExprKind> {
        let op = match op {
            BinaryOp::Pipe if stage_receiver(rhs) => {
                let left = self.expr(lhs)?;
                self.stages.push(Some(left));
                let out = self.expr(rhs);
                self.stages.pop();
                return Ok(out?.kind);
            }
            BinaryOp::Pipe => {
                let (callee, args): (&ast::Expr, &[Arg]) = match &rhs.kind {
                    ast::ExprKind::Call { callee, args, .. } => (callee, args),
                    _ => (rhs, &[]),
                };
                return Ok(self
                    .call_with(e.span, callee, Some((lhs, false)), args)?
                    .kind);
            }
            BinaryOp::Coalesce => {
                return Ok(ExprKind::Coalesce(self.boxed(lhs)?, self.boxed(rhs)?));
            }
            BinaryOp::Or => return Ok(ExprKind::Or(self.boxed(lhs)?, self.boxed(rhs)?)),
            BinaryOp::And => return Ok(ExprKind::And(self.boxed(lhs)?, self.boxed(rhs)?)),
            BinaryOp::Is => {
                let value = self.boxed(lhs)?;
                let Some(Res::Variant(en, index)) = self.res(rhs.span) else {
                    return internal("an `is` test the checker did not resolve");
                };
                return Ok(ExprKind::Is {
                    value,
                    enum_: self.enum_index(en)?,
                    index: u32::try_from(index).unwrap_or(u32::MAX),
                });
            }
            BinaryOp::Eq => BinOp::Eq,
            BinaryOp::Ne => BinOp::Ne,
            BinaryOp::Lt => BinOp::Lt,
            BinaryOp::Le => BinOp::Le,
            BinaryOp::Gt => BinOp::Gt,
            BinaryOp::Ge => BinOp::Ge,
            BinaryOp::In => BinOp::In,
            BinaryOp::Range => BinOp::Range,
            BinaryOp::RangeInclusive => BinOp::RangeInclusive,
            BinaryOp::Add => BinOp::Add,
            BinaryOp::Sub => BinOp::Sub,
            BinaryOp::Mul => BinOp::Mul,
            BinaryOp::Div => BinOp::Div,
            BinaryOp::Rem => BinOp::Rem,
        };
        Ok(ExprKind::Binary(op, self.boxed(lhs)?, self.boxed(rhs)?))
    }
}
