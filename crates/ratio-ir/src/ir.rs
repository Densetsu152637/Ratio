//! The Ratio Core IR (chapter 01, decision R2): a tree of expressions in which names are
//! resolved, every effect is an explicit node with a site id, every loop is an explicit loop
//! node, closures name the outer locals they capture, and the sugar of the surface syntax is
//! gone (`|>` and method calls are calls, interpolation is [`ExprKind::Concat`] of
//! [`ExprKind::Show`] parts, optional chains are [`ExprKind::OptChain`], record literals that
//! build maps are [`ExprKind::Map`], defaults are explicit).
//!
//! Locals are numbered per function (a function's frame), captures first; items, enums and
//! types are referred to by index into the [`Program`], and the canonical serialisation
//! ([`crate::canon`]) writes every such reference by name, so the hash never depends on load
//! order or on any platform detail.

/// Where a node came from, for messages and error sites. Not part of the canonical form.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loc {
    /// The module, by its index in [`Program::modules`].
    pub module: u32,
    pub line: u32,
    pub col: u32,
}

/// A whole load, lowered: every module that checked cleanly.
#[derive(Clone, Default)]
pub struct Program {
    /// By the loader's module id.
    pub modules: Vec<Module>,
    /// The parsed source of every module, for reviews (see [`Program::source_hash`]).
    pub sources: Vec<crate::SourceModule>,
    /// Every enum a lowered node or type refers to (the prelude's error enums always).
    pub enums: Vec<EnumDef>,
    /// Every type a node refers to (type arguments of built-in calls, record layouts).
    pub types: Vec<Type>,
    /// One entry per package of the load, in the order its first module was loaded.
    pub packages: Vec<Package>,
    /// Every harness's parameters and result, in module and source order: what a host decodes
    /// a model's `run_harness` arguments through (chapter 07). Not part of the canonical form
    /// (the items' declarations are), so it changes no hash.
    pub signatures: Vec<Signature>,
    /// Checked input/output schemas and transitive capabilities of public callable items.
    /// Entries whose schemas cannot be represented safely have missing digests and cannot be
    /// exported through the workflow library contract.
    pub workflow_signatures: Vec<WorkflowSignature>,
}

/// Compiler-derived evidence for a public function or harness export.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowSignature {
    /// The exact source item.
    pub item: ItemId,
    /// Versioned canonical checked-type identity for the ordered parameters and required flags.
    pub input_digest: Option<[u8; 32]>,
    /// Runtime type indexes for each argument, in declaration order.
    pub input_types: Vec<u32>,
    /// Whether each input is required, in the same order as its input schema.
    pub required: Vec<bool>,
    /// Versioned canonical checked-type identity for the return type.
    pub output_digest: Option<[u8; 32]>,
    /// Runtime return type index for validating the actual returned value.
    pub output_type: Option<u32>,
    /// Transitive checked effects and tool names, in canonical order.
    pub capabilities: Vec<String>,
    /// Checked runtime error kinds that can cross the entry boundary.
    pub errors: Vec<String>,
}

impl std::fmt::Debug for Program {
    /// The lowered program: [`Program::sources`] is its input, not part of it.
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            modules,
            sources: _,
            enums,
            types,
            packages,
            signatures,
            workflow_signatures,
        } = self;
        formatter
            .debug_struct("Program")
            .field("modules", modules)
            .field("enums", enums)
            .field("types", types)
            .field("packages", packages)
            .field("signatures", signatures)
            .field("workflow_signatures", workflow_signatures)
            .finish()
    }
}

/// A harness's signature as a host calls it.
#[derive(Clone, Debug)]
pub struct Signature {
    pub item: ItemId,
    /// Whether the harness is `pub`.
    pub public: bool,
    /// `Some("turn")` or `Some("task")` for an entry.
    pub entry: Option<String>,
    /// Its parameters in order: name, type (an index into [`Program::types`]) and whether it
    /// has a default.
    pub params: Vec<(String, u32, bool)>,
    /// Its result type.
    pub returns: u32,
}

