//! Lowering: the checked syntax tree and the checker's side tables to the Core IR.
//!
//! The checker leaves what each name, call, pattern and literal means in tables keyed by
//! source span ([`ratio_check::ModuleTable`]); lowering walks the same tree, reads those
//! tables, and builds the IR. Only a clean check is lowered: a node the tables do not describe
//! is an internal error ([`LowerError`]), never a guess. The walk is recursive and the parser
//! bounds the tree's depth, so it runs on a large stack (as the checker does) with its own
//! depth bound.

use std::collections::HashMap;
use std::sync::OnceLock;

use ratio_check::{Checked, EnumId, Key, LocalId, ModuleTable, Origin, PatRes, TypeId};
use ratio_names::{Loaded, ModuleId};
use ratio_syntax::Span;
use ratio_syntax::ast::{self};

use crate::ir::{Expr, ExprKind, Loc, Module, Package, Program, Type};

mod call;
mod expr;
mod items;
mod pattern;
mod prompt;
mod sugar;
mod types;

/// Why a program could not be lowered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LowerError {
    /// The check reported errors (or the load did): only clean programs are lowered.
    NotClean,
    /// The tree is nested deeper than the lowering follows (only when no large stack could be
    /// started).
    TooDeep,
    /// The checker's tables do not describe a node: a bug in the checker or here.
    Internal(String),
}

impl std::fmt::Display for LowerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LowerError::NotClean => f.write_str("only a cleanly checked program can be lowered"),
            LowerError::TooDeep => f.write_str("the program is nested too deeply to lower"),
            LowerError::Internal(m) => write!(f, "internal lowering error: {m}"),
        }
    }
}

impl std::error::Error for LowerError {}

type Res_<T> = Result<T, LowerError>;

fn internal<T>(what: impl Into<String>) -> Res_<T> {
    Err(LowerError::Internal(what.into()))
}

/// The prelude enums the interpreter builds values of itself (errors and results).
pub const RUNTIME_ENUMS: [&str; 25] = [
    "ErrorKind",
    "BudgetKind",
    "DeniedBy",
    "Result",
    "JsonType",
    "DiffOp",
    // Stage 12's `model` and `think` built-ins build these.
    "Fold",
    "StopReason",
    "StreamStop",
    "Role",
    "Winner",
    "VerificationStatus",
    "SearchStop",
    "ConfidenceMethod",
    // Slice R's `model.cascade` builds this.
    "CascadeStop",
    // Slice D's `Rated.mechanism` and `model.count_tokens` build these.
    "Mechanism",
    "CountMethod",
    // Slice C's `model.fit` builds this.
    "TrimHow",
    // Slice G2's `think.answer_from` builds these.
    "InsufficientWhy",
    "PassageAnswer",
    // Slice F's `formal.eval` builds a `Computed`'s `by`.
    "Evaluator",
    // `model.chat` builds a `ModelReply`, whose `finish` is one.
    "Finish",
    // Slice NL's `think.needs_lookup` builds a `LookupNeed`'s `why`.
    "LookupWhy",
    // Host API 5: a typed tool answer builds a `ToolResult`'s `outcome`.
    "Outcome",
    // `model.loop` builds a `LoopResult`, whose `stopped` is one.
    "LoopStop",
];

/// The prelude enums the frame readers (`meta.frame`, `meta.permissions`) build values of
/// (stage 10). Like [`RUNTIME_ENUMS`], they are in every program; the canonical form names only
/// the enums a package refers to, so they change no IR hash.
pub const FRAME_ENUMS: [&str; 5] = [
    "ModelRef",
    "PermissionMode",
    "Location",
    "ContextMode",
    "RuleAction",
];

/// Whether the built-in a program calls by `name` is pure (its table entry has `@pure`).
fn pure_builtins() -> &'static HashMap<String, bool> {
    static PURE: OnceLock<HashMap<String, bool>> = OnceLock::new();
    PURE.get_or_init(|| {
        ratio_check::builtin_rules()
            .into_iter()
            .map(|r| {
                let pure = r.attrs.iter().any(|a| a == "pure");
                (r.name, pure)
            })
            .collect()
    })
}

/// One function's frame while it is lowered.
#[derive(Default)]
struct Frame {
    slots: HashMap<LocalId, u32>,
    next: u32,
    captures: Vec<(u32, u32)>,
}

