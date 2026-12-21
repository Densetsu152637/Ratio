//! Schema and value projection for commitment-locked generation.

use std::collections::BTreeSet;
use std::sync::Arc;

use ratio_ir::{FieldType, Type};

use crate::commitments::refinement::{Answer, Atom, FieldSpec, Locked, Shape};
use crate::commitments::target_key;
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::Ctx;
use crate::model::util;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Fault, Layout, Repr, Value};

#[cfg(test)]
mod tests;

/// Binds each literal selector to its concrete field shape and canonical key.
pub(super) fn fields(c: &Ctx) -> Result<Vec<FieldSpec>, RtError> {
    let base = record_type(c, 0)?;
    let selectors = c
        .args
        .get(2)
        .and_then(Option::as_ref)
        .ok_or_else(|| invalid(c, "refine must be a map of selectors"))?;
    let Repr::Map(map) = &selectors.repr else {
        return Err(invalid(c, "refine must be a map of selectors"));
    };
    FieldSpec::check_count(map.len()).map_err(|error| invalid(c, &error))?;
    let entries = selectors
        .entries()
        .ok_or_else(|| invalid(c, "refine must be a map of selectors"))?;
    let mut fields = Vec::with_capacity(entries.len());
    for (name, selector) in entries {
        if !(name.quick() | selector.quick()).is_empty() {
            return Err(invalid(c, "refine selectors cannot carry secrecy labels"));
        }
        let name = name
            .as_text()
            .ok_or_else(|| invalid(c, "a refine field name must be text"))?;
        FieldSpec::check_name(name).map_err(|error| invalid(c, &error))?;
        let field = base
            .iter()
            .find(|field| field.name == name && !field.optional)
            .ok_or_else(|| invalid(c, "refine must select a required record field"))?;
        fields.push(field_spec(c, field, &selector)?);
    }
    fields.sort_unstable_by(|a, b| a.field.cmp(&b.field));
    FieldSpec::check_order_and_unique_keys(&fields).map_err(|error| invalid(c, &error))?;
    check_projection(c, base, &fields)?;
    Ok(fields)
}

/// Writes the closed schema for the free fields and returns its derivation work.
pub(super) fn free(c: &Ctx, fields: &[FieldSpec]) -> Result<Option<(String, u64)>, RtError> {
    let free = free_fields(c, fields)?;
    if free.is_empty() {
        return Ok(None);
    }
    let (schema, work) = crate::schema::record_schema(&c.p, &free);
    schema
        .map(|schema| Some((schema, work)))
        .map_err(|fault| util::fault(c, fault, Labels::NONE))
}

/// Checks free reply keys and decodes values in the ordinary record decoder.
pub(super) fn decode_free(
    cx: &mut Cx<'_>,
    c: &Ctx,
    fields: &[FieldSpec],
    j: &Value,
) -> Result<Value, Vec<String>> {
    let free = free_fields(c, fields)
        .map_err(|_| vec!["/: refined generation has no base record".to_owned()])?;
    crate::json::decode_record_fields(cx.p, cx.heap, j, &free)
        .map_err(|_| vec!["/: the free reply could not be decoded".to_owned()])?
}

/// Builds the checked result in its projected layout, preserving each field's labels.
pub(super) fn assemble(
    cx: &mut Cx<'_>,
    c: &Ctx,
    free: Option<&Value>,
    answer: &Answer,
    locked_labels: Labels,
) -> Result<Value, RtError> {
    let projected = record_type(c, 1)?;
    let mut items = Vec::with_capacity(projected.len());
    let mut locked_count = 0;
    for field in projected {
        let value = if let Some(base) = locked_inner(&c.p, field.ty) {
            locked_count += 1;
            let locked = answer.get(&field.name).ok_or_else(|| {
                util::invalid(c, "the locked reply is missing a field", locked_labels)
            })?;
            locked_value(cx, c, base, locked, locked_labels)?
        } else {
            free.and_then(|v| v.field(&field.name))
                .ok_or_else(|| invalid(c, "the decoded free reply is missing a field"))?
        };
        items.push(value);
    }
    if locked_count != answer.len() {
        return Err(util::invalid(
            c,
            "the locked reply has an unexpected field",
            locked_labels,
        ));
    }
    let layout = Arc::new(Layout {
        names: projected
            .iter()
            .map(|field| Arc::from(field.name.as_str()))
            .collect(),
    });
    let labels = locked_labels | free.map_or(Labels::NONE, Value::quick);
    Value::new_record(cx.heap, layout, items).map_err(|fault| cx.fault(fault, labels))
}

