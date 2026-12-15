//! The prepared form (chapter 01, decision R2): the canonical IR lowered once more into what
//! the evaluator walks.
//!
//! Nodes live in one arena and refer to each other by index; literals are built values; record
//! fields are resolved to layouts and slots; built-ins to direct references into the table;
//! items, closures and prompt bodies to indexes; every node keeps its site id (its IR node
//! index) and source position. The prepared form is never serialised or hashed: changing how
//! it is built changes no hash, effect key or `IR_VERSION`. Step charges follow the IR's
//! nodes one for one (see [`crate::machine`]), so they do not depend on it either.

use std::collections::HashMap;
use std::sync::Arc;

use ratio_ir as ir;
use ratio_ir::{ArgFrom, AssignOp, BinOp, Loc, SectionKind, UnOp};

use crate::builtins;
use crate::value::{Layout, Value};

pub(crate) type NodeId = u32;
pub(crate) type PatId = u32;

#[derive(Debug)]
pub(crate) struct PNode {
    pub kind: PKind,
    pub loc: Loc,
    /// The IR node index (with the package hash, the site id).
    pub site: u32,
}

#[derive(Debug)]
pub(crate) enum PCallee {
    Item(u32),
    Builtin(u16),
    Value(NodeId),
    /// A pure built-in the interpreter does not implement yet (a later stage's).
    Missing(Arc<str>),
}

#[derive(Debug)]
pub(crate) enum PPart {
    Field(u32, NodeId),
    Spread(NodeId),
}

#[derive(Debug)]
pub(crate) enum PStep {
    Field(Arc<str>),
    Index(NodeId),
}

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

#[derive(Debug)]
pub(crate) struct PArm {
    pub pat: PatId,
    pub guard: Option<NodeId>,
    pub body: NodeId,
}

#[derive(Debug)]
pub(crate) enum PCatch {
    Arms(Box<[PArm]>),
    Bind(u32, NodeId),
}

#[derive(Debug)]
pub(crate) enum PPrompt {
    Section(SectionKind, Box<[NodeId]>),
    Format(Arc<str>, Option<u32>),
    If(NodeId, u32, u32),
    For(PatId, NodeId, u32),
}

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
    Prompt(u32),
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

#[derive(Debug)]
pub(crate) struct PRecPat {
    pub fields: Box<[(Arc<str>, PatId)]>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FuncKind {
    Fn,
    Harness,
    Prompt,
    Closure,
}

#[derive(Debug)]
pub(crate) struct PFunc {
    pub params: Box<[(PatId, Option<NodeId>)]>,
    pub slots: u32,
    pub captures: Box<[(u32, u32)]>,
    pub body: NodeId,
    pub kind: FuncKind,
    pub name: Arc<str>,
    /// A harness's declared configuration, evaluated with its parameters bound.
    pub config: Option<NodeId>,
    /// The body compiled for direct evaluation, when the function is simple.
    pub fast: Option<FastBody>,
}

/// The body of a **simple** function, compiled for the machine to evaluate directly when a
/// built-in calls it back: its parameters are plain
/// bindings or `_` without defaults, and its body is a tree of `Const`, `Local`, `Field`,
/// `Unary`, `Binary` (arithmetic, comparison, membership), `Index`, `and`, `or`, `??`, calls
/// of `const`-class pure built-ins and blocks of one expression (a function item's body).
/// Nothing in it calls a function value, makes an effect, loops, raises, makes a closure or
/// allocates beyond what those nodes make.
///
/// The ops are the general walk's transitions in its order, one each: what each charges,
/// gathers, gives back and computes is what the walk does at that point, through the same
/// functions, so the steps (and where they run out), the heap charges, the values, labels and
/// errors are the walk's, and so are the points at which it may yield.
#[derive(Debug)]
pub(crate) struct FastBody {
    pub ops: Box<[FastOp]>,
    /// The most values the evaluation holds at once.
    pub depth: u32,
    /// Whether it calls a built-in that may run on the pool (then it is evaluated directly only
    /// when the machine has no pool).
    pub offloadable: bool,
}

/// One transition of the walk over a simple body ([`FastBody`]).
#[derive(Clone, Copy, Debug)]
pub(crate) enum FastOp {
    /// A `Const` or `Local` node: its step, then its value.
    Leaf(NodeId),
    /// A node with operands, or an `and`, `or` or `??`: its step.
    Open(NodeId),
    /// An operand of the node that more operands follow: held by the node.
    Hold(NodeId),
    /// The last of the node's `n` operands: held, then all given back and the node's value
    /// made from them.
    Finish(NodeId, u32),
    /// A built-in call without arguments: its step and its value.
    Call0(NodeId),
    /// A block of one expression: its step and its statement's (its value is the
    /// expression's).
    Block(NodeId),
    /// The left side of the `and`, `or` or `??` at the node: the value when it decides
    /// alone (the evaluation goes on at op `end`), else its labels kept for the right side.
    Test(NodeId, u32),
    /// The right side of an `and`, `or` or `??`: it gets the left side's labels.
    Join,
}

/// The deepest body tree compiled for direct evaluation, and the most ops.
const FAST_DEPTH: u32 = 64;
const FAST_OPS: usize = 1024;

/// The body of function `func`, compiled, if the function is simple ([`FastBody`]).
fn fast_body(p: &Prepared, func: &PFunc) -> Option<FastBody> {
    if !matches!(func.kind, FuncKind::Fn | FuncKind::Closure) || func.config.is_some() {
        return None;
    }
    let plain = |(pat, default): &(PatId, Option<NodeId>)| {
        default.is_none()
            && matches!(
                p.pats.get(*pat as usize),
                Some(PPat::Wild | PPat::Bind(_, None))
            )
    };
    if !func.params.iter().all(plain) {
        return None;
    }
    let mut c = FastCompiler {
        p,
        ops: Vec::new(),
        offloadable: false,
    };
    c.node(func.body, 0)?;
    // The value stack's depth along the path that evaluates every right side (a side that
    // decides alone holds no more).
    let (mut now, mut most) = (0i64, 0i64);
    for op in &c.ops {
        now += match op {
            FastOp::Leaf(_) | FastOp::Call0(_) => 1,
            FastOp::Finish(_, n) => 1 - i64::from(*n),
            FastOp::Test(..) => -1,
            FastOp::Open(_) | FastOp::Hold(_) | FastOp::Join | FastOp::Block(_) => 0,
        };
        most = most.max(now);
    }
    (now == 1).then(|| FastBody {
        ops: c.ops.into_boxed_slice(),
        depth: u32::try_from(most).unwrap_or(u32::MAX),
        offloadable: c.offloadable,
    })
}

struct FastCompiler<'a> {
    p: &'a Prepared,
    ops: Vec<FastOp>,
    offloadable: bool,
}