struct Lowerer<'a> {
    loaded: &'a Loaded,
    checked: &'a Checked,
    module: ModuleId,
    frames: Vec<Frame>,
    enums: HashMap<EnumId, u32>,
    type_ids: HashMap<TypeId, u32>,
    type_dedup: HashMap<Type, u32>,
    prog: Program,
    slot_tune_rules: Option<std::sync::Arc<ratio_check::obligation::SlotTuneRules>>,
    depth: usize,
    max_depth: usize,
    /// The lowered piped value of each enclosing method stage, taken by its receiver.
    stages: Vec<Option<Expr>>,
    /// Whether `test` blocks are lowered (the test overlay, [`lower_tests`]).
    tests: bool,
    /// Whether the current body belongs to a test overlay item.
    #[cfg(feature = "r6-token-pilot")]
    in_test_body: bool,
}

/// Lowers every module of a cleanly checked load.
///
/// # Errors
///
/// [`LowerError::NotClean`] when the load or the check has errors; [`LowerError::Internal`]
/// when the tables do not describe the tree (a bug).
pub fn lower(loaded: &Loaded, checked: &Checked) -> Result<Program, LowerError> {
    lower_with(loaded, checked, false)
}

/// Lowers every module of a cleanly checked load **with its tests** (slice T): each module's
/// `test "name" { … }` blocks become nullary functions of that module, in the slots the blocks
/// occupy by source index, marked [`Item::test`] (the **test overlay**). The packages' IR
/// hashes, closure hashes and every site id are those of [`lower`]: the canonical form skips
/// the overlay, whose nodes are numbered after every node of their package, and whose own
/// digest is [`Package::overlay_hash`].
///
/// # Errors
///
/// As [`lower`].
pub fn lower_tests(loaded: &Loaded, checked: &Checked) -> Result<Program, LowerError> {
    lower_with(loaded, checked, true)
}

fn lower_with(loaded: &Loaded, checked: &Checked, tests: bool) -> Result<Program, LowerError> {
    if !loaded.is_clean() || !checked.is_clean() {
        return Err(LowerError::NotClean);
    }
    let done = crate::stack::run(|max_depth| {
        let mut program = lower_on(loaded, checked, max_depth, tests)?;
        crate::canon::finish(&mut program, max_depth).ok_or(LowerError::TooDeep)?;
        crate::closure::finish(&mut program, loaded)
            .ok_or_else(|| LowerError::Internal("a package's closure".to_owned()))?;
        Ok(program)
    });
    done.unwrap_or(Err(LowerError::TooDeep))
}