fn record_type(c: &Ctx, arg: usize) -> Result<&[FieldType], RtError> {
    match c
        .type_args
        .get(arg)
        .and_then(|ty| c.p.types.get(*ty as usize))
    {
        Some(Type::Record(fields)) => Ok(fields),
        _ => Err(invalid(
            c,
            "refined generation requires a checked record type",
        )),
    }
}

fn free_fields(c: &Ctx, fields: &[FieldSpec]) -> Result<Vec<FieldType>, RtError> {
    Ok(record_type(c, 0)?
        .iter()
        .filter(|field| !fields.iter().any(|spec| spec.field == field.name))
        .cloned()
        .collect())
}

fn field_spec(c: &Ctx, field: &FieldType, selector: &Value) -> Result<FieldSpec, RtError> {
    let (variant, payload) = prelude_payload(&c.p, "RefineTarget", selector)
        .ok_or_else(|| invalid(c, "refine requires a prelude RefineTarget"))?;
    let target = payload
        .field("target")
        .ok_or_else(|| invalid(c, "a refine selector needs a key target"))?;
    if !matches!(
        prelude_payload(&c.p, "KeyTarget", &target),
        Some(("Key", _))
    ) {
        return Err(invalid(c, "a refine selector requires KeyTarget.Key"));
    }
    let key = target_key(&c.p, &target).map_err(|message| invalid(c, &message))?;
    FieldSpec::check_key(&key).map_err(|error| invalid(c, &error))?;
    let shape = field_shape(&c.p, variant, field.ty).map_err(|error| invalid(c, &error))?;
    Ok(FieldSpec {
        field: field.name.clone(),
        key,
        shape,
    })
}

fn prelude_payload<'a>(
    p: &'a Prepared,
    enum_name: &str,
    v: &'a Value,
) -> Option<(&'a str, &'a Value)> {
    let Repr::VariantP(d) = &v.repr else {
        return None;
    };
    if p.rt.prelude_enums.get(enum_name) != Some(&d.enum_) {
        return None;
    }
    let variant = p.enums.get(d.enum_ as usize)?.variants.get(d.index as usize)?;
    Some((&variant.name, &d.payload))
}

fn field_shape(p: &Prepared, variant: &str, ty: u32) -> Result<Shape, String> {
    const MISMATCH: &str = "a refinement selector does not match its field type";
    match (variant, p.types.get(ty as usize)) {
        ("Decision", Some(Type::Int)) => Ok(Shape::Integer),
        ("Decision", Some(Type::Enum(e, _))) => {
            let en = p
                .enums
                .get(*e as usize)
                .filter(|en| en.unit_only)
                .ok_or(MISMATCH)?;
            FieldSpec::check_choice_tags(en.variants.iter().map(|v| v.json.as_ref()))?;
            Ok(Shape::Choice(
                en.variants.iter().map(|v| v.json.to_string()).collect(),
            ))
        }
        ("Identifier", Some(Type::Str)) => Ok(Shape::Identifier),
        ("Path", Some(Type::Str)) => Ok(Shape::Path),
        _ => Err(MISMATCH.into()),
    }
}

fn check_projection(c: &Ctx, base: &[FieldType], fields: &[FieldSpec]) -> Result<(), RtError> {
    let projected = record_type(c, 1)?;
    let mut free = Vec::new();
    let matches = pair_fields(base, projected, |from, to| {
        if fields
            .binary_search_by(|spec| spec.field.cmp(&from.name))
            .is_ok()
        {
            return locked_inner(&c.p, to.ty) == Some(from.ty);
        }
        free.push((from.ty, to.ty));
        true
    });
    if !matches || !check_free_types(&c.p, free) {
        return Err(invalid(
            c,
            "the refinement result type does not match its base record",
        ));
    }
    Ok(())
}

fn pair_fields(
    base: &[FieldType],
    projected: &[FieldType],
    mut pair: impl FnMut(&FieldType, &FieldType) -> bool,
) -> bool {
    base.len() == projected.len()
        && base
            .iter()
            .zip(projected)
            .all(|(a, b)| a.name == b.name && a.optional == b.optional && pair(a, b))
}

fn check_free_types(p: &Prepared, mut pending: Vec<(u32, u32)>) -> bool {
    let mut seen = BTreeSet::new();
    while let Some((base, projected)) = pending.pop() {
        if seen.insert((base, projected)) && !free_type_matches(p, base, projected, &mut pending) {
            return false;
        }
    }
    true
}

