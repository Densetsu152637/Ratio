//! The prepared tree: nodes, patterns, statements and functions.

use std::sync::Arc;

use ratio_ir::{ArgFrom, AssignOp, BinOp, Loc, SectionKind, UnOp};

use crate::value::{Layout, Value};

use super::fast::FastBody;

/// A node's index in the arena of [`Prepared`](super::Prepared).
pub(crate) type NodeId = u32;
/// A pattern's index in the arena of [`Prepared`](super::Prepared).
pub(crate) type PatId = u32;

/// One node of the prepared tree: what it is, where it is written and its site id.
#[derive(Debug)]
pub(crate) struct PNode {
    /// What the node is, with its children by index.
    pub kind: PKind,
    /// The node's position in the source.
    pub loc: Loc,
    /// The IR node index (with the package hash, the site id).
    pub site: u32,
}

/// What a call calls.
#[derive(Debug)]
pub(crate) enum PCallee {
    Item(u32),
    Builtin(u16),
    Value(NodeId),
    /// A pure built-in the interpreter does not implement yet (a later stage's).
    Missing(Arc<str>),
}

/// One part of a record literal.
#[derive(Debug)]
pub(crate) enum PPart {
    Field(u32, NodeId),
    Spread(NodeId),
}

/// One step of an assignment's place.
#[derive(Debug)]
pub(crate) enum PStep {
    Field(Arc<str>),
    Index(NodeId),
}

/// A statement of a block.
#[derive(Debug)]
pub(crate) enum PStmt {
    Let(PatId, NodeId),
    Var(u32, NodeId),
    Assign {
        slot: u32,
        path: Box<[PStep]>,
        op: AssignOp,
        value: NodeId,
        loc: Loc,
    },
    Defer(NodeId),
    Expr(NodeId),
}

/// One arm of a `match` or `catch`.
#[derive(Debug)]
pub(crate) struct PArm {
    /// The arm's pattern.
    pub pat: PatId,
    /// The guard, if the arm has one.
    pub guard: Option<NodeId>,
    /// The arm's body.
    pub body: NodeId,
}

/// How a `try` catches: by arms or by binding the error.
#[derive(Debug)]
pub(crate) enum PCatch {
    Arms(Box<[PArm]>),
    Bind(u32, NodeId),
}

/// One part of a prompt body.
#[derive(Debug)]
pub(crate) enum PPrompt {
    Section(SectionKind, Box<[NodeId]>),
    Format(Arc<str>, Option<u32>),
    If(NodeId, u32, u32),
    For(PatId, NodeId, u32),
}

/// What an expression node is: the IR's kinds with their children by index, literals as
/// built values and built-ins as table indices.
#[derive(Debug)]
pub(crate) enum PKind {
    Const(Value),
    Local(u32),
    Item(u32),
    Builtin(u16),
    Concat(Box<[NodeId]>),
    Show(NodeId, Option<Arc<str>>),
    Tuple(Box<[NodeId]>),
    List(Box<[(bool, NodeId)]>),
    Record {
        layout: Arc<Layout>,
        parts: Box<[PPart]>,
    },
    Map(Box<[(Value, NodeId)]>),
    Variant {
        enum_: u32,
        index: u32,
        payload: Option<NodeId>,
    },
    Block(Box<[PStmt]>),
    Unary(UnOp, NodeId),
    Binary(BinOp, NodeId, NodeId),
    And(NodeId, NodeId),
    Or(NodeId, NodeId),
    Coalesce(NodeId, NodeId),
    Is(NodeId, u32, u32),
    Call {
        callee: PCallee,
        args: Box<[NodeId]>,
        order: Box<[ArgFrom]>,
        type_args: Box<[u32]>,
        /// The call's overrides (`f(x) with { … }`), evaluated after the arguments.
        config: Option<NodeId>,
    },
    /// `with timeout d { body } else { … }`.
    Timeout(NodeId, NodeId, Option<NodeId>),
    Effect {
        name: Arc<str>,
        args: Box<[NodeId]>,
        order: Box<[ArgFrom]>,
        /// The type arguments, by index into the program's types (`cached::<T>` keys its
        /// entries by `T`'s digest; `state.*` works at the package's state type).
        type_args: Box<[u32]>,
        /// Whether lowering proved this effect's result is a `TrustedPrompt`.
        trusted_prompt_result: bool,
    },
    Field(NodeId, Arc<str>),
    OptChain(NodeId, u32, NodeId),
    Index(NodeId, NodeId),
    If(NodeId, NodeId, Option<NodeId>),
    IfLet {
        pat: PatId,
        value: NodeId,
        unwrap: bool,
        then: NodeId,
        else_: Option<NodeId>,
    },
    Match(NodeId, Box<[PArm]>),
    For(PatId, NodeId, NodeId),
    While(NodeId, NodeId),
    WhileLet {
        pat: PatId,
        value: NodeId,
        unwrap: bool,
        body: NodeId,
    },
    Loop(NodeId),
    Repeat(NodeId, NodeId),
    Break(Option<NodeId>),
    Continue,
    Return(Option<NodeId>),
    Raise(NodeId),
    Try(NodeId, PCatch),
    Closure(u32),
    Prompt {
        list: u32,
        trusted: bool,
    },
    Par(Box<[NodeId]>),
    Race(Box<[NodeId]>),
    /// A construct that needs a later stage (frames, the scheduler, a host): raises
    /// `Unsupported` without evaluating anything.
    Unsupported(&'static str),
    /// IR the checker would refuse (a configuration record with a spread, `C0047`): raises
    /// `Invalid` without evaluating anything, so the program never runs on part of it.
    Invalid(&'static str),
    ToolName(Value),
    /// `with { config } { body }`: a block in its own frame (stage 10).
    With(NodeId, NodeId),
    /// `call with { … }`: the call node, which holds the overrides.
    Override(NodeId),
    /// A tool set: the list or `{ need, want }` record it is written as.
    ToolSet(NodeId),
}

/// A prepared pattern.
#[derive(Debug)]
pub(crate) enum PPat {
    Wild,
    Bind(u32, Option<PatId>),
    Lit(Value),
    Variant(u32, u32, Option<PRecPat>),
    Tuple(Box<[PatId]>),
    List {
        before: Box<[PatId]>,
        #[allow(
            clippy::option_option,
            reason = "no rest, an unnamed rest, a named rest"
        )]
        rest: Option<Option<u32>>,
        after: Box<[PatId]>,
    },
    Record(PRecPat),
    Or(Box<[PatId]>),
}

/// The fields of a record pattern, by name.
#[derive(Debug)]
pub(crate) struct PRecPat {
    /// Each field's name and its pattern.
    pub fields: Box<[(Arc<str>, PatId)]>,
}

/// What a function is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FuncKind {
    Fn,
    Harness,
    Prompt,
    Closure,
}

/// A prepared function: its parameters, its body and what the evaluator needs to call it.
#[derive(Debug)]
pub(crate) struct PFunc {
    /// Each parameter's pattern and default.
    pub params: Box<[(PatId, Option<NodeId>)]>,
    /// The local slots a call needs.
    pub slots: u32,
    /// The captured variables, as (outer slot, inner slot) pairs.
    pub captures: Box<[(u32, u32)]>,
    /// The body's node.
    pub body: NodeId,
    /// What the function is.
    pub kind: FuncKind,
    /// The function's name.
    pub name: Arc<str>,
    /// A harness's declared configuration, evaluated with its parameters bound.
    pub config: Option<NodeId>,
    /// The body compiled for direct evaluation, when the function is simple.
    pub fast: Option<FastBody>,
}
