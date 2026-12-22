//! Opaque arguments for the synthetic checked-tool pilot.

use std::fmt;
use std::sync::Arc;

use super::{Agg, Repr, Value, plain};

pub(crate) const CHECKED_ARGUMENTS_DISPLAY: &str = "<checked arguments>";

/// The operation authorized by one synthetic check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CheckedKind {
    Write,
    Edit,
}

/// The original tuple's metered aggregate. Its operands are only read by the matching effect.
#[derive(Clone)]
pub(crate) struct CheckedArgs {
    kind: CheckedKind,
    pub(super) tuple: Arc<Agg>,
}

impl fmt::Debug for CheckedArgs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(CHECKED_ARGUMENTS_DISPLAY)
    }
}

impl Value {
    /// Retags the tuple of text arguments already accepted by the trusted fixture check.
    pub(crate) fn checked_arguments(kind: CheckedKind, tuple: Value) -> Option<Value> {
        let labels = tuple.quick();
        let Repr::Tuple(tuple) = tuple.repr else {
            return None;
        };
        let arity = match kind {
            CheckedKind::Write => 2,
            CheckedKind::Edit => 3,
        };
        if tuple.items.len() != arity || tuple.items.iter().any(|value| value.as_text().is_none()) {
            return None;
        }
        Some(plain(Repr::CheckedArgs(CheckedArgs { kind, tuple })).with_labels(labels))
    }

    /// Borrows the original operands for the matching effect, which adds the token's labels.
    pub(crate) fn checked_operands(&self, kind: CheckedKind) -> Option<&[Value]> {
        match &self.repr {
            Repr::CheckedArgs(args) if args.kind == kind => Some(args.tuple.items.as_ref()),
            _ => None,
        }
    }

    /// Whether this value or any of its descendants is an opaque checked argument.
    pub(crate) fn holds_checked_arguments(&self) -> bool {
        if matches!(&self.repr, Repr::CheckedArgs(_)) {
            return true;
        }
        let mut found = false;
        self.for_each_child(&mut |child| found = found || child.holds_checked_arguments());
        found
    }
}
