//! Calls, records and variant literals.

use super::{Lowerer, Res_, internal, pure_builtins};
use crate::ir::{ArgFrom, Callee, Expr, ExprKind, FieldType, RecordPart, Type};
use ratio_check::{ArgSource, CallInfo, Coercion, ItemRef, Key, Res, Sugar, Ty, TypeId};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, FieldInit, RecordLit};

/// What the checker recorded about one call: where it is, its callee, its target and type
/// arguments, and where each parameter's argument comes from.
pub(super) struct CallSite<'a> {
    pub(super) span: Span,
    pub(super) callee: &'a ast::Expr,
    pub(super) target: Option<ItemRef>,
    pub(super) type_args: &'a [TypeId],
    pub(super) sources: &'a [ArgSource],
}

/// Which written argument fills each parameter; `shift` is 1 when a receiver comes first.
fn arg_order(sources: &[ArgSource], shift: u32) -> Vec<ArgFrom> {
    sources
        .iter()
        .map(|s| match s {
            ArgSource::Receiver => ArgFrom::Written(0),
            ArgSource::Arg(k) => ArgFrom::Written(u32::try_from(*k).unwrap_or(u32::MAX) + shift),
            ArgSource::Default => ArgFrom::Default,
        })
        .collect()
}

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
        let site = CallSite {
            span,
            callee,
            target,
            type_args: &type_args,
            sources: &sources,
        };
        // Optional receiver: `x?.f(a)` is `none` when `x` is.
        if let Some((object, true)) = receiver {
            let obj = self.expr(object)?;
            let slot = self.fresh_slot()?;
            let local = self.expr_of(ExprKind::Local(slot), object.span);
            let then = self.finish_call(&site, Some(local), args)?;
            return Ok(self.opt_chain(span, obj, slot, then));
        }
        // A function held in an optional record's field: `r?.f(a)`.
        if receiver.is_none()
            && site.target.is_none()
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
            let field = self.field_of(local, &name.name, callee.span);
            let then = self.value_call(span, field, &sources, None, args)?;
            return Ok(self.opt_chain(span, obj, slot, then));
        }
        let recv = match receiver {
            Some((object, _)) => Some(self.expr(object)?),
            None => None,
        };
        self.finish_call(&site, recv, args)
    }

    /// `object?.…` with `then` in the slot: `none` when the object is `none`.
    fn opt_chain(&mut self, span: Span, object: Expr, slot: u32, then: Expr) -> Expr {
        self.expr_of(
            ExprKind::OptChain {
                object: Box::new(object),
                slot,
                then: Box::new(then),
            },
            span,
        )
    }

    fn field_of(&mut self, object: Expr, name: &str, span: Span) -> Expr {
        self.expr_of(
            ExprKind::Field {
                object: Box::new(object),
                name: name.to_owned(),
            },
            span,
        )
    }

    /// The written arguments, the receiver first, and how far the argument sources shift.
    fn written_args(&mut self, receiver: Option<Expr>, args: &[Arg]) -> Res_<(Vec<Expr>, u32)> {
        let shift = u32::from(receiver.is_some());
        let mut written = Vec::with_capacity(args.len() + 1);
        written.extend(receiver);
        for a in args {
            written.push(self.expr(&a.value)?);
        }
        Ok((written, shift))
    }

    pub(super) fn finish_call(
        &mut self,
        site: &CallSite<'_>,
        receiver: Option<Expr>,
        args: &[Arg],
    ) -> Res_<Expr> {
        let Some(r) = site.target else {
            // A function value: the callee expression itself (for `r.f(a)`, the field).
            let f = match &site.callee.kind {
                ast::ExprKind::Member { object, name, .. }
                    if matches!(self.res(site.callee.span), Some(Res::Field(_))) =>
                {
                    let obj = self.expr(object)?;
                    self.field_of(obj, &name.name, site.callee.span)
                }
                _ => self.expr(site.callee)?,
            };
            return self.value_call(site.span, f, site.sources, receiver, args);
        };
        let (written, shift) = self.written_args(receiver, args)?;
        let order = arg_order(site.sources, shift);
        let type_args = self.type_list(site.type_args)?;
        let kind = match self.item_ref(r)? {
            ExprKind::Item(id) => ExprKind::Call {
                callee: Callee::Item(id),
                args: written,
                order,
                type_args,
            },
            ExprKind::Builtin(name) => {
                self.builtin_call(site.span, name, written, order, type_args)?
            }
            _ => return internal("a call of something that is not a function"),
        };
        Ok(self.expr_of(kind, site.span))
    }

    /// A call of the built-in `name`: pure ones are calls, the rest effects.
    fn builtin_call(
        &mut self,
        span: Span,
        name: String,
        args: Vec<Expr>,
        order: Vec<ArgFrom>,
        mut type_args: Vec<u32>,
    ) -> Res_<ExprKind> {
        if pure_builtins().get(&name).copied().unwrap_or(false) {
            return Ok(ExprKind::Call {
                callee: Callee::Builtin(name),
                args,
                order,
                type_args,
            });
        }
        // A model built-in that decodes its reply gets its result type last
        // (stage 12): the interpreter decodes and validates at it. Refinement
        // keeps the original schema first, followed by the checked projection.
        if crate::prompts::typed_result(&name) {
            let Some(t) = self.type_at(span) else {
                return internal("a typed model call without a type");
            };
            type_args.push(self.type_index(t)?);
        }
        let trusted_prompt_result = name == "model.examples"
            && self
                .type_at(span)
                .is_some_and(|ty| matches!(self.checked.types.get(ty), Ty::TrustedPrompt));
        Ok(ExprKind::Effect {
            builtin: name,
            args,
            order,
            type_args,
            trusted_prompt_result,
        })
    }

    fn value_call(
        &mut self,
        span: Span,
        f: Expr,
        sources: &[ArgSource],
        receiver: Option<Expr>,
        args: &[Arg],
    ) -> Res_<Expr> {
        let (written, shift) = self.written_args(receiver, args)?;
        Ok(self.expr_of(
            ExprKind::Call {
                callee: Callee::Value(Box::new(f)),
                args: written,
                order: arg_order(sources, shift),
                type_args: Vec::new(),
            },
            span,
        ))
    }

    pub(super) fn record_parts(&mut self, lit: &RecordLit) -> Res_<Vec<RecordPart>> {
        lit.fields
            .iter()
            .map(|f| {
                Ok(match f {
                    FieldInit::Field { name, value } => {
                        RecordPart::Field(name.name.clone(), self.expr(value)?)
                    }
                    FieldInit::Shorthand(id) => {
                        let kind = self.name(id.span, id.span)?;
                        RecordPart::Field(id.name.clone(), self.expr_of(kind, id.span))
                    }
                    FieldInit::Spread(x) => RecordPart::Spread(self.expr(x)?),
                })
            })
            .collect()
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
                let entries = lit
                    .fields
                    .iter()
                    .map(|f| match f {
                        FieldInit::Field { name, value } => {
                            Ok((name.name.clone(), self.expr(value)?))
                        }
                        FieldInit::Shorthand(id) => {
                            let kind = self.name(id.span, id.span)?;
                            Ok((id.name.clone(), self.expr_of(kind, id.span)))
                        }
                        FieldInit::Spread(_) => internal("a spread in a map literal"),
                    })
                    .collect::<Res_<Vec<_>>>()?;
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
    fn synth_record(&mut self, parts: &[RecordPart]) -> u32 {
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
