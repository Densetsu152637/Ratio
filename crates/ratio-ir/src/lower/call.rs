//! Calls, records and variant literals.

use super::{Lowerer, Res_, internal, pure_builtins};
use crate::ir::{ArgFrom, Callee, Expr, ExprKind, FieldType, RecordPart, Type};
use ratio_check::{ArgSource, CallInfo, Coercion, ItemRef, Key, Res, Sugar, Ty, TypeId};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, FieldInit, RecordLit};

impl Lowerer<'_> {
    pub(super) fn call(&mut self, e: &ast::Expr, callee: &ast::Expr, args: &[Arg]) -> Res_<Expr> {
        match self.table().sugar.get(&Key::from(e.span)).copied() {
            Some(Sugar::UnwrapOr) => {
                let (x, d) = match (&callee.kind, args) {
                    (_, [x, d]) => (self.expr(&x.value)?, self.expr(&d.value)?),
                    (ast::ExprKind::Member { object, .. }, [d]) => {
                        (self.expr(object)?, self.expr(&d.value)?)
                    }
                    _ => return internal("an `unwrap_or` of the wrong shape"),
                };
                return Ok(self.expr_of(ExprKind::Coalesce(Box::new(x), Box::new(d)), e.span));
            }
            Some(sugar @ (Sugar::Then | Sugar::Compose)) => {
                let (ast::ExprKind::Member { object, .. }, [arg]) = (&callee.kind, args) else {
                    return internal("a composition of the wrong shape");
                };
                return self.compose(e, object, &arg.value, sugar == Sugar::Then);
            }
            None => {}
        }
        // A method call: `x.f(a)` (receiver `x`) unless `x` is a module or the member is a
        // field holding a function.
        if let ast::ExprKind::Member {
            object, optional, ..
        } = &callee.kind
        {
            let info = self.table().calls.get(&Key::from(e.span)).cloned();
            let has_receiver = info
                .as_ref()
                .is_some_and(|i| i.args.contains(&ArgSource::Receiver));
            if has_receiver {
                return self.call_with(e.span, callee, Some((object, *optional)), args);
            }
            if let Some(Res::Field(_)) = self.res(callee.span) {
                // `r.f(a)`: call the function in field `f` (through `?.` when optional).
                return self.call_with(e.span, callee, None, args);
            }
        }
        self.call_with(e.span, callee, None, args)
    }

    /// A call at `span` of `callee`, with a receiver (`x.f(…)` or `x |> f(…)`) and the
    /// written arguments.
    pub(super) fn call_with(
        &mut self,
        span: Span,
        callee: &ast::Expr,
        receiver: Option<(&ast::Expr, bool)>,
        args: &[Arg],
    ) -> Res_<Expr> {
        let Some(info) = self.table().calls.get(&Key::from(span)).cloned() else {
            return internal(format!(
                "a call at {}:{} the checker did not record",
                span.line, span.col
            ));
        };
        let CallInfo {
            callee: target,
            type_args,
            args: sources,
        } = info;
        // Optional receiver: `x?.f(a)` is `none` when `x` is.
        if let Some((object, true)) = receiver {
            let obj = self.expr(object)?;
            let slot = self.fresh_slot()?;
            let local = self.expr_of(ExprKind::Local(slot), object.span);
            let then = self.finish_call(
                span,
                callee,
                target,
                &type_args,
                &sources,
                Some(local),
                args,
            )?;
            return Ok(self.expr_of(
                ExprKind::OptChain {
                    object: Box::new(obj),
                    slot,
                    then: Box::new(then),
                },
                span,
            ));
        }
        // A function held in an optional record's field: `r?.f(a)`.
        if receiver.is_none()
            && target.is_none()
            && let ast::ExprKind::Member {
                object,
                name,
                optional: true,
            } = &callee.kind
            && matches!(self.res(callee.span), Some(Res::Field(_)))
        {
            let obj = self.expr(object)?;
            let slot = self.fresh_slot()?;
            let local = self.expr_of(ExprKind::Local(slot), object.span);
            let field = self.expr_of(
                ExprKind::Field {
                    object: Box::new(local),
                    name: name.name.clone(),
                },
                callee.span,
            );
            let then = self.value_call(span, field, &sources, None, args)?;
            return Ok(self.expr_of(
                ExprKind::OptChain {
                    object: Box::new(obj),
                    slot,
                    then: Box::new(then),
                },
                span,
            ));
        }
        let recv = match receiver {
            Some((object, _)) => Some(self.expr(object)?),
            None => None,
        };
        self.finish_call(span, callee, target, &type_args, &sources, recv, args)
    }

    #[allow(clippy::too_many_arguments, reason = "a call's parts")]
    pub(super) fn finish_call(
        &mut self,
        span: Span,
        callee: &ast::Expr,
        target: Option<ItemRef>,
        type_args: &[TypeId],
        sources: &[ArgSource],
        receiver: Option<Expr>,
        args: &[Arg],
    ) -> Res_<Expr> {
        let Some(r) = target else {
            // A function value: the callee expression itself (for `r.f(a)`, the field).
            let f = match &callee.kind {
                ast::ExprKind::Member { object, name, .. }
                    if matches!(self.res(callee.span), Some(Res::Field(_))) =>
                {
                    let obj = self.expr(object)?;
                    self.expr_of(
                        ExprKind::Field {
                            object: Box::new(obj),
                            name: name.name.clone(),
                        },
                        callee.span,
                    )
                }
                _ => self.expr(callee)?,
            };
            return self.value_call(span, f, sources, receiver, args);
        };
        let has_receiver = receiver.is_some();
        let mut written: Vec<Expr> = Vec::with_capacity(args.len() + 1);
        if let Some(r) = receiver {
            written.push(r);
        }
        for a in args {
            written.push(self.expr(&a.value)?);
        }
        let shift = u32::from(has_receiver);
        let order: Vec<ArgFrom> = sources
            .iter()
            .map(|s| match s {
                ArgSource::Receiver => ArgFrom::Written(0),
                ArgSource::Arg(k) => {
                    ArgFrom::Written(u32::try_from(*k).unwrap_or(u32::MAX) + shift)
                }
                ArgSource::Default => ArgFrom::Default,
            })
            .collect();
        let mut type_args = self.type_list(type_args)?;
        let kind = match self.item_ref(r)? {
            ExprKind::Item(id) => ExprKind::Call {
                callee: Callee::Item(id),
                args: written,
                order,
                type_args,
            },
            ExprKind::Builtin(name) => {
                let pure = pure_builtins().get(&name).copied().unwrap_or(false);
                if pure {
                    ExprKind::Call {
                        callee: Callee::Builtin(name),
                        args: written,
                        order,
                        type_args,
                    }
                } else {
                    // A model built-in that decodes its reply gets its result type last
                    // (stage 12): the interpreter decodes and validates at it.
                    if crate::prompts::typed_result(&name) {
                        let Some(t) = self.type_at(span) else {
                            return internal("a typed model call without a type");
                        };
                        type_args.push(self.type_index(t)?);
                    }
                    ExprKind::Effect {
                        builtin: name,
                        args: written,
                        order,
                        type_args,
                    }
                }
            }
            _ => return internal("a call of something that is not a function"),
        };
        Ok(self.expr_of(kind, span))
    }

    pub(super) fn value_call(
        &mut self,
        span: Span,
        f: Expr,
        sources: &[ArgSource],
        receiver: Option<Expr>,
        args: &[Arg],
    ) -> Res_<Expr> {
        let has_receiver = receiver.is_some();
        let mut written: Vec<Expr> = Vec::with_capacity(args.len() + 1);
        if let Some(r) = receiver {
            written.push(r);
        }
        for a in args {
            written.push(self.expr(&a.value)?);
        }
        let shift = u32::from(has_receiver);
        let order = sources
            .iter()
            .map(|s| match s {
                ArgSource::Receiver => ArgFrom::Written(0),
                ArgSource::Arg(k) => {
                    ArgFrom::Written(u32::try_from(*k).unwrap_or(u32::MAX) + shift)
                }
                ArgSource::Default => ArgFrom::Default,
            })
            .collect();
        Ok(self.expr_of(
            ExprKind::Call {
                callee: Callee::Value(Box::new(f)),
                args: written,
                order,
                type_args: Vec::new(),
            },
            span,
        ))
    }

    pub(super) fn record_parts(&mut self, lit: &RecordLit) -> Res_<Vec<RecordPart>> {
        let mut parts = Vec::with_capacity(lit.fields.len());
        for f in &lit.fields {
            parts.push(match f {
                FieldInit::Field { name, value } => {
                    RecordPart::Field(name.name.clone(), self.expr(value)?)
                }
                FieldInit::Shorthand(id) => {
                    let kind = self.name(id.span, id.span)?;
                    RecordPart::Field(id.name.clone(), self.expr_of(kind, id.span))
                }
                FieldInit::Spread(x) => RecordPart::Spread(self.expr(x)?),
            });
        }
        Ok(parts)
    }

    pub(super) fn record_lit(&mut self, lit: &RecordLit, span: Span) -> Res_<Expr> {
        let coercion = self
            .table()
            .coercions
            .get(&Key::from(span))
            .or_else(|| self.table().coercions.get(&Key::from(lit.span)))
            .copied();
        match coercion {
            Some(Coercion::RecordToMap) => {
                let mut entries = Vec::with_capacity(lit.fields.len());
                for f in &lit.fields {
                    match f {
                        FieldInit::Field { name, value } => {
                            entries.push((name.name.clone(), self.expr(value)?));
                        }
                        FieldInit::Shorthand(id) => {
                            let kind = self.name(id.span, id.span)?;
                            entries.push((id.name.clone(), self.expr_of(kind, id.span)));
                        }
                        FieldInit::Spread(_) => return internal("a spread in a map literal"),
                    }
                }
                return Ok(self.expr_of(ExprKind::Map(entries), span));
            }
            Some(Coercion::ToolSet) => {
                let parts = self.record_parts(lit)?;
                let ty = self.synth_record(&parts);
                let inner = self.expr_of(ExprKind::Record { parts, ty }, span);
                return Ok(self.expr_of(ExprKind::ToolSet(Box::new(inner)), span));
            }
            _ => {}
        }
        let parts = self.record_parts(lit)?;
        let ty = match self.type_at(span).or_else(|| self.type_at(lit.span)) {
            Some(t) if matches!(self.checked.types.get(t), Ty::Record(_)) => self.type_index(t)?,
            _ => self.synth_record(&parts),
        };
        Ok(self.expr_of(ExprKind::Record { parts, ty }, span))
    }

    /// A record type with the written field names (for configuration records, whose type the
    /// tables do not hold): every field of type `Error`.
    pub(super) fn synth_record(&mut self, parts: &[RecordPart]) -> u32 {
        let err = self.intern_type(Type::Error);
        let mut fields: Vec<FieldType> = parts
            .iter()
            .filter_map(|p| match p {
                RecordPart::Field(n, _) => Some(FieldType {
                    name: n.clone(),
                    ty: err,
                    optional: false,
                    meta: String::new(),
                }),
                RecordPart::Spread(_) => None,
            })
            .collect();
        fields.sort_by(|a, b| a.name.cmp(&b.name));
        fields.dedup_by(|a, b| a.name == b.name);
        self.intern_type(Type::Record(fields))
    }
}