impl FastCompiler<'_> {
    fn push(&mut self, op: FastOp) -> Option<()> {
        (self.ops.len() < FAST_OPS).then(|| self.ops.push(op))
    }

    /// A node and its operands in order: each held, the last one finishing the node.
    fn operands(&mut self, node: NodeId, kids: &[NodeId], depth: u32) -> Option<()> {
        self.push(FastOp::Open(node))?;
        let n = u32::try_from(kids.len()).ok()?;
        for (i, kid) in kids.iter().enumerate() {
            self.node(*kid, depth + 1)?;
            if i + 1 < kids.len() {
                self.push(FastOp::Hold(node))?;
            } else {
                self.push(FastOp::Finish(node, n))?;
            }
        }
        Some(())
    }

    fn node(&mut self, node: NodeId, depth: u32) -> Option<()> {
        if depth > FAST_DEPTH {
            return None;
        }
        match &self.p.nodes.get(node as usize)?.kind {
            PKind::Const(_) | PKind::Local(_) => self.push(FastOp::Leaf(node)),
            PKind::Block(stmts) => match &**stmts {
                [PStmt::Expr(x)] => {
                    self.push(FastOp::Block(node))?;
                    self.node(*x, depth + 1)
                }
                _ => None,
            },
            PKind::Unary(_, x) | PKind::Field(x, _) => self.operands(node, &[*x], depth),
            PKind::Binary(op, a, b) if fast_binary(*op) => self.operands(node, &[*a, *b], depth),
            PKind::Index(a, b) => self.operands(node, &[*a, *b], depth),
            PKind::Call {
                callee: PCallee::Builtin(b),
                args,
                config: None,
                ..
            } => {
                let builtin = builtins::BUILTINS.get(*b as usize)?;
                if builtin.class != builtins::Class::Const
                    || !matches!(builtin.imp, builtins::Imp::Pure(_))
                {
                    return None;
                }
                self.offloadable |= builtin.offloadable();
                if args.is_empty() {
                    self.push(FastOp::Call0(node))
                } else {
                    self.operands(node, args, depth)
                }
            }
            PKind::And(a, b) | PKind::Or(a, b) | PKind::Coalesce(a, b) => {
                self.push(FastOp::Open(node))?;
                self.node(*a, depth + 1)?;
                let test = self.ops.len();
                self.push(FastOp::Test(node, 0))?;
                self.node(*b, depth + 1)?;
                self.push(FastOp::Join)?;
                let end = u32::try_from(self.ops.len()).ok()?;
                self.ops[test] = FastOp::Test(node, end);
                Some(())
            }
            _ => None,
        }
    }
}

/// The binary operators a simple body may use: arithmetic, comparison and membership (a range
/// allocates one).
fn fast_binary(op: BinOp) -> bool {
    !matches!(op, BinOp::Range | BinOp::RangeInclusive)
}

/// A call that may update a local's own value in place:
/// the value of the statement `s = list.push(s, x)`, `s = map.set(s, k, v)` or `s = s + t` (a
/// plain `=` to the whole of `s`, the call written directly, without overrides). Its first
/// operand reads `s`, which the statement then overwrites with the result, and nothing is
/// evaluated between the operation and that write: it is the last use of the value `s` held.
/// (`s += t` needs no mark: the assignment reads and writes `s` itself.) The
/// machine checks the rest when the call is made (that the slot still holds the very value of
/// the argument, that nothing else holds it, that nothing can fail or yield before the write)
/// and otherwise makes the call as any other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InPlace {
    pub slot: u32,
    pub op: InPlaceOp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InPlaceOp {
    /// `list.push(s, x)`.
    Push,
    /// `map.set(s, k, v)`.
    Set,
    /// `s + t` (on lists).
    Concat,
}

/// Every call of the program that may update a local's value in place ([`InPlace`]).
fn in_place_calls(p: &Prepared) -> HashMap<NodeId, InPlace> {
    let (push, set) = (builtins::lookup("list.push"), builtins::lookup("map.set"));
    let mut out = HashMap::new();
    for n in &p.nodes {
        let PKind::Block(stmts) = &n.kind else {
            continue;
        };
        for stmt in stmts {
            let PStmt::Assign {
                slot,
                path,
                op: AssignOp::Set,
                value,
                ..
            } = stmt
            else {
                continue;
            };
            let reads = |a: NodeId| {
                p.nodes
                    .get(a as usize)
                    .is_some_and(|a| matches!(a.kind, PKind::Local(s) if s == *slot))
            };
            let value_kind = p.nodes.get(*value as usize).map(|v| &v.kind);
            if let Some(PKind::Binary(BinOp::Add, a, _)) = value_kind {
                if path.is_empty() && reads(*a) {
                    out.insert(
                        *value,
                        InPlace {
                            slot: *slot,
                            op: InPlaceOp::Concat,
                        },
                    );
                }
                continue;
            }
            let Some(PKind::Call {
                callee: PCallee::Builtin(b),
                args,
                order,
                config: None,
                ..
            }) = value_kind
            else {
                continue;
            };
            let op = if Some(*b) == push {
                InPlaceOp::Push
            } else if Some(*b) == set {
                InPlaceOp::Set
            } else {
                continue;
            };
            // The parameter the list or map is passed as, wherever it is written.
            let Some(ArgFrom::Written(first)) = order.first() else {
                continue;
            };
            if path.is_empty() && args.get(*first as usize).is_some_and(|a| reads(*a)) {
                out.insert(*value, InPlace { slot: *slot, op });
            }
        }
    }
    out
}

#[derive(Debug)]
pub(crate) enum PItemKind {
    Func(u32),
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

#[derive(Debug)]
pub(crate) struct PItem {
    pub kind: PItemKind,
}

#[derive(Debug)]
pub(crate) struct PVariant {
    pub name: Arc<str>,
    /// The name as JSON writes it (chapter 03: `snake_case`).
    pub json: Arc<str>,
    pub payload: Option<Arc<Layout>>,
    /// The payload's record type, by index into the program's types.
    pub payload_ty: Option<u32>,
}

#[derive(Debug)]
pub(crate) struct PEnum {
    pub name: Arc<str>,
    /// The type parameters, in declared order.
    pub params: Vec<String>,
    pub variants: Box<[PVariant]>,
    pub unit_only: bool,
}

impl PEnum {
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
    pub error_kind: u32,
    pub budget_kind: u32,
    pub denied_by: u32,
    pub result: u32,
    /// `DiffOp`, the `op` of a `diff` entry (stage 9).
    pub diff_op: u32,
    pub json_type: u32,
    pub error: Arc<Layout>,
    pub site: Arc<Layout>,
    /// `Violation { message, pointer }` (`json.validate`).
    pub violation: Arc<Layout>,
    /// The prelude enums the program holds, by name (for the values `meta` reports).
    pub prelude_enums: HashMap<String, u32>,
}

/// Why a program could not be prepared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrepareError {
    /// A prelude enum the interpreter needs is missing from the program (a lowering bug).
    MissingRuntime(&'static str),
    /// The program is nested too deeply to prepare on this stack.
    TooDeep,
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrepareError::MissingRuntime(n) => {
                write!(f, "the program lacks the prelude enum `{n}`")
            }
            PrepareError::TooDeep => f.write_str("the program is nested too deeply to prepare"),
        }
    }
}

