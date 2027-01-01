//! The prepared form (chapter 01, decision R2): the canonical IR lowered once more into what
//! the evaluator walks.
//!
//! Nodes live in one arena and refer to each other by index; literals are built values; record
//! fields are resolved to layouts and slots; built-ins to direct references into the table;
//! items, closures and prompt bodies to indexes; every node keeps its site id (its IR node
//! index) and source position. The prepared form is never serialised or hashed: changing how
//! it is built changes no hash, effect key or `IR_VERSION`. Step charges follow the IR's
//! nodes one for one (see [`crate::machine`]), so they do not depend on it either.

mod build;
mod error;
mod fast;
mod host_packages;
mod inplace;
mod items;
mod kinds;
mod nodes;
mod pattern;
mod preparer;
mod program;
mod slots;

pub use build::prepare;
pub use error::PrepareError;
pub(crate) use fast::FastOp;
pub use host_packages::{DeclareError, MAX_DECLARED_BYTES, MAX_DECLARED_PACKAGES};
pub(crate) use inplace::{InPlace, InPlaceOp};
pub(crate) use items::PItemKind;
pub(crate) use nodes::{
    FuncKind, NodeId, PArm, PCallee, PCatch, PKind, PNode, PPart, PPat, PPrompt, PStep, PStmt,
    PatId,
};
pub use program::{Entry, LoadedPackage, LoadedProgram, Prepared, WorkflowValueError};
pub use slots::SlotSelectionError;
