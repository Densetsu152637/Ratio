//! Lowering written types: paths, records, aliases and their arity.

use std::collections::HashSet;

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Ident, ItemKind, TypeKind};

use crate::builtins::{self, Primitive};
use crate::diag::Code;
use crate::tables::{ItemRef, Origin};
use crate::types::{Field, ParamId, TypeId};

use super::{Checker, ItemSig, Lazy, MAX_DEMAND_DEPTH, declared_name, item_name};

impl Checker<'_> {
    /// Lowers a written type in `origin`'s scope with the type parameters `params`.
    pub(crate) fn lower_type(
        &mut self,
        origin: Origin,
        params: &[(String, ParamId)],
        t: &ast::Type,
    ) -> TypeId {
        if !self.enter(origin, t.span) {
            return TypeId::ERROR;
        }
        let ty = self.lower_type_inner(origin, params, t);
        self.leave();
        self.check_limits(origin, t.span);
        ty
    }

    fn lower_type_inner(
        &mut self,
        origin: Origin,
        params: &[(String, ParamId)],
        t: &ast::Type,
    ) -> TypeId {
        match &t.kind {
            TypeKind::Error => TypeId::ERROR,
            TypeKind::Named { path, args } => {
                let args: Vec<TypeId> = args
                    .iter()
                    .map(|a| self.lower_type(origin, params, a))
                    .collect();
                self.named_type(origin, params, path, args, t.span)
            }
            TypeKind::List(inner) => {
                let inner = self.lower_type(origin, params, inner);
                self.types.list(inner)
            }
            TypeKind::Record(fields) => self.lower_record(origin, params, fields, t.span),
            TypeKind::Tuple(items) => {
                if items.len() > 8 {
                    self.report(
                        origin,
                        Code::TupleArity,
                        t.span,
                        format!("a tuple has at most 8 elements, this one {}", items.len()),
                    );
                    return TypeId::ERROR;
                }
                let items = items
                    .iter()
                    .map(|a| self.lower_type(origin, params, a))
                    .collect();
                self.types.tuple(items)
            }
            TypeKind::Fn { params: ps, ret } | TypeKind::Harness { params: ps, ret } => {
                let ps = ps
                    .iter()
                    .map(|a| self.lower_type(origin, params, a))
                    .collect();
                let ret = self.lower_type(origin, params, ret);
                if matches!(t.kind, TypeKind::Fn { .. }) {
                    self.types.function(ps, ret)
                } else {
                    self.types.harness(ps, ret)
                }
            }
            TypeKind::Option(inner) => {
                let inner = self.lower_type(origin, params, inner);
                self.types.option(inner)
            }
        }
    }

    pub(crate) fn lower_record(
        &mut self,
        origin: Origin,
        params: &[(String, ParamId)],
        fields: &[ast::FieldType],
        span: Span,
    ) -> TypeId {
        let mut out: Vec<Field> = Vec::with_capacity(fields.len());
        let mut metas: Vec<(Box<str>, crate::types::FieldMeta)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for f in fields {
            let ty = self.lower_type(origin, params, &f.ty);
            if !seen.insert(&f.name.name) {
                self.report(
                    origin,
                    Code::Duplicate,
                    f.name.span,
                    format!("the field `{}` is declared twice", f.name.name),
                );
                continue;
            }
            let meta = self.field_meta(origin, f, ty);
            let name = declared_name(origin, &f.name.name);
            metas.push((name.into(), meta));
            out.push(Field {
                name: name.into(),
                ty,
                optional: f.optional,
            });
        }
        let ty = self.types.record(out);
        if metas.iter().any(|(_, m)| !m.is_empty()) {
            metas.sort_by(|a, b| a.0.cmp(&b.0));
            self.types
                .set_field_meta(ty, metas.into_iter().map(|(_, m)| m).collect());
        }
        self.check_limits(origin, span);
        ty
    }

    fn named_type(
        &mut self,
        origin: Origin,
        params: &[(String, ParamId)],
        path: &[Ident],
        args: Vec<TypeId>,
        span: Span,
    ) -> TypeId {
        let Some(first) = path.first() else {
            return TypeId::ERROR;
        };
        if path.len() > 1 {
            let found = self
                .module_of(origin, &first.name)
                .and_then(|m| self.member_item(m, &path[1].name));
            return match (found, path.len()) {
                (Some(Ok(r)), 2) if self.is_type_item(r) => self.item_type(origin, r, args, span),
                (Some(Err(r)), 2) if self.is_type_item(r) => {
                    self.private(origin, &path[1], r);
                    TypeId::ERROR
                }
                _ => self.unknown_type(origin, path, span),
            };
        }
        let name = first.name.as_str();
        if let Some((_, p)) = params.iter().rev().find(|(n, _)| n == name) {
            if !args.is_empty() {
                self.report(
                    origin,
                    Code::TypeArity,
                    span,
                    format!("the type parameter `{name}` takes no type arguments"),
                );
            }
            return self.types.param(*p);
        }
        match self.scope_item(origin, name) {
            Some(Ok(r)) if self.is_type_item(r) => return self.item_type(origin, r, args, span),
            Some(Ok(_)) => {
                self.report(
                    origin,
                    Code::UnknownType,
                    span,
                    format!("`{name}` is not a type"),
                );
                return TypeId::ERROR;
            }
            Some(Err(())) => return TypeId::ERROR,
            None => {}
        }
        if let Some(prim) = builtins::primitive(name) {
            return self.primitive_type(origin, prim, name, &args, span);
        }
        if let Some(&index) = self.std[0].scope.get(name) {
            let r = ItemRef {
                origin: Origin::Std(0),
                index,
            };
            return self.item_type(origin, r, args, span);
        }
        self.unknown_type(origin, path, span)
    }

    #[cfg(feature = "r6-token-pilot")]
    fn pilot_checked_type(&mut self, origin: Origin, args: TypeId, span: Span) -> TypeId {
        use crate::types::{Handle, Ty};

        let handle = match self.types.get(args) {
            Ty::Tuple(items) => match items.as_ref() {
                [TypeId::UNTRUSTED_STR, TypeId::UNTRUSTED_STR] => Handle::CheckedWrite,
                [
                    TypeId::UNTRUSTED_STR,
                    TypeId::UNTRUSTED_STR,
                    TypeId::UNTRUSTED_STR,
                ] => Handle::CheckedEdit,
                _ => return self.invalid_pilot_args(origin, span),
            },
            _ => return self.invalid_pilot_args(origin, span),
        };
        self.types.handle(handle)
    }

    #[cfg(feature = "r6-token-pilot")]
    fn invalid_pilot_args(&mut self, origin: Origin, span: Span) -> TypeId {
        self.report(
            origin,
            Code::TypeArguments,
            span,
            "`Checked` needs the pilot's write or edit argument tuple".to_owned(),
        );
        TypeId::ERROR
    }

    fn unknown_type(&mut self, origin: Origin, path: &[Ident], span: Span) -> TypeId {
        let name: Vec<&str> = path.iter().map(|i| i.name.as_str()).collect();
        self.report(
            origin,
            Code::UnknownType,
            span,
            format!("no type named `{}`", name.join(".")),
        );
        TypeId::ERROR
    }

    pub(crate) fn private(&mut self, origin: Origin, name: &Ident, _r: ItemRef) {
        self.report(
            origin,
            Code::Private,
            name.span,
            format!("`{}` is not `pub` in its module", name.name),
        );
    }

    fn primitive_type(
        &mut self,
        origin: Origin,
        prim: Primitive,
        name: &str,
        args: &[TypeId],
        span: Span,
    ) -> TypeId {
        if args.len() != prim.arity() {
            self.report(
                origin,
                Code::TypeArity,
                span,
                format!(
                    "`{name}` takes {} type argument{}, not {}",
                    prim.arity(),
                    if prim.arity() == 1 { "" } else { "s" },
                    args.len()
                ),
            );
            return TypeId::ERROR;
        }
        match prim {
            #[cfg(feature = "r6-token-pilot")]
            Primitive::Checked => self.pilot_checked_type(origin, args[0], span),
            Primitive::Plain(t) => t,
            Primitive::Handle(h) => self.types.handle(h),
            Primitive::Untrusted => self.types.untrusted(args[0]),
            Primitive::Secret => self.types.secret(args[0]),
            Primitive::Task => self.types.task(args[0]),
            Primitive::Computed => {
                if !self.computed_result_fits(args[0]) {
                    let shown = self.types.display(args[0]);
                    self.report(
                        origin,
                        Code::TypeArguments,
                        span,
                        format!(
                            "`Computed<{shown}>`: an evaluator produces an `Int`, `Float`, `Bool`, `Sat` or `[Span]`"
                        ),
                    );
                    return TypeId::ERROR;
                }
                self.types.computed(args[0])
            }
            Primitive::Map => {
                if !self.types.is_map_key(args[0]) {
                    let shown = self.types.display(args[0]);
                    self.report(
                        origin,
                        Code::MapKey,
                        span,
                        format!(
                            "`{shown}` cannot be a map key (keys are `Str`, `Untrusted<Str>`, \
                             `Int`, `Bool` or a unit-only enum)"
                        ),
                    );
                    return TypeId::ERROR;
                }
                self.types.map(args[0], args[1])
            }
        }
    }

    pub(crate) fn is_type_item(&self, r: ItemRef) -> bool {
        matches!(self.item(r).kind, ItemKind::Type(_) | ItemKind::Enum(_))
    }

    /// The type an alias or enum item names, applied to `args`.
    pub(crate) fn item_type(
        &mut self,
        origin: Origin,
        r: ItemRef,
        args: Vec<TypeId>,
        span: Span,
    ) -> TypeId {
        let (params, body) = match self.sig(r).clone() {
            ItemSig::Enum(id) => {
                let n = self.types.enum_def(id).params.len();
                if n != args.len() {
                    self.arity(origin, r, n, args.len(), span);
                    return TypeId::ERROR;
                }
                return self.types.enum_type(id, args);
            }
            ItemSig::Alias { params, body } => (params, body),
            _ => return TypeId::ERROR,
        };
        if params.len() != args.len() {
            self.arity(origin, r, params.len(), args.len(), span);
            return TypeId::ERROR;
        }
        let body = match body {
            Lazy::Done(t) => t,
            Lazy::Busy => {
                let name = item_name(&self.item(r).kind).map_or("", |i| i.name.as_str());
                self.report(
                    origin,
                    Code::RecursiveAlias,
                    span,
                    format!("the type alias `{name}` refers to itself"),
                );
                self.set_sig(
                    r,
                    ItemSig::Alias {
                        params: params.clone(),
                        body: Lazy::Done(TypeId::ERROR),
                    },
                );
                return TypeId::ERROR;
            }
            Lazy::Todo => self.lower_alias(r, &params, span, origin),
        };
        let pairs: Vec<(ParamId, TypeId)> = params.into_iter().zip(args).collect();
        let ty = self.types.substitute(body, &pairs);
        self.check_limits(origin, span);
        ty
    }

    fn lower_alias(&mut self, r: ItemRef, params: &[ParamId], span: Span, at: Origin) -> TypeId {
        let ItemKind::Type(decl) = &self.item(r).kind else {
            return TypeId::ERROR;
        };
        if self.demand_depth >= MAX_DEMAND_DEPTH {
            self.report(
                at,
                Code::TooComplex,
                span,
                format!("type aliases are nested deeper than {MAX_DEMAND_DEPTH}"),
            );
            return TypeId::ERROR;
        }
        self.set_sig(
            r,
            ItemSig::Alias {
                params: params.to_vec(),
                body: Lazy::Busy,
            },
        );
        let named: Vec<(String, ParamId)> = decl
            .params
            .iter()
            .map(|p| p.name.clone())
            .zip(params.iter().copied())
            .collect();
        self.demand_depth += 1;
        let body = self.lower_type(r.origin, &named, &decl.ty);
        self.demand_depth -= 1;
        // A cycle found inside sets the alias to an error already.
        if let ItemSig::Alias {
            body: Lazy::Done(done),
            ..
        } = self.sig(r)
        {
            return *done;
        }
        self.set_sig(
            r,
            ItemSig::Alias {
                params: params.to_vec(),
                body: Lazy::Done(body),
            },
        );
        if let Origin::Module(m) = r.origin {
            self.tables[m.0].items[r.index] = Some(body);
        }
        body
    }

    fn arity(&mut self, origin: Origin, r: ItemRef, want: usize, got: usize, span: Span) {
        let name = item_name(&self.item(r).kind).map_or("", |i| i.name.as_str());
        self.report(
            origin,
            Code::TypeArity,
            span,
            format!("`{name}` takes {want} type argument(s), not {got}"),
        );
    }

    /// Lowers every alias, so each is checked even when unused.
    pub(crate) fn lower_aliases(&mut self) {
        for origin in self.origins() {
            for (index, _) in self.items(origin).iter().enumerate() {
                let r = ItemRef { origin, index };
                if let ItemSig::Alias {
                    params,
                    body: Lazy::Todo,
                } = self.sig(r).clone()
                {
                    let span = self.item(r).span;
                    self.lower_alias(r, &params, span, origin);
                }
            }
        }
    }
}
