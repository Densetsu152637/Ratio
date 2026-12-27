//! Canonical values for the two private refinement operations.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::commitments::{CommitmentCaps, TargetKind, derive_key};
use crate::host::{OpFamily, Operation};
use crate::value::{Fault, Repr, Value};

use super::{
    Answer, Atom, Locked, MAX_CHOICE_BYTES, MAX_CHOICES, MAX_FIELDS, MAX_PATH_BYTES,
    MAX_VISIBLE_IDS, Shape, Snapshot, Untrusted, identifier, valid_commitment_key, valid_id,
};

#[cfg(test)]
mod tests;

/// The private host operation that opens a refinement.
pub const BEGIN: &str = "commitments.refinement_begin";

/// The private host operation that commits a refinement.
pub const COMMIT: &str = "commitments.refinement_commit";

/// A field requested from the trusted host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldSpec {
    /// The output field name.
    pub field: String,
    /// The canonical commitment key derived from a `KeyTarget` and eligible as visible evidence.
    pub key: String,
    /// The expected shape of the locked value.
    pub shape: Shape,
}

impl FieldSpec {
    pub(crate) fn check_count(count: u64) -> Result<(), String> {
        if (1..=MAX_FIELDS as u64).contains(&count) {
            Ok(())
        } else {
            Err(format!(
                "refinement requires 1 to {MAX_FIELDS} selected fields"
            ))
        }
    }

    pub(crate) fn check_name(name: &str) -> Result<(), String> {
        if identifier(name) {
            Ok(())
        } else {
            Err("invalid refinement field name".into())
        }
    }

    pub(crate) fn check_choice_tags<'a>(
        mut tags: impl ExactSizeIterator<Item = &'a str>,
    ) -> Result<(), String> {
        if !(2..=MAX_CHOICES).contains(&tags.len()) {
            return Err(format!(
                "a refinement decision requires 2 to {MAX_CHOICES} enum tags"
            ));
        }
        let mut distinct = BTreeSet::new();
        if tags.all(|tag| {
            tag.len() <= MAX_CHOICE_BYTES
                && identifier(tag)
                && !tag.bytes().any(|byte| byte.is_ascii_uppercase())
                && distinct.insert(tag)
        }) {
            Ok(())
        } else {
            Err("invalid or repeated refinement enum tag".into())
        }
    }

    pub(crate) fn check_key(key: &str) -> Result<(), String> {
        if canonical_key(key) {
            Ok(())
        } else {
            Err("invalid refinement key".into())
        }
    }

    pub(crate) fn check_order_and_unique_keys(fields: &[Self]) -> Result<(), String> {
        if fields.windows(2).any(|w| w[0].field >= w[1].field) {
            return Err("refinement fields must be unique and sorted".into());
        }
        let mut keys = BTreeSet::new();
        if fields.iter().any(|field| !keys.insert(field.key.as_str())) {
            return Err("repeated refinement key".into());
        }
        Ok(())
    }
}

/// A begin receipt paired with a snapshot already attested by the host.
#[derive(Clone, Debug)]
pub(crate) struct VerifiedBegin {
    pub(crate) receipt: String,
    pub(crate) snapshot: Arc<Snapshot>,
}

/// Decode the `fields` argument of a private begin operation.
///
/// The argument is a list of `[field, key, shape]` rows in field-name order.
/// A shape is `["int"]`, `["identifier"]`, `["path"]`, or `["choice", tags]`.
/// Hosts use these keys to resolve the current journal entries and attest their bindings.
///
/// # Errors
///
/// Rejects a mismatched operation, a malformed or oversized argument,
/// invalid or repeated keys, and invalid, repeated, or unsorted fields.
pub fn begin_fields(op: &Operation) -> Result<Vec<FieldSpec>, String> {
    check_operation(op, BEGIN)?;
    let [(name, value)] = op.args.as_slice() else {
        return Err("refinement begin requires a fields argument".into());
    };
    if name.as_ref() != "fields" {
        return Err("refinement begin requires a fields argument".into());
    }
    let mut fields = Vec::<FieldSpec>::new();
    for row in read_list(value, 1, MAX_FIELDS)? {
        let row = read_list(&row, 3, 3)?;
        let [field, key, shape] = row.as_slice() else {
            return Err("invalid refinement field row".into());
        };
        let field = read_field(field)?;
        let key = key.as_text().ok_or("refinement key must be text")?;
        FieldSpec::check_key(key)?;
        fields.push(FieldSpec {
            field: field.to_owned(),
            key: key.to_owned(),
            shape: read_shape(shape)?,
        });
    }
    FieldSpec::check_order_and_unique_keys(&fields)?;
    Ok(fields)
}