fn lower_on(loaded: &Loaded, checked: &Checked, max_depth: usize, tests: bool) -> Res_<Program> {
    let mut l = Lowerer {
        tests,
        #[cfg(feature = "r6-token-pilot")]
        in_test_body: false,
        loaded,
        checked,
        module: ModuleId(0),
        frames: Vec::new(),
        enums: HashMap::new(),
        type_ids: HashMap::new(),
        type_dedup: HashMap::new(),
        prog: Program::default(),
        slot_tune_rules: checked.slot_tune_rules.clone(),
        depth: 0,
        max_depth,
        stages: Vec::new(),
    };
    // Every prelude enum, so the interpreter ([`RUNTIME_ENUMS`], [`FRAME_ENUMS`]) and a host
    // (answering an engine read such as `session.info`, whose fields hold them) can build its
    // values whether or not the program names it. The canonical form names only the enums a
    // package refers to, so this changes no IR hash.
    for (id, r) in checked.enum_items.iter().enumerate() {
        if r.origin == Origin::Std(0) {
            l.enum_index(EnumId(u32::try_from(id).unwrap_or(u32::MAX)))?;
        }
    }
    let mut packages: Vec<Package> = Vec::new();
    for (i, m) in loaded.modules.iter().enumerate() {
        l.lower_module(i, m)?;
        add_to_package(&mut packages, checked, i, m);
        l.prog.sources.push(crate::SourceModule {
            package: m.package.to_string(),
            path: m.path.to_string(),
            lite: ratio_check::dialect::is_lite_module(&m.ast),
            form: ratio_syntax::review(&m.ast),
        });
    }
    l.prog.packages = packages;
    let errors = l
        .prog
        .enums
        .iter()
        .find(|definition| definition.name == "ErrorKind")
        .map(|definition| {
            definition
                .variants
                .iter()
                .map(|variant| variant.name.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for signature in &mut l.prog.workflow_signatures {
        signature.errors.clone_from(&errors);
    }
    Ok(l.prog)
}

/// Records module `i` (`m`) in the package it belongs to, starting the package at its first.
fn add_to_package(
    packages: &mut Vec<Package>,
    checked: &Checked,
    i: usize,
    m: &ratio_names::LoadedModule,
) {
    let package = m.package.to_string();
    let index = u32::try_from(i).unwrap_or(u32::MAX);
    match packages.iter_mut().find(|p| p.name == package) {
        Some(p) => p.modules.push(index),
        None => packages.push(Package {
            guarantees: checked
                .guarantees
                .iter()
                .filter(|g| g.package == package)
                .map(ratio_check::Guarantee::ir_line)
                .collect(),
            name: package,
            modules: vec![index],
            hash: [0; 32],
            closure_hash: [0; 32],
            overlay_hash: [0; 32],
            authored: matches!(m.package.source, ratio_names::Source::Authored(_)),
        }),
    }
}

impl Lowerer<'_> {
    /// Lowers module `i` (`m`) and adds it to the program.
    fn lower_module(&mut self, i: usize, m: &ratio_names::LoadedModule) -> Res_<()> {
        self.module = ModuleId(i);
        let has_table = self
            .checked
            .table(ModuleId(i))
            .is_some_and(|t| !t.items.is_empty())
            || m.ast.items.is_empty();
        let mut items = Vec::with_capacity(m.ast.items.len());
        for (index, item) in m.ast.items.iter().enumerate() {
            items.push(if has_table {
                self.item(index, item)?
            } else {
                None
            });
            if has_table && let ast::ItemKind::Harness(decl) = &item.kind {
                self.signature(i, index, item, decl)?;
            }
        }
        self.prog.modules.push(Module {
            package: m.package.to_string(),
            path: m.path.to_string(),
            items,
            lite: ratio_check::dialect::is_lite_module(&m.ast),
        });
        Ok(())
    }

    fn table(&self) -> &ModuleTable {
        // A module without a table lowers no items, so this is reached only with one.
        &self.checked.tables[self.module.0]
    }

    fn loc(&self, span: Span) -> Loc {
        Loc {
            module: u32::try_from(self.module.0).unwrap_or(u32::MAX),
            line: span.line,
            col: span.col,
        }
    }

    fn enter(&mut self) -> Res_<()> {
        self.depth += 1;
        if self.depth > self.max_depth {
            return Err(LowerError::TooDeep);
        }
        Ok(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn expr_of(&self, kind: ExprKind, span: Span) -> Expr {
        Expr {
            kind,
            loc: self.loc(span),
            id: 0,
        }
    }

    // ---- frames and locals ----

    fn push_frame(&mut self) {
        self.frames.push(Frame::default());
    }

    /// The innermost open frame: the one place the "a frame is open while lowering a body"
    /// invariant is checked, as an internal error rather than a panic.
    fn frame(&mut self) -> Res_<&mut Frame> {
        match self.frames.last_mut() {
            Some(f) => Ok(f),
            None => internal("no frame is open"),
        }
    }

    /// Closes the innermost frame, which the matching `push_frame` opened.
    fn pop_frame(&mut self) -> Res_<Frame> {
        match self.frames.pop() {
            Some(f) => Ok(f),
            None => internal("no frame is open"),
        }
    }

    fn fresh_slot(&mut self) -> Res_<u32> {
        let f = self.frame()?;
        let s = f.next;
        f.next += 1;
        Ok(s)
    }

    /// Declares a local of the current frame.
    fn declare(&mut self, id: LocalId) -> Res_<u32> {
        let slot = self.fresh_slot()?;
        self.frame()?.slots.insert(id, slot);
        Ok(slot)
    }

    /// The slot of local `id` in frame `level`, capturing it from enclosing frames if needed.
    fn slot_in(&mut self, level: usize, id: LocalId) -> Res_<u32> {
        if let Some(&s) = self.frames[level].slots.get(&id) {
            return Ok(s);
        }
        if level == 0 {
            return internal(format!("local {} is not in scope", id.0));
        }
        let outer = self.slot_in(level - 1, id)?;
        let f = &mut self.frames[level];
        let own = f.next;
        f.next += 1;
        f.slots.insert(id, own);
        f.captures.push((outer, own));
        Ok(own)
    }

    fn local(&mut self, id: LocalId) -> Res_<u32> {
        let level = self.frames.len() - 1;
        self.slot_in(level, id)
    }

    fn bound_at(&mut self, span: Span) -> Res_<u32> {
        match self.table().patterns.get(&Key::from(span)) {
            Some(PatRes::Bind(id)) => {
                let id = *id;
                self.declare(id)
            }
            _ => internal(format!("no binding recorded at {}:{}", span.line, span.col)),
        }
    }
}
