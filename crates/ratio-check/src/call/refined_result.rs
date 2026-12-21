//! The checked result of commitment-locked generation.

use std::collections::HashSet;

use crate::check::Checker;
use crate::diag::Code;
use crate::schema::snake_case;
use crate::types::{EnumDef, FieldMeta, Ty, TypeId, Types, field_index};

use super::refinement::{RefineKind, wire_label};

// The private begin wire supports up to this many serialized enum tags.
const MAX_CHOICES: usize = 64;

impl Checker<'_> {
    /// Validates the selected fields and replaces them with the prelude's nominal
    /// `Locked<F>`. Every other field keeps its labels and is mapped through `Untrusted`.
    pub(super) fn refined_result(
        &mut self,
        base: TypeId,
        selected: &[(String, RefineKind)],
    ) -> Result<TypeId, (Code, String)> {
        let base = self.types.resolve(base);
        let Ty::Record(fields) = self.types.get(base).clone() else {
            return Err(refinement_record_error());
        };
        if self.types.has_vars(base) || self.types.has_params(base) {
            return Err(refinement_record_error());
        }
        if self.types.holds_quote(base) {
            return Err((
                Code::QuoteNoEvidence,
                "refined generation cannot check a `Quote` against evidence".to_owned(),
            ));
        }
        if self.types.holds_computed(base) {
            return Err((
                Code::ComputedUnminted,
                "refined generation cannot mint a `Computed`".to_owned(),
            ));
        }
        if self.types.holds_locked(base) {
            return Err((
                Code::NotSchemaable,
                "a refined result type cannot already contain `Locked` fields".to_owned(),
            ));
        }
        let Some(locked) = self.prelude_enum("Locked") else {
            return Err((
                Code::NoSignature,
                "the prelude has no `Locked` type".to_owned(),
            ));
        };
        let mut projected = fields.to_vec();
        let mut metadata = self.types.field_meta(base).map(<[_]>::to_vec);
        for field in &mut projected {
            field.ty = self.types.untrusted(field.ty);
        }
        for (name, kind) in selected {
            let Some(index) = field_index(&fields, name) else {
                return Err((
                    Code::RecordFields,
                    format!("refinement field `{name}` is not a top-level field of the result"),
                ));
            };
            let field = &fields[index];
            if field.optional {
                return Err((
                    Code::RecordFields,
                    format!("refinement field `{name}` must be required"),
                ));
            }
            if self.types.secret_inside(field.ty) {
                return Err((
                    Code::Secret,
                    format!("refinement field `{name}` cannot hold a secret"),
                ));
            }
            check_shape(&self.types, field.ty, name, kind)?;
            projected[index].ty = self.types.enum_type(locked, vec![field.ty]);
            if let Some(meta) = &mut metadata {
                meta[index] = FieldMeta::default();
            }
        }
        let projected = self.types.record(projected);
        if let Some(meta) = metadata {
            self.types.set_field_meta(projected, meta);
        }
        Ok(projected)
    }
}

fn refinement_record_error() -> (Code, String) {
    (
        Code::TypeArguments,
        "refined generation needs one concrete record type argument".to_owned(),
    )
}

fn check_shape(
    types: &Types,
    ty: TypeId,
    name: &str,
    kind: &RefineKind,
) -> Result<(), (Code, String)> {
    let (valid, expected) = match kind {
        RefineKind::Decision => (
            match types.get(ty) {
                Ty::Int => true,
                Ty::Enum(id, _) => valid_decision_enum(types.enum_def(*id)),
                _ => false,
            },
            "an `Int` or a unit enum with 2 to 64 distinct snake_case tags of at most 128 bytes",
        ),
        RefineKind::Path | RefineKind::Identifier => (ty == TypeId::STR, "`Str`"),
    };
    if valid {
        Ok(())
    } else {
        Err((
            Code::Mismatch,
            format!("refinement field `{name}` must be {expected}"),
        ))
    }
}

fn valid_decision_enum(def: &EnumDef) -> bool {
    if !def.unit_only() || !(2..=MAX_CHOICES).contains(&def.variants.len()) {
        return false;
    }
    let mut tags = HashSet::new();
    def.variants.iter().all(|variant| {
        let tag = snake_case(&variant.name);
        wire_label(&tag) && !tag.bytes().any(|byte| byte.is_ascii_uppercase()) && tags.insert(tag)
    })
}
