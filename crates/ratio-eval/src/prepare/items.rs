//! Prepared items, enums and the prelude runtime.

use std::collections::HashMap;
use std::sync::Arc;

use crate::value::Layout;

use super::nodes::NodeId;

/// What an item is: a function, a constant or the package's state initialiser.
#[derive(Debug)]
pub(crate) enum PItemKind {
    Func(u32),
    Slot {
        default: u32,
        selected: u32,
    },
    Const {
        node: NodeId,
        slots: u32,
    },
    /// The package's `state` initialiser (a constant expression).
    State {
        node: NodeId,
        slots: u32,
    },
}

/// A prepared item.
#[derive(Debug)]
pub(crate) struct PItem {
    /// What the item is.
    pub kind: PItemKind,
}

/// A prepared enum variant.
#[derive(Debug)]
pub(crate) struct PVariant {
    /// The variant's name.
    pub name: Arc<str>,
    /// The name as JSON writes it (chapter 03: `snake_case`).
    pub json: Arc<str>,
    /// The payload's record layout, when the variant has one.
    pub payload: Option<Arc<Layout>>,
    /// The payload's record type, by index into the program's types.
    pub payload_ty: Option<u32>,
}

/// A prepared enum.
#[derive(Debug)]
pub(crate) struct PEnum {
    /// The enum's name.
    pub name: Arc<str>,
    /// The type parameters, in declared order.
    pub params: Vec<String>,
    /// The variants, in declared order.
    pub variants: Box<[PVariant]>,
    /// Whether no variant has a payload.
    pub unit_only: bool,
}

impl PEnum {
    /// The index of the variant called `name`.
    pub(crate) fn variant(&self, name: &str) -> Option<u32> {
        self.variants
            .iter()
            .position(|v| &*v.name == name)
            .and_then(|i| u32::try_from(i).ok())
    }
}

/// The prelude enums and layouts the interpreter builds values of.
#[derive(Debug)]
pub(crate) struct Runtime {
    /// The prelude's `ErrorKind`.
    pub error_kind: u32,
    /// The prelude's `BudgetKind`.
    pub budget_kind: u32,
    /// The prelude's `DeniedBy`.
    pub denied_by: u32,
    /// The prelude's `Result`.
    pub result: u32,
    /// `DiffOp`, the `op` of a `diff` entry (stage 9).
    pub diff_op: u32,
    /// The prelude's `JsonType`.
    pub json_type: u32,
    /// The layout of an error record: `data`, `kind`, `message`, `site`.
    pub error: Arc<Layout>,
    /// The layout of a site record: `column`, `file`, `frame`, `line`.
    pub site: Arc<Layout>,
    /// `Violation { message, pointer }` (`json.validate`).
    pub violation: Arc<Layout>,
    /// The prelude enums the program holds, by name (for the values `meta` reports).
    pub prelude_enums: HashMap<String, u32>,
}