/// A package: its source-qualified name and the hash of its canonical IR.
#[derive(Clone, Debug)]
pub struct Package {
    /// `user:app`, `std:debate`.
    pub name: String,
    /// The modules of the package, by index into [`Program::modules`].
    pub modules: Vec<u32>,
    /// `sha256` over the canonical serialisation (see [`crate::canon`]).
    pub hash: [u8; 32],
    /// `sha256` over the package's closure text: its IR hash with those of every package it
    /// imports, transitively, their versions, the framing digest and the format versions
    /// (see [`crate::closure`]; chapter 07). Authored versions are pinned and approved by it.
    pub closure_hash: [u8; 32],
    /// `sha256` over the canonical serialisation of the package's **test overlay** (its
    /// `test` items, [`Item::test`]), when the program was lowered with tests
    /// ([`crate::lower_tests`]); all zeros otherwise, or when the package has no tests. The
    /// overlay is never part of [`Package::hash`] or [`Package::closure_hash`], so adding or
    /// editing a test changes neither.
    pub overlay_hash: [u8; 32],
    /// Whether the registry holds the package in an authored area (its `Source`, never its
    /// text): its frames are authored frames (chapter 07). Not part of the canonical form.
    pub authored: bool,
    /// The package's guarantees (R-HL/R6: obligations, invariants, opt-outs, the canary), each
    /// as its line of the canonical form ([`ratio_check::Guarantee::ir_line`]), in the checker's
    /// order. They are in the canonical form, so adding, dropping or changing one is a new IR
    /// hash and closure hash; a package with none writes nothing (an additive kind, no
    /// `IR_VERSION` bump).
    pub guarantees: Vec<String>,
}

/// One module.
#[derive(Clone, Debug)]
pub struct Module {
    /// The package's name, as in [`Package::name`].
    pub package: String,
    /// The module's path in its package (`main.ratio`, `lib/critics.ratio`).
    pub path: String,
    /// By the item's index in the source; `None` for items with no run-time meaning (imports,
    /// types, enums), for items not lowered, and for `test` blocks unless the program was
    /// lowered with tests ([`crate::lower_tests`]), which fills their slots with items marked
    /// [`Item::test`]: the **test overlay**.
    pub items: Vec<Option<Item>>,
    /// Whether the file's `meta` header says `dialect: lite` (chapter 02, "Dialects"). Not part
    /// of the canonical form or any hash: the same file without the field has the same IR. The
    /// engine reads it to limit every frame of a Lite file to the read tools.
    pub lite: bool,
}

/// A reference to an item: the module's index in [`Program::modules`] and the item's index
/// in its source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId {
    pub module: u32,
    pub item: u32,
}

/// One lowered item: its name and what it is.
#[derive(Clone, Debug)]
pub struct Item {
    /// The item's name; `test@<source index>` for a test (never an identifier, so it names no
    /// other item).
    pub name: String,
    pub public: bool,
    /// The attributes' names (`turn`, `task`), in source order.
    pub attrs: Vec<String>,
    pub kind: ItemKind,
    /// `Some(name)` for a `test "name" { … }` block lowered as a nullary function of its module
    /// (the test overlay, slice T): the canonical serialisation and the IR hash skip it, and
    /// its nodes are numbered after every node of the package.
    pub test: Option<String>,
}

/// What an item is.
#[derive(Clone, Debug)]
pub enum ItemKind {
    Fn(Func),
    /// A harness: a function of a special kind (chapter 04), with its configuration record.
    Harness {
        func: Func,
        config: Option<Expr>,
        /// `Some` for a harness declared with `tool` (R-HL/S1): what a model is offered.
        tool: Option<ToolDecl>,
    },
    /// A prompt template: a function whose body builds a `Prompt`.
    Prompt(Func),
    /// A checked delegation slot and its default harness (R-HL/R3).
    Slot {
        default: ItemId,
        protocol: String,
        contract: u32,
        /// Load-wide tune rules, carried by the first lowered slot when applicable.
        /// Derived metadata, outside the canonical form.
        tune_rules: Option<std::sync::Arc<ratio_check::obligation::SlotTuneRules>>,
    },
    /// A constant: evaluated once, on first use.
    Const {
        value: Expr,
        /// Checked tune contract, when declared by the author.
        tune: Option<ratio_check::tune::Tune>,
        /// Checked type for enum and list overlay values, by index into the IR type table.
        tune_type: Option<u32>,
        /// The constant's frame size (a constant may bind locals in blocks).
        slots: u32,
    },
    /// The package's `state` initialiser.
    State {
        value: Expr,
        slots: u32,
    },
}

