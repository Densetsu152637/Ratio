//! Test-only routing from a checked argument proof to an ordinary tool request.

use std::sync::Arc;

use crate::labels::Labels;
use crate::value::{CheckedKind, Value};

pub(super) const PROOF_REQUIRED: &str = "checked write or edit needs a matching argument proof";

pub(super) fn route(
    name: &Arc<str>,
    args: Vec<Option<Value>>,
) -> Result<(Arc<str>, Vec<Option<Value>>), Labels> {
    let (builtin, kind) = match name.as_ref() {
        "r6_token.write" => ("tools.write_file", CheckedKind::Write),
        "r6_token.edit" => ("tools.edit_file", CheckedKind::Edit),
        _ => return Ok((Arc::clone(name), args)),
    };

    let [Some(proof)] = args.as_slice() else {
        let labels = args
            .iter()
            .flatten()
            .fold(Labels::NONE, |labels, value| labels | value.quick());
        return Err(labels);
    };
    let operands = proof.checked_operands(kind).ok_or_else(|| proof.quick())?;
    let args = operands
        .iter()
        .cloned()
        .map(|value| Some(value.with_labels(proof.labels())))
        .collect();
    Ok((Arc::from(builtin), args))
}
