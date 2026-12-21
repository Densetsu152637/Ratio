//! Lookups: fields, methods, module members and unit variants.

use ratio_syntax::Span;
use ratio_syntax::ast::Ident;

use crate::body::Body;
use crate::builtins::{self};
use crate::check::{Checker, ModRef};
use crate::diag::Code;
use crate::tables::Res;
use crate::types::{EnumId, Ty, TypeId};

impl Checker<'_> {
    /// The type a read of field `name` of a value of type `t` gives.
    pub(super) fn field_type(&mut self, t: TypeId, name: &str) -> Option<TypeId> {
        if matches!(self.types.get(t), Ty::Quote) {
            return self.types.quote_field(name);
        }
        if matches!(self.types.get(t), Ty::Verified) {
            return None;
        }
        if let Ty::Computed(inner) = *self.types.get(t) {
            return match name {
                "value" => Some(inner),
                "kind" => Some(self.known_type("FormalKind")),
                "object" => Some(TypeId::UNTRUSTED_STR),
                "by" => Some(self.known_type("Evaluator")),
                "used" => Some(self.types.list(TypeId::STR)),
                _ => None,
            };
        }
        let Ty::Record(fields) = self.types.get(t).clone() else {
            return None;
        };
        let f = &fields[crate::types::field_index(&fields, name)?];
        Some(if f.optional {
            self.types.option(f.ty)
        } else {
            f.ty
        })
    }

    pub(super) fn method_exists(&self, t: TypeId, name: &str) -> bool {
        builtins::method_module(&self.types, t).is_some_and(|m| match self.std_module(m) {
            ModRef::Std(s) => self.std[s].scope.contains_key(name),
            _ => false,
        })
    }

    pub(super) fn module_member(
        &mut self,
        b: &mut Body,
        m: ModRef,
        name: &Ident,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let origin = b.origin();
        match m {
            ModRef::Broken => TypeId::ERROR,
            ModRef::Missing(module) => {
                let full = format!("{module}.{}", name.name);
                self.no_signature(origin, span, &full)
            }
            ModRef::User(_) | ModRef::Std(_) => match self.member_item(m, &name.name) {
                // A module's `tool` where a `ToolName` is expected: that Ratio tool (R-HL/S1).
                Some(Ok(r))
                    if expected.map(|t| self.strip_option(t)) == Some(TypeId::TOOL_NAME)
                        && self.tool_ref_name(r).is_some() =>
                {
                    let tool = self.tool_ref_name(r).unwrap_or_default();
                    if !self.tool_offer_here(origin, &tool, span) {
                        return TypeId::ERROR;
                    }
                    self.dialect_tool(origin, &tool, span);
                    self.res(b, span, crate::tables::Res::Tool(tool));
                    TypeId::TOOL_NAME
                }
                Some(Ok(r)) => self.item_value(b, r, expected, span),
                Some(Err(r)) => {
                    self.private(origin, name, r);
                    TypeId::ERROR
                }
                None => {
                    let internal = match m {
                        ModRef::Std(s) => match (self.std[s].name, name.name.as_str()) {
                            ("maybe", "unwrap_or") => Some(
                                "`maybe.unwrap_or` is not a built-in but `x ?? d` (lazy in \
                                 `d`): write `x.unwrap_or(d)` or `maybe.unwrap_or(x, d)` with \
                                 positional arguments; it is not a value or a pipe stage",
                            ),
                            ("model", "prioritize_inline") => Some(
                                "`model.prioritize_inline` is not a built-in but what a \
                                 section's `priority` clause lowers to: write `context history \
                                 priority 3`, or call `model.prioritize`",
                            ),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(message) = internal {
                        self.report(origin, Code::InternalBuiltin, span, message.to_owned());
                        TypeId::ERROR
                    } else if let ModRef::Std(s) = m {
                        let full = format!("{}.{}", self.std[s].name, name.name);
                        self.no_signature(origin, span, &full)
                    } else {
                        self.report(
                            origin,
                            Code::NoMember,
                            name.span,
                            format!("the module defines no `{}`", name.name),
                        );
                        TypeId::ERROR
                    }
                }
            },
        }
    }

    pub(super) fn unit_variant(
        &mut self,
        b: &Body,
        enum_id: EnumId,
        name: &Ident,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let origin = b.origin();
        let def = self.types.enum_def(enum_id);
        let Some(index) = def.variant(&name.name) else {
            let shown = def.name.clone();
            self.report(
                origin,
                Code::UnknownVariant,
                name.span,
                format!("`{shown}` has no variant `{}`", name.name),
            );
            return TypeId::ERROR;
        };
        if def.variants[index].has_payload {
            self.report(
                origin,
                Code::UnknownVariant,
                span,
                format!(
                    "the variant `{}` has a payload; write `{} {{ … }}`",
                    name.name, name.name
                ),
            );
            return TypeId::ERROR;
        }
        self.res(b, span, Res::Variant(enum_id, index));
        let target = expected.map(|t| self.strip_option(t));
        let (ty, fresh) = self.enum_instance(enum_id, target);
        if let Some(want) = target {
            self.types.subtype_quiet(&mut self.memo, ty, want);
        }
        let ty = self.types.resolve(ty);
        if fresh {
            self.unbound_args(b, ty, span);
        }
        self.types.resolve(ty)
    }
}