/// Decode the `receipt` and `answer` arguments of a private commit operation.
///
/// The answer is a list of rows in field-name order. A kept row is
/// `[field, "kept", scalar]`. A replacement row is
/// `[field, "superseded", scalar, basis]` and carries an untrusted scalar and basis.
/// The host revalidates the receipt and the complete answer against its authenticated
/// snapshot and journal before applying any write.
///
/// # Errors
///
/// Rejects a mismatched operation, malformed or oversized arguments, invalid,
/// duplicate or unsorted fields, and a commit with no replacements.
pub fn commit_answer(op: &Operation) -> Result<(String, Answer), String> {
    check_operation(op, COMMIT)?;
    let [(receipt_name, receipt), (answer_name, rows)] = op.args.as_slice() else {
        return Err("refinement commit requires receipt and answer arguments".into());
    };
    if receipt_name.as_ref() != "receipt" || answer_name.as_ref() != "answer" {
        return Err("refinement commit requires receipt and answer arguments".into());
    }
    let receipt = receipt_token(receipt)?;
    let mut answer = Answer::new();
    for row in read_list(rows, 1, MAX_FIELDS)? {
        let row = read_list(&row, 3, 4)?;
        let (field, locked) = read_locked(&row)?;
        if answer
            .last_key_value()
            .is_some_and(|(prev, _)| prev.as_str() >= field)
        {
            return Err("refinement fields must be unique and sorted".into());
        }
        answer.insert(field.to_owned(), locked);
    }
    if !answer
        .values()
        .any(|locked| matches!(locked, Locked::Superseded { .. }))
    {
        return Err("refinement commit requires a replacement".into());
    }
    Ok((receipt.to_owned(), answer))
}

pub(crate) fn begin_args(fields: &[FieldSpec]) -> Vec<Option<Value>> {
    let mut fields: Vec<_> = fields.iter().collect();
    fields.sort_unstable_by(|a, b| a.field.cmp(&b.field));
    let rows = fields
        .into_iter()
        .map(|field| {
            Value::list(vec![
                Value::text(&field.field),
                Value::text(&field.key),
                write_shape(&field.shape)?,
            ])
        })
        .collect::<Result<Vec<_>, Fault>>();
    vec![rows.and_then(Value::list).ok()]
}

pub(crate) fn commit_args(receipt: &str, answer: &Answer) -> Vec<Option<Value>> {
    let rows = answer
        .iter()
        .map(|(field, locked)| {
            let field = Value::text(field);
            match locked {
                Locked::Kept(value) => {
                    Value::list(vec![field, Value::text("kept"), write_atom(value)])
                }
                Locked::Superseded { value, basis } => Value::list(vec![
                    field,
                    Value::text("superseded"),
                    write_atom(&value.0),
                    write_text_list(&basis.0)?,
                ]),
            }
        })
        .collect::<Result<Vec<_>, Fault>>();
    vec![Some(Value::text(receipt)), rows.and_then(Value::list).ok()]
}

/// Check the syntax of a receipt without assigning it any authority.
pub(crate) fn receipt_token(receipt: &Value) -> Result<&str, String> {
    receipt
        .as_text()
        .filter(|text| !receipt.may_be_labelled() && valid_id(text))
        .ok_or_else(|| "invalid refinement receipt".into())
}

/// Match a host-attested snapshot to the exact begin request.
pub(crate) fn verified(
    op: &Operation,
    receipt: &Value,
    snapshot: Arc<Snapshot>,
) -> Result<VerifiedBegin, String> {
    let receipt = receipt_token(receipt)?;
    let requested = begin_fields(op)?;
    if requested.len() != snapshot.fields().len()
        || requested.iter().any(|field| {
            snapshot.fields().get(&field.field).is_none_or(|locked| {
                locked.key() != field.key.as_str() || locked.shape() != &field.shape
            })
        })
    {
        return Err("refinement snapshot does not match requested fields".into());
    }
    Ok(VerifiedBegin {
        receipt: receipt.to_owned(),
        snapshot,
    })
}

/// Check frame capabilities before issuing a private operation.
pub(crate) fn check_caps(op: &Operation, caps: &CommitmentCaps) -> Result<(), String> {
    match op.builtin.as_ref() {
        BEGIN => {
            if begin_fields(op)?
                .iter()
                .any(|field| !caps.reads.has(&field.key) || !caps.writes.has(&field.key))
            {
                return Err("refinement requires read and write access to every key".into());
            }
        }
        COMMIT => {
            if caps.writes.is_empty() {
                return Err("refinement commit requires write access".into());
            }
            commit_answer(op)?;
        }
        _ => return Err("unknown private refinement operation".into()),
    }
    Ok(())
}