impl std::error::Error for PrepareError {}

/// A program ready to run: the prepared form of every module of a lowered [`ir::Program`].
#[derive(Debug)]
pub struct Prepared {
    pub(crate) nodes: Vec<PNode>,
    pub(crate) pats: Vec<PPat>,
    pub(crate) funcs: Vec<PFunc>,
    pub(crate) items: Vec<PItem>,
    pub(crate) prompts: Vec<Box<[PPrompt]>>,
    pub(crate) enums: Vec<PEnum>,
    pub(crate) types: Vec<ir::Type>,
    /// `(package, path)` of each module.
    pub(crate) modules: Vec<(Arc<str>, Arc<str>)>,
    /// The IR hash of each module's package (the first half of a site id).
    pub(crate) hashes: Vec<[u8; 32]>,
    /// Each package's closure hash (chapter 07), sorted by package name.
    pub(crate) closures: Vec<LoadedPackage>,
    /// Each harness's signature, by its item index ([`Entry`]).
    pub(crate) signatures: HashMap<u32, ir::Signature>,
    /// The authored packages of the program, by name (from their source, chapter 07).
    pub(crate) authored: std::collections::HashSet<Arc<str>>,
    /// Every harness declared `@task`, as its frames' origin names it: `(package, key)`.
    pub(crate) task_entries: std::collections::HashSet<(Arc<str>, Arc<str>)>,
    pub(crate) rt: Runtime,
    by_name: HashMap<(String, String), u32>,
    /// As `by_name`, by package too: two packages may each have a `main.ratio`.
    by_package: HashMap<(String, String, String), u32>,
    /// The package the program was loaded for (the first of the load): its entries are what a
    /// host selected, whatever its imports declare.
    root: Option<String>,
    /// Each package's `state` item, by package name.
    pub(crate) states: HashMap<Arc<str>, u32>,
    /// Type digests already computed, by type index (`crate::control::digest`).
    pub(crate) digests: std::sync::Mutex<HashMap<u32, Option<[u8; 32]>>>,
    /// The calls that may update a local's own value in place, by call node.
    pub(crate) in_place: HashMap<NodeId, InPlace>,
    /// Whether the machine takes its fast paths:
    /// on, except in tests that compare them with the general walk ([`Prepared::set_fast_paths`],
    /// or `RATIO_FAST_PATHS=off` in a debug build).
    fast: bool,
}

/// A package a program holds: its name and IR hash.
pub type LoadedPackage = (Arc<str>, [u8; 32]);

/// What a host loads with a program ([`Prepared::loaded`]): what every frame's origin is
/// checked against.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadedProgram {
    pub packages: Vec<LoadedPackage>,
    /// Every package's **closure hash** (chapter 07, "Authored harnesses"): its IR hash with
    /// those of every package it imports, transitively, their versions, the framing digest and
    /// the IR and closure format versions, sorted by package name. What Imperium pins an
    /// authored version by and keys caller-tier approvals on (`ratio::ir::closure`).
    pub closures: Vec<LoadedPackage>,
    /// Every harness, as its frames' origin.
    pub harnesses: Vec<crate::frame::FrameOrigin>,
    /// Every `with` block's site: its package's IR hash and its node.
    pub blocks: Vec<([u8; 32], u32)>,
}

impl Prepared {
    /// The origin of a harness frame entering function `func`: its package, the package's IR
    /// hash and its key (`<module path>::<name>`).
    pub(crate) fn harness_origin(&self, func: u32) -> crate::frame::FrameOrigin {
        let f = &self.funcs[func as usize];
        let module = self.node(f.body).loc.module as usize;
        let (package, path) = self
            .modules
            .get(module)
            .cloned()
            .unwrap_or_else(|| (Arc::from("?"), Arc::from("?")));
        crate::frame::FrameOrigin::Harness {
            package,
            entry_hash: self.hashes.get(module).copied().unwrap_or([0; 32]),
            key: Arc::from(format!("{path}::{}", f.name)),
        }
    }

    /// What a host loads when it loads this program: every package's name and IR hash, every
    /// harness it may enter (as the [`crate::frame::FrameOrigin::Harness`] its frames will
    /// carry; as an entry, the same identity in [`crate::frame::FrameOrigin::Entry`]), and the
    /// site of every `with` block (`(package IR hash, node)`), the only sites a block frame
    /// may claim.
    #[must_use]
    pub fn loaded(&self) -> LoadedProgram {
        let mut packages: Vec<LoadedPackage> = self
            .modules
            .iter()
            .zip(self.hashes.iter())
            .map(|((p, _), h)| (Arc::clone(p), *h))
            .collect();
        packages.sort();
        packages.dedup();
        let harnesses = (0..self.funcs.len())
            .filter(|&i| self.funcs[i].kind == FuncKind::Harness)
            .filter_map(|i| u32::try_from(i).ok())
            .map(|i| self.harness_origin(i))
            .collect();
        let blocks = self
            .nodes
            .iter()
            .filter(|n| matches!(n.kind, PKind::With(..)))
            .map(|n| {
                let hash = self
                    .hashes
                    .get(n.loc.module as usize)
                    .copied()
                    .unwrap_or([0; 32]);
                (hash, n.site)
            })
            .collect();
        LoadedProgram {
            packages,
            closures: self.closures.clone(),
            harnesses,
            blocks,
        }
    }

    /// Whether a frame of `origin` enters a harness of an authored package (chapter 07): from
    /// the package's source as the registry gave it, never from its name or text.
    #[must_use]
    pub fn is_authored(&self, origin: &crate::frame::FrameOrigin) -> bool {
        match origin {
            crate::frame::FrameOrigin::Entry { package, .. }
            | crate::frame::FrameOrigin::Harness { package, .. } => self.authored.contains(package),
            crate::frame::FrameOrigin::Session | crate::frame::FrameOrigin::Block { .. } => false,
        }
    }