/// A Ratio tool's declaration (R-HL/S1, chapter 06, *Ratio tools*): the name a model calls it
/// by and the description it is offered with. Both are in the canonical form, so a change to
/// either is a new IR hash and a new closure hash (a new version of the package); the tool's
/// parameter schema follows from its parameters' types, which are there already.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDecl {
    /// `ratio__<package>__<tool>` ([`ratio_names::PackageName::tool_name`]).
    pub name: String,
    /// The item's documentation comment (`///` lines joined by line ends, each line's one
    /// leading space dropped); empty when it has none.
    pub description: String,
}

/// A function body: a declared function, a harness, a prompt, a closure or a `fn` expression.
#[derive(Clone, Debug)]
pub struct Func {
    pub params: Vec<Param>,
    /// The number of local slots in the function's frame, captures included.
    pub slots: u32,
    /// For a closure: `(outer, own)` pairs, the slot of the enclosing frame whose value it
    /// captures when it is made, and the slot of its own frame that value is copied into.
    pub captures: Vec<(u32, u32)>,
    pub body: Expr,
}

/// A parameter of a lowered function.
#[derive(Clone, Debug)]
pub struct Param {
    /// What the argument is bound to (a slot, or a pattern for closure parameters).
    pub pattern: Pattern,
    /// The default, evaluated in the callee's frame after the given arguments are bound.
    pub default: Option<Expr>,
}

/// An expression. `id` is its node index within its package, assigned by the canonical
/// serialisation in pre-order; with the package hash it is the node's **site id**.
#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: ExprKind,
    pub loc: Loc,
    pub id: u32,
}

/// A constant value of the IR.
#[derive(Clone, Debug, PartialEq)]
pub enum Lit {
    Unit,
    None,
    Bool(bool),
    Int(i64),
    Float(f64),
    /// Whole microseconds.
    Duration(i64),
    /// Millionths of a dollar.
    Money(i64),
    Str(String),
}

/// A prefix operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

/// An infix operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    Range,
    RangeInclusive,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinOp {
    /// The operator as written in source.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::In => "in",
            BinOp::Range => "..",
            BinOp::RangeInclusive => "..=",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
        }
    }
}

/// What a call calls.
#[derive(Clone, Debug)]
pub enum Callee {
    /// A declared function, prompt or harness of the program.
    Item(ItemId),
    /// A built-in function, by the name a program writes (`list.push`, `fail`).
    Builtin(String),
    /// A function value.
    Value(Box<Expr>),
}

/// Where a parameter's value comes from: the written argument at this index, or the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArgFrom {
    Written(u32),
    Default,
}

/// One element of a list expression.
#[derive(Clone, Debug)]
pub enum ListItem {
    One(Expr),
    /// `..xs`.
    Spread(Expr),
}

/// One part of a record expression.
#[derive(Clone, Debug)]
pub enum RecordPart {
    Field(String, Expr),
    /// `..base`.
    Spread(Expr),
}

/// One step of an assignment's place: `x.f`, `x[i]`.
#[derive(Clone, Debug)]
pub enum PlaceStep {
    Field(String),
    Index(Expr),
}

/// The operator of an assignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Set,
    Add,
    Sub,
    Mul,
    Div,
}

/// A lowered statement.
#[derive(Clone, Debug)]
pub enum Stmt {
    Let {
        pattern: Pattern,
        value: Expr,
    },
    Var {
        slot: u32,
        value: Expr,
    },
    Assign {
        slot: u32,
        path: Vec<PlaceStep>,
        op: AssignOp,
        value: Expr,
        loc: Loc,
    },
    Defer(Expr),
    Expr(Expr),
}

/// One arm of a `match` or `catch`: a pattern, an optional guard and a body.
#[derive(Clone, Debug)]
pub struct Arm {
    pub pattern: Pattern,
    pub guard: Option<Expr>,
    pub body: Expr,
}

/// The handler of a `catch`.
#[derive(Clone, Debug)]
pub enum Catch {
    Arms(Vec<Arm>),
    /// `catch e { … }`: binds the error to the slot.
    Bind(u32, Box<Expr>),
}

/// The kinds of prompt section (chapter 05).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SectionKind {
    System,
    Instruct,
    Task,
    /// A `task` section whose value is a `Brief` from elsewhere (its static type is not `Str`
    /// or `UserText`): framed as another agent's task (chapter 05).
    TaskBrief,
    Data,
    Image,
    Example,
    Steps,
    Context,
    Note,
    Include,
    /// What a section's `priority` clause lowers to (slice S): an `include` whose sections are
    /// spliced as they are, with no included mark added (chapter 05, "Fitting a prompt"), so the
    /// section the clause follows renders as written in place.
    IncludeInline,
}