fn check_operation(op: &Operation, builtin: &str) -> Result<(), String> {
    if op.builtin.as_ref() != builtin || op.family != OpFamily::Commitments {
        return Err("unexpected refinement operation".into());
    }
    if op.secret || !op.rendered.is_empty() {
        return Err("refinement arguments must be public canonical values".into());
    }
    Ok(())
}

fn canonical_key(key: &str) -> bool {
    // Every lock target must also be usable as visible commitment evidence.
    valid_commitment_key(key)
        && [TargetKind::Key, TargetKind::Path, TargetKind::Symbol]
            .into_iter()
            .any(|kind| {
                key.strip_prefix(kind.prefix())
                    .is_some_and(|body| derive_key(kind, body).is_ok_and(|derived| derived == key))
            })
}

fn read_list(value: &Value, min: usize, max: usize) -> Result<Vec<Value>, String> {
    if let Repr::List(list) = &value.repr
        && (min as u64..=max as u64).contains(&list.len())
        && !value.may_be_labelled()
        && let Some(items) = value.elements()
    {
        return Ok(items);
    }
    Err("expected a bounded plain refinement list".into())
}

fn read_field(value: &Value) -> Result<&str, String> {
    let name = value.as_text().ok_or("invalid refinement field name")?;
    FieldSpec::check_name(name)?;
    Ok(name)
}

fn read_shape(value: &Value) -> Result<Shape, String> {
    let shape = read_list(value, 1, 2)?;
    match shape.as_slice() {
        [tag] if tag.as_text() == Some("int") => Ok(Shape::Integer),
        [tag] if tag.as_text() == Some("identifier") => Ok(Shape::Identifier),
        [tag] if tag.as_text() == Some("path") => Ok(Shape::Path),
        [tag, values] if tag.as_text() == Some("choice") => {
            read_choice_tags(values).map(Shape::Choice)
        }
        _ => Err("invalid refinement shape".into()),
    }
}

fn read_choice_tags(values: &Value) -> Result<Vec<String>, String> {
    let values = read_list(values, 2, MAX_CHOICES)?;
    let tags = values
        .iter()
        .map(|value| value.as_text().ok_or("refinement enum tags must be text"))
        .collect::<Result<Vec<_>, _>>()?;
    FieldSpec::check_choice_tags(tags.iter().copied())?;
    Ok(tags.into_iter().map(str::to_owned).collect())
}

fn write_shape(shape: &Shape) -> Result<Value, Fault> {
    let tags = match shape {
        Shape::Integer => vec![Value::text("int")],
        Shape::Choice(values) => vec![Value::text("choice"), write_text_list(values)?],
        Shape::Identifier => vec![Value::text("identifier")],
        Shape::Path => vec![Value::text("path")],
    };
    Value::list(tags)
}

fn read_locked(row: &[Value]) -> Result<(&str, Locked), String> {
    match row {
        [field, tag, value] if tag.as_text() == Some("kept") => {
            Ok((read_field(field)?, Locked::Kept(read_atom(value)?)))
        }
        [field, tag, value, basis] if tag.as_text() == Some("superseded") => {
            let basis = read_text_list(basis, 1, MAX_VISIBLE_IDS, valid_id)?;
            let unique: BTreeSet<_> = basis.iter().collect();
            if unique.len() != basis.len() {
                return Err("duplicate refinement citation".into());
            }
            Ok((
                read_field(field)?,
                Locked::Superseded {
                    value: Untrusted(read_atom(value)?),
                    basis: Untrusted(basis),
                },
            ))
        }
        _ => Err("invalid refinement answer row".into()),
    }
}

fn read_atom(value: &Value) -> Result<Atom, String> {
    if let Some(integer) = value.as_int() {
        return Ok(Atom::Integer(integer));
    }
    value
        .as_text()
        .filter(|text| {
            !text.is_empty() && text.len() <= MAX_PATH_BYTES && !text.chars().any(char::is_control)
        })
        .map(|text| Atom::Text(text.to_owned()))
        .ok_or_else(|| "invalid refinement answer scalar".into())
}

fn write_atom(value: &Atom) -> Value {
    match value {
        Atom::Integer(value) => Value::int(*value),
        Atom::Text(value) => Value::text(value),
    }
}

fn read_text_list(
    value: &Value,
    min: usize,
    max: usize,
    valid: impl Fn(&str) -> bool,
) -> Result<Vec<String>, String> {
    read_list(value, min, max)?
        .iter()
        .map(|item| {
            item.as_text()
                .filter(|text| valid(text))
                .map(str::to_owned)
                .ok_or_else(|| "invalid refinement list item".into())
        })
        .collect()
}

fn write_text_list(items: &[String]) -> Result<Value, Fault> {
    Value::list(items.iter().map(|item| Value::text(item)).collect())
}