    /// The qualified name of the package whose source holds `loc`, and whether it is authored
    /// (from its source, as for [`Prepared::is_authored`]): what `meta.setting` reads by, the
    /// package of the call site, never that of the calling frame. `None` for a location in no
    /// module of the program (the caller then treats it as authored: no setting).
    #[must_use]
    pub fn call_site_package(&self, loc: ir::Loc) -> Option<(Arc<str>, bool)> {
        let (package, _) = self.modules.get(loc.module as usize)?;
        Some((Arc::clone(package), self.authored.contains(package)))
    }

    /// Whether `origin` enters a harness declared `@task` (an authored `@task` entry may use
    /// its own main conversation, chapter 07).
    pub(crate) fn is_task_entry(&self, origin: &crate::frame::FrameOrigin) -> bool {
        // Only as the evaluation's entry: a `@task` harness called as a plain harness (through
        // `meta.harness` or by name) is an ordinary authored frame.
        let crate::frame::FrameOrigin::Entry { package, key, .. } = origin else {
            return false;
        };
        self.task_entries
            .contains(&(Arc::clone(package), Arc::clone(key)))
    }

    /// The closure hash of the package named `package` (`authored:session/vote`), if the
    /// program holds it.
    #[must_use]
    pub fn closure_hash(&self, package: &str) -> Option<[u8; 32]> {
        self.closures
            .iter()
            .find(|(name, _)| &**name == package)
            .map(|(_, h)| *h)
    }

    /// Every item that can be looked up with [`Prepared::find`]: `(module path, name)`, in
    /// module and source order.
    #[must_use]
    pub fn item_names(&self) -> Vec<(String, String)> {
        let mut names: Vec<((String, String), u32)> =
            self.by_name.iter().map(|(k, v)| (k.clone(), *v)).collect();
        names.sort_by_key(|(_, v)| *v);
        names.into_iter().map(|(k, _)| k).collect()
    }

    /// A value of the prelude enum `enum_name` (`PermissionMode`, `Effort`, `StepStatus`,
    /// `PendingKind`, ...): its variant `variant`, with `payload` for a variant that has one.
    /// This is how a host builds the enum fields of an engine read's answer (`session.info`'s
    /// `mode` and `effort`, `session.plan`'s step `status`, `context.pending`'s `kind`): an
    /// enum value is the program's own (by its prepared index), so text in its place matches
    /// no variant. Every prelude enum is in every prepared program.
    ///
    /// A payload is a record (as [`Value::record`] builds) of the fields the variant declares.
    /// As in a record literal (which the checker refuses otherwise), an optional field may be
    /// left out and is then absent (`none`); every other declared field must be given. The host
    /// is responsible for the fields' types, as for every other answer.
    ///
    /// # Errors
    ///
    /// `Fault::Invalid` for an enum the prelude does not declare, a variant the enum lacks, a
    /// payload given to a unit variant or missing from one that has a payload, or a payload
    /// that is not a record, has a field the variant does not declare or leaves out a field
    /// that is not optional.
    pub fn enum_value(
        &self,
        enum_name: &str,
        variant: &str,
        payload: Option<Value>,
    ) -> Result<Value, crate::value::Fault> {
        let e = self
            .rt
            .prelude_enums
            .get(enum_name)
            .copied()
            .ok_or_else(|| {
                crate::value::Fault::Invalid(format!("the prelude has no enum `{enum_name}`"))
            })?;
        self.variant_value(e, variant, payload)
    }

    /// A value of the enum at index `e` (see [`Prepared::enum_value`], whose checks it makes):
    /// also how a tape restores a recorded variant.
    pub(crate) fn variant_value(
        &self,
        e: u32,
        variant: &str,
        payload: Option<Value>,
    ) -> Result<Value, crate::value::Fault> {
        use crate::value::Fault;
        let en = self
            .enums
            .get(e as usize)
            .ok_or_else(|| Fault::Invalid(format!("no enum at index {e}")))?;
        let enum_name = &*en.name;
        let i = en
            .variant(variant)
            .ok_or_else(|| Fault::Invalid(format!("`{enum_name}` has no variant `{variant}`")))?;
        let heap = crate::heap::Heap::unmetered();
        let weight = self.variant_weight(e, i);
        let payload = match (self.layout_of(e, i), payload) {
            (None, None) => None,
            (None, Some(_)) => {
                return Err(Fault::Invalid(format!(
                    "`{enum_name}.{variant}` has no payload"
                )));
            }
            (Some(_), None) => {
                return Err(Fault::Invalid(format!(
                    "`{enum_name}.{variant}` needs a payload"
                )));
            }
            (Some(layout), Some(given)) => {
                let crate::value::Repr::Record(r) = &given.repr else {
                    return Err(Fault::Invalid(format!(
                        "`{enum_name}.{variant}`'s payload must be a record"
                    )));
                };
                if let Some(extra) = r.layout.names.iter().find(|n| !layout.names.contains(n)) {
                    return Err(Fault::Invalid(format!(
                        "`{enum_name}.{variant}` has no field `{extra}`"
                    )));
                }
                // A declared field left out must be optional, as in a record literal.
                let declared = en.variants[i as usize].payload_ty.and_then(|t| {
                    match self.types.get(t as usize) {
                        Some(ir::Type::Record(fields)) => Some(fields),
                        _ => None,
                    }
                });
                if let Some(missing) = declared
                    .into_iter()
                    .flatten()
                    .find(|f| !f.optional && !r.layout.names.iter().any(|n| **n == *f.name))
                {
                    return Err(Fault::Invalid(format!(
                        "`{enum_name}.{variant}` needs its field `{}`",
                        missing.name
                    )));
                }
                let items = layout
                    .names
                    .iter()
                    .map(|n| given.field(n).unwrap_or_else(Value::none))
                    .collect();
                let rec = Value::new_record(&heap, Arc::clone(layout), items)?;
                Some(rec.with_labels(given.labels()))
            }
        };
        Value::new_variant(&heap, e, i, weight, payload)
    }

    /// The item called `name` in the module at `path` (of any package), if it is a function
    /// or constant the evaluator can run. When several packages have an item at the same path
    /// and name (a selected package and a package it imports, each with `main.ratio::turn`),
    /// which one this finds is unspecified: a host selecting an entry uses
    /// [`Prepared::find_root`] (or [`Prepared::find_in`]).
    #[must_use]
    pub fn find(&self, path: &str, name: &str) -> Option<Entry> {
        self.by_name
            .get(&(path.to_owned(), name.to_owned()))
            .map(|&i| Entry(i))
    }

    /// As [`Prepared::find`], in the package called `package`: what a program of several
    /// packages that share a module path needs (each has its own `main.ratio`).
    #[must_use]
    pub fn find_in(&self, package: &str, path: &str, name: &str) -> Option<Entry> {
        self.by_package
            .get(&(package.to_owned(), path.to_owned(), name.to_owned()))
            .map(|&i| Entry(i))
    }