impl SectionKind {
    /// The section kind as written in source.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            SectionKind::System => "system",
            SectionKind::Instruct => "instruct",
            SectionKind::Task => "task",
            SectionKind::TaskBrief => "task-brief",
            SectionKind::Data => "data",
            SectionKind::Image => "image",
            SectionKind::Example => "example",
            SectionKind::Steps => "steps",
            SectionKind::Context => "context",
            SectionKind::Note => "note",
            SectionKind::Include => "include",
            SectionKind::IncludeInline => "include-inline",
        }
    }
}

/// One part of a prompt body.
#[derive(Clone, Debug)]
pub enum PromptPart {
    /// A section with its values (a `data` section's label, an `example`'s output).
    Section(SectionKind, Vec<Expr>),
    /// `format T`: the type as written (canonically spaced), and the type it resolves to (its
    /// schema is what the section renders; the canonical form writes the text only).
    Format(String, Option<u32>),
    If {
        cond: Expr,
        then: Vec<PromptPart>,
        else_: Vec<PromptPart>,
    },
    For {
        pattern: Pattern,
        iter: Expr,
        body: Vec<PromptPart>,
    },
}

/// The forms a lowered expression takes.
#[derive(Clone, Debug)]
pub enum ExprKind {
    Lit(Lit),
    Local(u32),
    /// A function, harness or prompt as a value, or a constant's value.
    Item(ItemId),
    /// A built-in function as a value.
    Builtin(String),
    /// Text built from parts (string interpolation), each of which is text.
    Concat(Vec<Expr>),
    /// `text.show(value)`, or an interpolation's format spec applied to it.
    Show {
        value: Box<Expr>,
        spec: Option<String>,
    },
    Tuple(Vec<Expr>),
    List(Vec<ListItem>),
    /// A record literal; `ty` is the record type it builds, by index into [`Program::types`].
    Record {
        parts: Vec<RecordPart>,
        ty: u32,
    },
    /// A record literal where a `Map<Str, V>` is expected.
    Map(Vec<(String, Expr)>),
    /// A variant literal: the enum by index into [`Program::enums`], the variant's index, and
    /// its payload record.
    Variant {
        enum_: u32,
        index: u32,
        payload: Option<Box<Expr>>,
    },
    /// Statements; the value is the last statement's when it is an expression, else `()`.
    Block(Vec<Stmt>),
    Unary(UnOp, Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Or(Box<Expr>, Box<Expr>),
    Coalesce(Box<Expr>, Box<Expr>),
    /// `x is Variant`.
    Is {
        value: Box<Expr>,
        enum_: u32,
        index: u32,
    },
    /// A call of a pure function (or of a harness, which needs frames: stage 10). `args` are
    /// the written arguments, the receiver first, evaluated in this order; `order` says which
    /// fills each parameter.
    Call {
        callee: Callee,
        args: Vec<Expr>,
        order: Vec<ArgFrom>,
        /// The type arguments, by index into [`Program::types`].
        type_args: Vec<u32>,
    },
    /// A call of a built-in that makes effects: an explicit effect node whose id is the
    /// effect's site.
    Effect {
        builtin: String,
        args: Vec<Expr>,
        order: Vec<ArgFrom>,
        type_args: Vec<u32>,
        /// The checker resolved `model.examples` to its `TrustedPrompt` result type.
        trusted_prompt_result: bool,
    },
    /// A record field read.
    Field {
        object: Box<Expr>,
        name: String,
    },
    /// `object?.…`: `none` when the object is `none`, else `then` with the object's value in
    /// the slot.
    OptChain {
        object: Box<Expr>,
        slot: u32,
        then: Box<Expr>,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    If {
        cond: Box<Expr>,
        then: Box<Expr>,
        else_: Option<Box<Expr>>,
    },
    /// `if let pattern = value`; `unwrap` when the value is an option matched as its present
    /// value (chapter 03, "`if let` and `while let`").
    IfLet {
        pattern: Pattern,
        value: Box<Expr>,
        unwrap: bool,
        then: Box<Expr>,
        else_: Option<Box<Expr>>,
    },
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<Arm>,
    },
    For {
        pattern: Pattern,
        iter: Box<Expr>,
        body: Box<Expr>,
    },
    While {
        cond: Box<Expr>,
        body: Box<Expr>,
    },
    WhileLet {
        pattern: Pattern,
        value: Box<Expr>,
        unwrap: bool,
        body: Box<Expr>,
    },
    Loop(Box<Expr>),
    Repeat {
        count: Box<Expr>,
        body: Box<Expr>,
    },
    Break(Option<Box<Expr>>),
    Continue,
    Return(Option<Box<Expr>>),
    Raise(Box<Expr>),
    Try {
        body: Box<Expr>,
        catch: Catch,
    },
    Closure(Box<Func>),
    Prompt {
        parts: Vec<PromptPart>,
        /// Whether the checker proved every section has trusted content.
        trusted: bool,
    },
    Par(Vec<Expr>),
    Race(Vec<Expr>),
    WithTimeout {
        duration: Box<Expr>,
        body: Box<Expr>,
        else_: Option<Box<Expr>>,
    },
    With {
        config: Box<Expr>,
        body: Box<Expr>,
    },
    /// `call with { … }`.
    Override {
        call: Box<Expr>,
        config: Box<Expr>,
    },
    /// A tool name where a `ToolName` is expected (chapter 02, rule 10).
    ToolName(String),
    /// A list or record literal where a `ToolSet` is expected.
    ToolSet(Box<Expr>),
}

/// A lowered pattern.
#[derive(Clone, Debug)]
pub enum Pattern {
    Wild,
    Bind {
        slot: u32,
        sub: Option<Box<Pattern>>,
    },
    Lit(Lit),
    Variant {
        enum_: u32,
        index: u32,
        fields: Option<RecordPat>,
    },
    Tuple(Vec<Pattern>),
    /// `[a, b, ..rest, z]`: the patterns before the rest, the rest (its slot, if named), and
    /// the patterns after it.
    List {
        before: Vec<Pattern>,
        rest: Option<Option<u32>>,
        after: Vec<Pattern>,
    },
    Record(RecordPat),
    Or(Vec<Pattern>),
}

/// A record pattern: its fields and whether a trailing `..` ignores the rest.
#[derive(Clone, Debug)]
pub struct RecordPat {
    /// Fields in written order.
    pub fields: Vec<(String, Pattern)>,
    /// A trailing `..`.
    pub rest: bool,
}

/// An enum, named by where it is declared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnumDef {
    /// `prelude`, a standard module's name, or `<package> <path>` for a program's enum.
    pub origin: String,
    pub name: String,
    /// The type parameters, in declared order (only the prelude's `Result<T>` has one today).
    pub params: Vec<String>,
    pub variants: Vec<VariantDef>,
}

