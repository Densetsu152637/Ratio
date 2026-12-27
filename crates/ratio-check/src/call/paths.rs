//! Module and type paths, variant resolution and member access.

use std::collections::HashMap;

use ratio_names::prelude::{self};
use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, Ident};

use crate::body::Body;
use crate::check::{Checker, ItemSig, ModRef};
use crate::diag::Code;
use crate::tables::{ItemRef, Origin, Res};
use crate::types::{EnumId, Ty, TypeId};

impl Checker<'_> {
    /// The module `e` names, when it is a module path (`list`, `critics`, `data.text`) and not
    /// shadowed by a local.
    pub(crate) fn module_path(&self, b: &Body, e: &Expr) -> Option<ModRef> {
        match &e.kind {
            ExprKind::Name(id) if b.local(&id.name).is_none() => {
                self.module_of(b.origin(), &id.name)
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => match &object.kind {
                ExprKind::Name(data)
                    if data.name == "data"
                        && b.local("data").is_none()
                        && self.module_of(b.origin(), "data").is_some() =>
                {
                    let sub = prelude::MODULES.iter().find(|m| **m == name.name)?;
                    Some(self.std_module(sub))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The enum a type path in expression position names (`Effort`, `critics.Verdict`).
    pub(crate) fn type_path(&mut self, b: &Body, e: &Expr) -> Option<EnumId> {
        let mut idents: Vec<&Ident> = Vec::new();
        let mut at = e;
        loop {
            match &at.kind {
                ExprKind::Name(id) => {
                    idents.push(id);
                    break;
                }
                ExprKind::Member {
                    object,
                    name,
                    optional: false,
                } => {
                    idents.push(name);
                    at = object;
                }
                _ => return None,
            }
        }
        idents.reverse();
        if b.local(&idents[0].name).is_some() {
            return None;
        }
        let owned: Vec<Ident> = idents.into_iter().cloned().collect();
        self.type_path_idents(b, &owned)
    }

    /// The enum a written type path names, if it names one.
    pub(crate) fn type_path_idents(&mut self, b: &Body, idents: &[Ident]) -> Option<EnumId> {
        let origin = b.origin();
        let r = match idents {
            [one] => match self.scope_item(origin, &one.name) {
                Some(Ok(r)) => r,
                Some(Err(())) => return None,
                None => ItemRef {
                    origin: Origin::Std(0),
                    index: *self.std[0].scope.get(&one.name)?,
                },
            },
            [module, item] => {
                let m = self.module_of(origin, &module.name)?;
                self.member_item(m, &item.name)?.ok()?
            }
            _ => return None,
        };
        match self.sig(r).clone() {
            ItemSig::Enum(id) => Some(id),
            ItemSig::Alias { params, .. } if params.is_empty() => {
                let span = self.item(r).span;
                let t = self.item_type(origin, r, Vec::new(), span);
                match self.types.get(t) {
                    Ty::Enum(id, _) => Some(*id),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The variant a variant literal's path names: qualified, or bare (the expected enum's,
    /// else the one enum in scope that has it).
    pub(crate) fn resolve_variant(
        &mut self,
        b: &Body,
        path: &[Ident],
        target: Option<TypeId>,
        span: Span,
    ) -> Option<(EnumId, usize)> {
        let origin = b.origin();
        let last = path.last()?;
        if path.len() > 1 {
            let Some(id) = self.type_path_idents(b, &path[..path.len() - 1]) else {
                let names: Vec<&str> = path[..path.len() - 1]
                    .iter()
                    .map(|i| i.name.as_str())
                    .collect();
                self.report(
                    origin,
                    Code::UnknownVariant,
                    span,
                    format!("`{}` is not an enum", names.join(".")),
                );
                return None;
            };
            if let Some(index) = self.types.enum_def(id).variant(&last.name) {
                return Some((id, index));
            }
            let name = self.types.enum_def(id).name.clone();
            self.report(
                origin,
                Code::UnknownVariant,
                last.span,
                format!("`{name}` has no variant `{}`", last.name),
            );
            return None;
        }
        if let Some(t) = target
            && let Some(id) = self.types.as_enum(t)
            && let Some(index) = self.types.enum_def(id).variant(&last.name)
        {
            return Some((id, index));
        }
        for scope in [origin, Origin::Std(0)] {
            let found = self.variants_named(scope, &last.name);
            match found.as_slice() {
                [] => {}
                [one] => {
                    let index = self.types.enum_def(*one).variant(&last.name)?;
                    return Some((*one, index));
                }
                many => {
                    let names: Vec<String> = many
                        .iter()
                        .map(|id| self.types.enum_def(*id).name.clone())
                        .collect();
                    let names: Vec<&str> = names.iter().map(String::as_str).collect();
                    self.report(
                        origin,
                        Code::AmbiguousVariant,
                        last.span,
                        format!(
                            "the variant `{}` is in several enums ({}); qualify it",
                            last.name,
                            crate::pattern::quote(&names)
                        ),
                    );
                    return None;
                }
            }
        }
        self.report(
            origin,
            Code::UnknownVariant,
            last.span,
            format!("no enum in scope has a variant `{}`", last.name),
        );
        None
    }

    /// The enums visible at the top level of `origin` that have a variant `name`.
    fn variants_named(&mut self, origin: Origin, name: &str) -> Vec<EnumId> {
        if !self.variant_index.contains_key(&origin) {
            let mut index: HashMap<String, Vec<EnumId>> = HashMap::new();
            let refs: Vec<ItemRef> = match origin {
                Origin::Module(m) => self
                    .module(m)
                    .scope
                    .iter()
                    .filter_map(|(n, _, _)| self.scope_item(origin, n).and_then(Result::ok))
                    .collect(),
                Origin::Std(s) => self.std[s]
                    .scope
                    .iter()
                    // Reserve refinement variants for qualified or contextual lookup. Adding
                    // them to this fallback would make legacy bare variants such as Path ambiguous.
                    .filter(|(name, _)| {
                        s != 0 || !matches!(name.as_str(), "RefineTarget" | "Locked")
                    })
                    .map(|(_, &index)| ItemRef { origin, index })
                    .collect(),
            };
            for r in refs {
                if let ItemSig::Enum(id) = self.sig(r) {
                    for v in &self.types.enum_def(*id).variants {
                        let ids = index.entry(v.name.clone()).or_default();
                        if !ids.contains(id) {
                            ids.push(*id);
                        }
                    }
                }
            }
            for ids in index.values_mut() {
                ids.sort_unstable();
            }
            self.variant_index.insert(origin, index);
        }
        self.variant_index[&origin]
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    pub(crate) fn member(
        &mut self,
        b: &mut Body,
        e: &Expr,
        object: &Expr,
        name: &Ident,
        optional: bool,
        expected: Option<TypeId>,
    ) -> TypeId {
        let origin = b.origin();
        if !optional && let Some(m) = self.module_path(b, object) {
            if let Some(o) = m.origin() {
                self.res(b, object.span, Res::Module(o));
            }
            return self.module_member(b, m, name, expected, e.span);
        }
        if !optional && let Some(enum_id) = self.type_path(b, object) {
            return self.unit_variant(b, enum_id, name, expected, e.span);
        }
        let t = self.expr(b, object, None);
        let t = self.types.resolve(t);
        let base = if optional {
            self.optional_base(b, t, object.span)
        } else {
            t
        };
        let field = self.field_type(base, &name.name);
        let ty = match field {
            Some(f) => {
                self.res(b, e.span, Res::Field(name.name.clone()));
                f
            }
            None if base == TypeId::ERROR => TypeId::ERROR,
            None => {
                let shown = self.types.display(base);
                let hint = if self.method_exists(base, &name.name) {
                    format!("; `{}` is a method, call it", name.name)
                } else {
                    String::new()
                };
                self.report(
                    origin,
                    Code::NoMember,
                    name.span,
                    format!("`{shown}` has no field `{}`{hint}", name.name),
                );
                TypeId::ERROR
            }
        };
        if optional { self.types.option(ty) } else { ty }
    }

    /// The value inside an option for `?.`.
    pub(super) fn optional_base(&mut self, b: &Body, t: TypeId, span: Span) -> TypeId {
        match self.types.get(t) {
            Ty::Option(inner) => *inner,
            Ty::Error => TypeId::ERROR,
            _ => {
                let shown = self.types.display(t);
                let hint = if self.chain_kind_of(t) == Some(crate::body::ChainKind::Result) {
                    "; for the `Ok` value of a `Result`, write `(r?).f` (`?.` is optional chaining)"
                } else {
                    ""
                };
                self.report(
                    b.origin(),
                    Code::Operator,
                    span,
                    format!("`?.` needs an option on its left, not `{shown}`{hint}"),
                );
                TypeId::ERROR
            }
        }
    }
}