    /// The package the program was loaded for (`user:app`, `std:emperor`): the first package of
    /// the load, whose entries a host selected. `None` for an empty program.
    #[must_use]
    pub fn root_package(&self) -> Option<&str> {
        self.root.as_deref()
    }

    /// As [`Prepared::find`], in the [root package](Prepared::root_package) only: the selected
    /// package's own entry, never a same-named item of a package it imports.
    #[must_use]
    pub fn find_root(&self, path: &str, name: &str) -> Option<Entry> {
        self.find_in(self.root.as_deref()?, path, name)
    }

    /// Whether the machine takes its fast paths: direct evaluation of simple callbacks,
    /// the frame credit, tuple-free map loops and in-place updates of a local's
    /// own list or map. Values, labels, errors and steps are the same either way; the
    /// heap's live total may run ahead by at most the frame credit's slack (in-place updates add nothing:
    /// their charges are the copy's).
    #[must_use]
    pub fn fast_paths(&self) -> bool {
        self.fast
    }

    /// Turns the fast paths on or off, for tests that compare them with the general walk
    /// (before the program is shared: `Arc::get_mut` on what [`prepare`] returned).
    #[doc(hidden)]
    pub fn set_fast_paths(&mut self, on: bool) {
        self.fast = on;
    }

    pub(crate) fn node(&self, id: NodeId) -> &PNode {
        &self.nodes[id as usize]
    }

    /// The length of a variant's name as a rendering writes it (its weight as a value).
    pub(crate) fn variant_weight(&self, enum_: u32, index: u32) -> u32 {
        self.enums
            .get(enum_ as usize)
            .and_then(|e| e.variants.get(index as usize))
            .map_or(0, |v| u32::try_from(v.json.len()).unwrap_or(u32::MAX))
    }

    pub(crate) fn layout_of(&self, enum_: u32, index: u32) -> Option<&Arc<Layout>> {
        self.enums
            .get(enum_ as usize)?
            .variants
            .get(index as usize)?
            .payload
            .as_ref()
    }
}

/// An item to start an evaluation at (see [`Prepared::find`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry(pub(crate) u32);

/// Prepares a lowered program.
///
/// # Errors
///
/// When the program lacks the prelude enums (a lowering bug) or is too deep for the stack.
pub fn prepare(program: &ir::Program) -> Result<Arc<Prepared>, PrepareError> {
    crate::stack::run(|max_depth| prepare_on(program, max_depth))
        .unwrap_or(Err(PrepareError::TooDeep))
        .map(Arc::new)
}

/// The fast paths are on, except in a debug build run with `RATIO_FAST_PATHS=off` (how the
/// test suites run against the general walk).
fn fast_paths_default() -> bool {
    !(cfg!(debug_assertions) && std::env::var("RATIO_FAST_PATHS").is_ok_and(|v| v == "off"))
}

fn layout_from(types: &[ir::Type], ty: u32) -> Arc<Layout> {
    let names = match types.get(ty as usize) {
        Some(ir::Type::Record(fields)) => {
            fields.iter().map(|f| Arc::from(f.name.as_str())).collect()
        }
        _ => Box::default(),
    };
    Arc::new(Layout { names })
}

#[allow(
    clippy::too_many_lines,
    reason = "builds each table of the prepared package in turn, one block per table"
)]
fn prepare_on(program: &ir::Program, max_depth: usize) -> Result<Prepared, PrepareError> {
    let enums: Vec<PEnum> = program
        .enums
        .iter()
        .map(|e| PEnum {
            name: Arc::from(e.name.as_str()),
            params: e.params.clone(),
            unit_only: e.unit_only(),
            variants: e
                .variants
                .iter()
                .map(|v| PVariant {
                    name: Arc::from(v.name.as_str()),
                    json: Arc::from(ratio_check::snake_case(&v.name).as_str()),
                    payload: v.payload.map(|t| layout_from(&program.types, t)),
                    payload_ty: v.payload,
                })
                .collect(),
        })
        .collect();
    let find = |name: &'static str| {
        program
            .enums
            .iter()
            .position(|e| e.origin == "prelude" && e.name == name)
            .and_then(|i| u32::try_from(i).ok())
            .ok_or(PrepareError::MissingRuntime(name))
    };
    let rt = Runtime {
        error_kind: find("ErrorKind")?,
        budget_kind: find("BudgetKind")?,
        denied_by: find("DeniedBy")?,
        result: find("Result")?,
        diff_op: find("DiffOp")?,
        json_type: find("JsonType")?,
        violation: Arc::new(Layout {
            names: ["message", "pointer"].into_iter().map(Arc::from).collect(),
        }),
        error: Arc::new(Layout {
            names: ["data", "kind", "message", "site"]
                .into_iter()
                .map(Arc::from)
                .collect(),
        }),
        site: Arc::new(Layout {
            names: ["column", "file", "frame", "line"]
                .into_iter()
                .map(Arc::from)
                .collect(),
        }),
        prelude_enums: program
            .enums
            .iter()
            .enumerate()
            .filter(|(_, e)| e.origin == "prelude")
            .filter_map(|(i, e)| Some((e.name.clone(), u32::try_from(i).ok()?)))
            .collect(),
    };
    let mut p = Preparer {
        program,
        out: Prepared {
            nodes: Vec::new(),
            pats: Vec::new(),
            funcs: Vec::new(),
            items: Vec::new(),
            prompts: Vec::new(),
            enums,
            types: program.types.clone(),
            modules: program
                .modules
                .iter()
                .map(|m| (Arc::from(m.package.as_str()), Arc::from(m.path.as_str())))
                .collect(),
            hashes: program
                .modules
                .iter()
                .map(|m| {
                    program
                        .packages
                        .iter()
                        .find(|pk| pk.name == m.package)
                        .map_or([0; 32], |pk| pk.hash)
                })
                .collect(),
            closures: {
                let mut c: Vec<LoadedPackage> = program
                    .packages
                    .iter()
                    .map(|pk| (Arc::from(pk.name.as_str()), pk.closure_hash))
                    .collect();
                c.sort();
                c
            },
            signatures: HashMap::new(),
            authored: program
                .packages
                .iter()
                .filter(|pk| pk.authored)
                .map(|pk| Arc::from(pk.name.as_str()))
                .collect(),
            task_entries: std::collections::HashSet::new(),
            rt,
            by_name: HashMap::new(),
            by_package: HashMap::new(),
            root: program.packages.first().map(|pk| pk.name.clone()),
            states: HashMap::new(),
            digests: std::sync::Mutex::new(HashMap::new()),
            in_place: HashMap::new(),
            fast: fast_paths_default(),
        },
        item_index: HashMap::new(),
        depth: 0,
        max_depth,
        too_deep: false,
    };
    // Number the items first, so references resolve whatever their order.
    for (mi, m) in program.modules.iter().enumerate() {
        for (ii, item) in m.items.iter().enumerate() {
            if item.is_some() {
                let index = u32::try_from(p.item_index.len()).unwrap_or(u32::MAX);
                p.item_index.insert(
                    ir::ItemId {
                        module: u32::try_from(mi).unwrap_or(u32::MAX),
                        item: u32::try_from(ii).unwrap_or(u32::MAX),
                    },
                    index,
                );
            }
        }
    }
    for (mi, m) in program.modules.iter().enumerate() {
        for item in m.items.iter().flatten() {
            let module = u32::try_from(mi).unwrap_or(u32::MAX);
            let name: Arc<str> = Arc::from(item.name.as_str());
            let kind = match &item.kind {
                ir::ItemKind::Fn(f) => PItemKind::Func(p.func(f, FuncKind::Fn, Arc::clone(&name))),
                ir::ItemKind::Harness { func, config } => {
                    let f = p.func(func, FuncKind::Harness, Arc::clone(&name));
                    let config = config.as_ref().map(|c| p.config_expr(c));
                    p.out.funcs[f as usize].config = config;
                    PItemKind::Func(f)
                }
                ir::ItemKind::Prompt(f) => {
                    PItemKind::Func(p.func(f, FuncKind::Prompt, Arc::clone(&name)))
                }
                ir::ItemKind::Const { value, slots } => PItemKind::Const {
                    node: p.expr(value),
                    slots: *slots,
                },
                ir::ItemKind::State { value, slots } => PItemKind::State {
                    node: p.expr(value),
                    slots: *slots,
                },
            };
            let index = u32::try_from(p.out.items.len()).unwrap_or(u32::MAX);
            if matches!(kind, PItemKind::State { .. }) {
                p.out.states.insert(Arc::from(m.package.as_str()), index);
            }
            p.out
                .by_name
                .insert((m.path.clone(), item.name.clone()), index);
            p.out.by_package.insert(
                (m.package.clone(), m.path.clone(), item.name.clone()),
                index,
            );
            let _ = module;
            p.out.items.push(PItem { kind });
        }
    }
    for sig in &program.signatures {
        if let Some(&index) = p.item_index.get(&sig.item) {
            p.out.signatures.insert(index, sig.clone());
        }
        let module = program.modules.get(sig.item.module as usize);
        let item = module.and_then(|m| m.items.get(sig.item.item as usize)?.as_ref());
        if let (Some(m), Some(item)) = (module, item)
            && sig.entry.as_deref() == Some("task")
        {
            p.out.task_entries.insert((
                Arc::from(m.package.as_str()),
                Arc::from(format!("{}::{}", m.path, item.name)),
            ));
        }
    }
    if p.too_deep {
        return Err(PrepareError::TooDeep);
    }
    let mut out = p.out;
    let fast: Vec<Option<FastBody>> = out.funcs.iter().map(|f| fast_body(&out, f)).collect();
    for (f, body) in out.funcs.iter_mut().zip(fast) {
        f.fast = body;
    }
    out.in_place = in_place_calls(&out);
    Ok(out)
}