// Mirrors the checker's deep Untrusted mapping without rebuilding the prepared types.
fn free_type_matches(
    p: &Prepared,
    base: u32,
    projected: u32,
    pending: &mut Vec<(u32, u32)>,
) -> bool {
    let (Some(from), Some(to)) = (
        p.types.get(base as usize),
        p.types.get(projected as usize),
    ) else {
        return false;
    };
    match (from, to) {
        (Type::Str | Type::UserText | Type::Brief | Type::UntrustedStr, _) => {
            matches!(to, Type::UntrustedStr)
        }
        (Type::TrustedPrompt, _) => matches!(to, Type::Prompt),
        (Type::List(a), Type::List(b))
        | (Type::Option(a), Type::Option(b))
        | (Type::Secret(a), Type::Secret(b)) => {
            pending.push((*a, *b));
            true
        }
        (Type::Map(ak, av), Type::Map(bk, bv)) => {
            pending.extend([(*ak, *bk), (*av, *bv)]);
            true
        }
        (Type::Tuple(a), Type::Tuple(b)) if a.len() == b.len() => {
            pending.extend(a.iter().copied().zip(b.iter().copied()));
            true
        }
        (Type::Record(a), Type::Record(b)) => pair_fields(a, b, |a, b| {
            pending.push((a.ty, b.ty));
            true
        }),
        (Type::Enum(e, _), _) => p.enums.get(*e as usize).is_some_and(|en| {
            if en.unit_only {
                from == to
            } else {
                matches!(to, Type::Untrusted(original) if *original == base)
            }
        }),
        (Type::Param(_) | Type::Error, _) => false,
        _ => from == to,
    }
}

fn locked_inner(p: &Prepared, ty: u32) -> Option<u32> {
    let Type::Enum(e, args) = p.types.get(ty as usize)? else {
        return None;
    };
    let [inner] = args.as_slice() else {
        return None;
    };
    (p.rt.prelude_enums.get("Locked") == Some(e)).then_some(*inner)
}

fn locked_value(
    cx: &Cx<'_>,
    c: &Ctx,
    ty: u32,
    locked: &Locked,
    labels: Labels,
) -> Result<Value, RtError> {
    let (variant, items) = match locked {
        Locked::Kept(atom) => ("Kept", vec![atom_value(cx, c, ty, atom, Labels::NONE)?]),
        Locked::Superseded { value, basis } => {
            let value = atom_value(cx, c, ty, &value.0, labels)?;
            let items = basis
                .0
                .iter()
                .map(|id| Value::new_text(cx.heap, id.clone()))
                .collect::<Result<_, _>>()
                .map_err(|fault| cx.fault(fault, labels))?;
            let basis = List::from_vec(cx.heap, items)
                .map(Value::new_list)
                .map_err(|fault| cx.fault(fault, labels))?
                .with_labels(labels);
            ("Superseded", vec![basis, value])
        }
    };
    // The chosen variant depends on the model, even when the atom came from the snapshot.
    util::with_payload(cx.p, cx.heap, "Locked", variant, items)
        .map(|v| v.with_labels(labels))
        .map_err(|fault| cx.fault(fault, labels))
}

fn atom_value(
    cx: &Cx<'_>,
    c: &Ctx,
    ty: u32,
    atom: &Atom,
    labels: Labels,
) -> Result<Value, RtError> {
    let value = match (cx.p.types.get(ty as usize), atom) {
        (Some(Type::Int), Atom::Integer(value)) => Ok(Value::int(*value)),
        (Some(Type::Str), Atom::Text(value)) => Value::new_text(cx.heap, value.clone()),
        (Some(Type::Enum(e, _)), Atom::Text(value)) => choice_value(cx, *e, value),
        _ => return Err(util::invalid(c, "the lock has the wrong atom type", labels)),
    };
    value
        .map(|v| v.with_labels(labels))
        .map_err(|fault| cx.fault(fault, labels))
}

fn choice_value(cx: &Cx<'_>, e: u32, choice: &str) -> Result<Value, Fault> {
    let index = cx
        .p
        .enums
        .get(e as usize)
        .filter(|en| en.unit_only)
        .and_then(|en| en.variants.iter().position(|v| &*v.json == choice))
        .and_then(|i| u32::try_from(i).ok())
        .ok_or_else(|| Fault::Invalid("the lock has an unknown enum choice".to_owned()))?;
    Value::new_variant(cx.heap, e, index, cx.p.variant_weight(e, index), None)
}

fn invalid(c: &Ctx, message: &str) -> RtError {
    util::invalid(c, message, util::args_labels(&c.args))
}