impl EnumDef {
    /// Whether no variant has a payload.
    #[must_use]
    pub fn unit_only(&self) -> bool {
        self.variants.iter().all(|v| v.payload.is_none())
    }
}

/// One variant of an enum definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantDef {
    pub name: String,
    /// The payload's record type, by index into [`Program::types`], in terms of the enum's
    /// parameters ([`Type::Param`]).
    pub payload: Option<u32>,
}

/// A type, structurally. Type parameters are kept by name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    /// The type of something the checker reported (never in a clean program).
    Error,
    Never,
    Unit,
    Bool,
    Int,
    Float,
    Duration,
    Money,
    Str,
    UserText,
    Brief,
    UntrustedStr,
    Json,
    Image,
    /// A verified excerpt (chapter 03, `Quote`): a string in a schema, an opaque value.
    Quote,
    /// A proof that an example passed its checks (slice X, `model.verify_example`): an opaque
    /// value no program can write, spread, convert or decode.
    Verified,
    Prompt,
    TrustedPrompt,
    Transcript,
    Range,
    ToolName,
    ToolSet,
    Handle(String),
    Task(u32),
    /// A value an evaluator computed (`Computed<T>`, slice F): an opaque value no program can
    /// write, spread, convert or decode.
    Computed(u32),
    Option(u32),
    List(u32),
    Map(u32, u32),
    Tuple(Vec<u32>),
    /// Fields in name order.
    Record(Vec<FieldType>),
    /// An enum by index into [`Program::enums`], with its type arguments.
    Enum(u32, Vec<u32>),
    Untrusted(u32),
    Secret(u32),
    Fn(Vec<u32>, u32),
    Harness(Vec<u32>, u32),
    Param(String),
}

/// One field of a record type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FieldType {
    pub name: String,
    pub ty: u32,
    pub optional: bool,
    /// The schema refinements of chapter 03 (`@len`, `@range`, `@pattern`, the description),
    /// canonically written; empty when there are none.
    pub meta: String,
}