struct Preparer<'a> {
    program: &'a ir::Program,
    out: Prepared,
    item_index: HashMap<ir::ItemId, u32>,
    depth: usize,
    max_depth: usize,
    too_deep: bool,
}

fn lit_value(l: &ir::Lit) -> Value {
    match l {
        ir::Lit::Unit => Value::unit(),
        ir::Lit::None => Value::none(),
        ir::Lit::Bool(b) => Value::bool(*b),
        ir::Lit::Int(i) => Value::int(*i),
        ir::Lit::Float(f) => Value::float(*f),
        ir::Lit::Duration(d) => Value::duration(*d),
        ir::Lit::Money(m) => Value::money(*m),
        ir::Lit::Str(s) => Value::text(s),
    }
}

impl Preparer<'_> {
    fn push(&mut self, kind: PKind, e: &ir::Expr) -> NodeId {
        let id = u32::try_from(self.out.nodes.len()).unwrap_or(u32::MAX);
        self.out.nodes.push(PNode {
            kind,
            loc: e.loc,
            site: e.id,
        });
        id
    }

    fn item(&self, id: ir::ItemId) -> Option<u32> {
        self.item_index.get(&id).copied()
    }

    fn func(&mut self, f: &ir::Func, kind: FuncKind, name: Arc<str>) -> u32 {
        let params = f
            .params
            .iter()
            .map(|p| {
                (
                    self.pat(&p.pattern),
                    p.default.as_ref().map(|d| self.expr(d)),
                )
            })
            .collect();
        let body = self.expr(&f.body);
        let id = u32::try_from(self.out.funcs.len()).unwrap_or(u32::MAX);
        self.out.funcs.push(PFunc {
            params,
            slots: f.slots,
            captures: f.captures.clone().into_boxed_slice(),
            body,
            kind,
            name,
            config: None,
            fast: None,
        });
        id
    }

    fn exprs(&mut self, xs: &[ir::Expr]) -> Box<[NodeId]> {
        xs.iter().map(|x| self.expr(x)).collect()
    }

    #[allow(clippy::too_many_lines, reason = "one arm per kind of node")]
    /// Enters one level of the tree; `false` (and the preparation refused) beyond the bound.
    fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > self.max_depth {
            self.too_deep = true;
        }
        !self.too_deep
    }

    fn expr(&mut self, e: &ir::Expr) -> NodeId {
        let id = if self.enter() {
            self.expr_inner(e)
        } else {
            self.push(PKind::Unsupported("nested too deeply"), e)
        };
        self.depth -= 1;
        id
    }

    #[allow(
        clippy::too_many_lines,
        reason = "a match with one arm per kind of expression"
    )]
    fn expr_inner(&mut self, e: &ir::Expr) -> NodeId {
        use ir::ExprKind as E;
        let kind = match &e.kind {
            E::Lit(l) => PKind::Const(lit_value(l)),
            E::Local(s) => PKind::Local(*s),
            E::Item(id) => match self.item(*id) {
                Some(i) => PKind::Item(i),
                None => PKind::Unsupported("a reference to an item that was not lowered"),
            },
            E::Builtin(name) => match builtins::lookup(name) {
                Some(b) => PKind::Builtin(b),
                None => PKind::Unsupported("a built-in function value a later stage implements"),
            },
            E::Concat(xs) => PKind::Concat(self.exprs(xs)),
            E::Show { value, spec } => {
                let v = self.expr(value);
                PKind::Show(v, spec.as_deref().map(Arc::from))
            }
            E::Tuple(xs) => PKind::Tuple(self.exprs(xs)),
            E::List(items) => PKind::List(
                items
                    .iter()
                    .map(|i| match i {
                        ir::ListItem::One(x) => (false, self.expr(x)),
                        ir::ListItem::Spread(x) => (true, self.expr(x)),
                    })
                    .collect(),
            ),
            E::Record { parts, ty } => {
                // The record type's fields, and any written field it lacks (a configuration
                // record's type is synthesised from what is written).
                let mut names: Vec<Arc<str>> = layout_from(&self.program.types, *ty).names.to_vec();
                for part in parts {
                    if let ir::RecordPart::Field(n, _) = part
                        && !names.iter().any(|x| &**x == n.as_str())
                    {
                        names.push(Arc::from(n.as_str()));
                    }
                }
                names.sort();
                let layout = Arc::new(Layout {
                    names: names.into_boxed_slice(),
                });
                let parts = parts
                    .iter()
                    .filter_map(|part| match part {
                        ir::RecordPart::Field(n, x) => {
                            let v = self.expr(x);
                            let slot = layout.index(n)?;
                            Some(PPart::Field(u32::try_from(slot).ok()?, v))
                        }
                        ir::RecordPart::Spread(x) => Some(PPart::Spread(self.expr(x))),
                    })
                    .collect();
                PKind::Record { layout, parts }
            }
            E::Map(entries) => PKind::Map(
                entries
                    .iter()
                    .map(|(k, x)| (Value::text(k), self.expr(x)))
                    .collect(),
            ),
            E::Variant {
                enum_,
                index,
                payload,
            } => PKind::Variant {
                enum_: *enum_,
                index: *index,
                payload: payload.as_ref().map(|x| self.expr(x)),
            },
            E::Block(stmts) => PKind::Block(stmts.iter().map(|s| self.stmt(s)).collect()),
            E::Unary(op, x) => PKind::Unary(*op, self.expr(x)),
            E::Binary(op, a, b) => {
                let a = self.expr(a);
                PKind::Binary(*op, a, self.expr(b))
            }
            E::And(a, b) => {
                let a = self.expr(a);
                PKind::And(a, self.expr(b))
            }
            E::Or(a, b) => {
                let a = self.expr(a);
                PKind::Or(a, self.expr(b))
            }
            E::Coalesce(a, b) => {
                let a = self.expr(a);
                PKind::Coalesce(a, self.expr(b))
            }
            E::Is {
                value,
                enum_,
                index,
            } => PKind::Is(self.expr(value), *enum_, *index),
            E::Call {
                callee: ir::Callee::Builtin(name),
                args,
                order,
                type_args,
            } if crate::control::scheduled(name) => PKind::Effect {
                // `par_fold` and `memo` are pure but need the frame, the branch and an
                // occurrence: the interpreter runs them as its own effects.
                name: Arc::from(name.as_str()),
                args: self.exprs(args),
                order: order.clone().into_boxed_slice(),
                type_args: type_args.clone().into_boxed_slice(),
            },
            E::Call {
                callee,
                args,
                order,
                type_args,
            } => {
                let callee = match callee {
                    ir::Callee::Item(id) => match self.item(*id) {
                        Some(i) => PCallee::Item(i),
                        None => PCallee::Missing(Arc::from("an item that was not lowered")),
                    },
                    ir::Callee::Builtin(name) => match builtins::lookup(name) {
                        Some(b) => PCallee::Builtin(b),
                        None => PCallee::Missing(Arc::from(name.as_str())),
                    },
                    ir::Callee::Value(f) => PCallee::Value(self.expr(f)),
                };
                PKind::Call {
                    callee,
                    args: self.exprs(args),
                    order: order.clone().into_boxed_slice(),
                    type_args: type_args.clone().into_boxed_slice(),
                    config: None,
                }
            }
            E::Effect {
                builtin,
                args,
                order,
                type_args,
            } => PKind::Effect {
                name: Arc::from(builtin.as_str()),
                args: self.exprs(args),
                order: order.clone().into_boxed_slice(),
                type_args: type_args.clone().into_boxed_slice(),
            },
            E::Field { object, name } => PKind::Field(self.expr(object), Arc::from(name.as_str())),
            E::OptChain { object, slot, then } => {
                let o = self.expr(object);
                PKind::OptChain(o, *slot, self.expr(then))
            }
            E::Index { object, index } => {
                let o = self.expr(object);
                PKind::Index(o, self.expr(index))
            }
            E::If { cond, then, else_ } => {
                let c = self.expr(cond);
                let t = self.expr(then);
                PKind::If(c, t, else_.as_ref().map(|x| self.expr(x)))
            }
            E::IfLet {
                pattern,
                value,
                unwrap,
                then,
                else_,
            } => {
                let pat = self.pat(pattern);
                let value = self.expr(value);
                let then = self.expr(then);
                PKind::IfLet {
                    pat,
                    value,
                    unwrap: *unwrap,
                    then,
                    else_: else_.as_ref().map(|x| self.expr(x)),
                }
            }
            E::Match { scrutinee, arms } => {
                let s = self.expr(scrutinee);
                PKind::Match(s, self.arms(arms))
            }
            E::For {
                pattern,
                iter,
                body,
            } => {
                let pat = self.pat(pattern);
                let iter = self.expr(iter);
                PKind::For(pat, iter, self.expr(body))
            }
            E::While { cond, body } => {
                let c = self.expr(cond);
                PKind::While(c, self.expr(body))
            }
            E::WhileLet {
                pattern,
                value,
                unwrap,
                body,
            } => {
                let pat = self.pat(pattern);
                let value = self.expr(value);
                PKind::WhileLet {
                    pat,
                    value,
                    unwrap: *unwrap,
                    body: self.expr(body),
                }
            }
            E::Loop(b) => PKind::Loop(self.expr(b)),
            E::Repeat { count, body } => {
                let c = self.expr(count);
                PKind::Repeat(c, self.expr(body))
            }
            E::Break(x) => PKind::Break(x.as_ref().map(|x| self.expr(x))),
            E::Continue => PKind::Continue,
            E::Return(x) => PKind::Return(x.as_ref().map(|x| self.expr(x))),
            E::Raise(x) => PKind::Raise(self.expr(x)),
            E::Try { body, catch } => {
                let b = self.expr(body);
                let c = match catch {
                    ir::Catch::Arms(arms) => PCatch::Arms(self.arms(arms)),
                    ir::Catch::Bind(slot, x) => PCatch::Bind(*slot, self.expr(x)),
                };
                PKind::Try(b, c)
            }
            E::Closure(f) => PKind::Closure(self.func(f, FuncKind::Closure, Arc::from("closure"))),
            E::Prompt(parts) => PKind::Prompt(self.prompt(parts)),
            E::Par(xs) => PKind::Par(self.exprs(xs)),
            E::Race(xs) => PKind::Race(self.exprs(xs)),
            E::WithTimeout {
                duration,
                body,
                else_,
            } => {
                let d = self.expr(duration);
                let b = self.expr(body);
                PKind::Timeout(d, b, else_.as_ref().map(|e| self.expr(e)))
            }
            E::With { config, body } => {
                let c = self.config_expr(config);
                PKind::With(c, self.expr(body))
            }
            E::Override { call, config } => {
                let c = self.expr(call);
                let cfg = self.config_expr(config);
                match &mut self.out.nodes[c as usize].kind {
                    PKind::Call { config, .. } => {
                        *config = Some(cfg);
                        PKind::Override(c)
                    }
                    _ => PKind::Unsupported("overrides on something other than a harness call"),
                }
            }
            E::ToolName(n) => PKind::ToolName(Value::tool(crate::value::Str::plain(n))),
            // A `ToolSet` record is built from its written fields only: one with a spread is
            // refused (`C0047`) rather than opened with the spread's tools dropped.
            E::ToolSet(x) => match &x.kind {
                E::Record { parts, .. }
                    if parts.iter().any(|p| matches!(p, ir::RecordPart::Spread(_))) =>
                {
                    PKind::Invalid("a spread in a `ToolSet` record (the checker refuses it)")
                }
                _ => PKind::ToolSet(self.expr(x)),
            },
        };
        self.push(kind, e)
    }

    /// A configuration record (declared, override or block). One with a spread is refused
    /// (`C0047`): its record is built from the written fields only, so a spread would drop
    /// what it brings in (a narrower `budget` or `sees`) without a word.
    fn config_expr(&mut self, e: &ir::Expr) -> NodeId {
        if let ir::ExprKind::Record { parts, .. } = &e.kind
            && parts.iter().any(|x| matches!(x, ir::RecordPart::Spread(_)))
        {
            return self.push(
                PKind::Invalid("a spread in a configuration record (the checker refuses it)"),
                e,
            );
        }
        self.expr(e)
    }

    fn arms(&mut self, arms: &[ir::Arm]) -> Box<[PArm]> {
        arms.iter()
            .map(|a| PArm {
                pat: self.pat(&a.pattern),
                guard: a.guard.as_ref().map(|g| self.expr(g)),
                body: self.expr(&a.body),
            })
            .collect()
    }

    fn stmt(&mut self, s: &ir::Stmt) -> PStmt {
        match s {
            ir::Stmt::Let { pattern, value } => {
                let v = self.expr(value);
                PStmt::Let(self.pat(pattern), v)
            }
            ir::Stmt::Var { slot, value } => PStmt::Var(*slot, self.expr(value)),
            ir::Stmt::Assign {
                slot,
                path,
                op,
                value,
                loc,
            } => PStmt::Assign {
                slot: *slot,
                path: path
                    .iter()
                    .map(|p| match p {
                        ir::PlaceStep::Field(n) => PStep::Field(Arc::from(n.as_str())),
                        ir::PlaceStep::Index(x) => PStep::Index(self.expr(x)),
                    })
                    .collect(),
                op: *op,
                value: self.expr(value),
                loc: *loc,
            },
            ir::Stmt::Defer(x) => PStmt::Defer(self.expr(x)),
            ir::Stmt::Expr(x) => PStmt::Expr(self.expr(x)),
        }
    }

    fn prompt(&mut self, parts: &[ir::PromptPart]) -> u32 {
        if !self.enter() {
            self.depth -= 1;
            self.out.prompts.push(Box::default());
            return u32::try_from(self.out.prompts.len() - 1).unwrap_or(u32::MAX);
        }
        let id = self.prompt_inner(parts);
        self.depth -= 1;
        id
    }

    fn prompt_inner(&mut self, parts: &[ir::PromptPart]) -> u32 {
        let list: Box<[PPrompt]> = parts
            .iter()
            .map(|p| match p {
                ir::PromptPart::Section(kind, xs) => PPrompt::Section(*kind, self.exprs(xs)),
                ir::PromptPart::Format(t, ty) => PPrompt::Format(Arc::from(t.as_str()), *ty),
                ir::PromptPart::If { cond, then, else_ } => {
                    let c = self.expr(cond);
                    let t = self.prompt(then);
                    PPrompt::If(c, t, self.prompt(else_))
                }
                ir::PromptPart::For {
                    pattern,
                    iter,
                    body,
                } => {
                    let pat = self.pat(pattern);
                    let iter = self.expr(iter);
                    PPrompt::For(pat, iter, self.prompt(body))
                }
            })
            .collect();
        let id = u32::try_from(self.out.prompts.len()).unwrap_or(u32::MAX);
        self.out.prompts.push(list);
        id
    }

    fn pat(&mut self, p: &ir::Pattern) -> PatId {
        let id = if self.enter() {
            self.pat_inner(p)
        } else {
            self.out.pats.push(PPat::Wild);
            u32::try_from(self.out.pats.len() - 1).unwrap_or(u32::MAX)
        };
        self.depth -= 1;
        id
    }

    fn pat_inner(&mut self, p: &ir::Pattern) -> PatId {
        let pat = match p {
            ir::Pattern::Wild => PPat::Wild,
            ir::Pattern::Bind { slot, sub } => PPat::Bind(*slot, sub.as_ref().map(|q| self.pat(q))),
            ir::Pattern::Lit(l) => PPat::Lit(lit_value(l)),
            ir::Pattern::Variant {
                enum_,
                index,
                fields,
            } => PPat::Variant(*enum_, *index, fields.as_ref().map(|rp| self.rec_pat(rp))),
            ir::Pattern::Tuple(ps) => PPat::Tuple(ps.iter().map(|q| self.pat(q)).collect()),
            ir::Pattern::List {
                before,
                rest,
                after,
            } => PPat::List {
                before: before.iter().map(|q| self.pat(q)).collect(),
                rest: *rest,
                after: after.iter().map(|q| self.pat(q)).collect(),
            },
            ir::Pattern::Record(rp) => PPat::Record(self.rec_pat(rp)),
            ir::Pattern::Or(ps) => PPat::Or(ps.iter().map(|q| self.pat(q)).collect()),
        };
        let id = u32::try_from(self.out.pats.len()).unwrap_or(u32::MAX);
        self.out.pats.push(pat);
        id
    }

    fn rec_pat(&mut self, rp: &ir::RecordPat) -> PRecPat {
        PRecPat {
            fields: rp
                .fields
                .iter()
                .map(|(n, q)| (Arc::from(n.as_str()), self.pat(q)))
                .collect(),
        }
    }
}
