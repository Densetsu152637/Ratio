//! Exact operand checks for the executable token pilot fixture.

use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{CheckedKind, Value};

use super::Args;

const FIXTURE_PATH: &str = "notes.txt";

/// Issues a write token for the fixture operands, or returns a labelled None.
pub(super) fn check_write(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    check(cx, args, CheckedKind::Write, &[FIXTURE_PATH, "new"])
}

/// Issues an edit token for the fixture operands, or returns a labelled None.
pub(super) fn check_edit(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    check(cx, args, CheckedKind::Edit, &[FIXTURE_PATH, "old", "new"])
}

fn check(cx: &Cx<'_>, args: &Args, kind: CheckedKind, expected: &[&str]) -> Result<Value, RtError> {
    let labels = args
        .iter()
        .flatten()
        .fold(Labels::NONE, |labels, value| labels | value.quick());
    let matches = args.len() == expected.len()
        && args
            .iter()
            .zip(expected)
            .all(|(arg, expected)| arg.as_ref().and_then(Value::as_text) == Some(*expected));
    if !matches {
        return Ok(Value::none().with_labels(labels));
    }

    let tuple = Value::new_tuple(cx.heap, args.iter().flatten().cloned().collect())
        .map_err(|fault| cx.fault(fault, labels))?;
    Ok(Value::checked_arguments(kind, tuple)
        .unwrap_or_else(Value::none)
        .with_labels(labels))
}
