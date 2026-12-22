//! The checker's state, its passes over the items, type expressions and name lookup.
//!
//! The passes, over every checked module and the built-in sources:
//!
//! 1. **Declare**: each enum gets an [`EnumId`] and its parameters, so declarations may refer
//!    to each other in any order (enums are nominal, so recursion through an enum is fine).
//! 2. **Payloads**: each enum's variant payloads are lowered; type aliases are lowered on first
//!    use, with a cycle check (`C0018`).
//! 3. **Signatures**: each function, harness and prompt declaration gets its signature.
//! 4. **Bodies**: constants (also on first use, when unannotated), `state`, harness
//!    configurations and bodies, functions, prompts and tests (see `expr`).
//! 5. **Effects**: which functions are pure, and whether constant expressions call anything
//!    that is not (`C0016`), and constant cycles (`C0017`) (see `effects`).

use std::collections::HashMap;
use std::rc::Rc;

use ratio_names::{Loaded, ModuleId};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Ident, ItemKind};

use crate::builtins::{self, Traits};
use crate::diag::{Code, Diagnostic};
use crate::effects::EffectLog;
use crate::relate::Memo;
use crate::tables::{ItemRef, Key, ModuleTable, Origin};
use crate::types::{EnumId, ParamId, TypeId, Types};

mod declare;
mod lower;
mod names;
mod slots;

/// A parsed built-in source and its names.
pub(crate) struct StdModule {
    pub(crate) name: &'static str,
    pub(crate) module: ast::Module,
    pub(crate) scope: HashMap<String, usize>,
    /// The joined source the module was parsed from (its spans index it).
    pub(crate) source: String,
}

/// The built-in sources, parsed once per check.
pub(crate) fn std_modules(internal: &mut Vec<String>) -> Vec<StdModule> {
    std_modules_with(internal, &[])
}

/// [`std_modules`] with further tables after the built-in ones (tests only).
pub(crate) fn std_modules_with(
    internal: &mut Vec<String>,
    extra: &[(&'static str, &'static str)],
) -> Vec<StdModule> {
    let tables = std::iter::once(("prelude", builtins::PRELUDE))
        .chain(builtins::MODULES.iter().copied())
        .chain(std::iter::once(("prelude", builtins::FRAME_PRELUDE)))
        .chain(builtins::FRAME_MODULES.iter().copied())
        .chain(extra.iter().copied());
    std_modules_from(tables, internal)
}

/// The modules of these tables. A module may be given in more than one table (the frames
/// block adds to `control`, `meta` and the prelude): its sources are joined, in table order.
pub(crate) fn std_modules_from(
    tables: impl Iterator<Item = (&'static str, &'static str)>,
    internal: &mut Vec<String>,
) -> Vec<StdModule> {
    let mut all = Vec::with_capacity(builtins::MODULES.len() + 1);
    let mut sources: Vec<(&'static str, String)> = Vec::new();
    for (name, source) in tables {
        match sources.iter_mut().find(|(n, _)| *n == name) {
            Some((_, text)) => {
                text.push('\n');
                text.push_str(source);
            }
            None => sources.push((name, source.to_owned())),
        }
    }
    for (name, source) in &sources {
        let name = *name;
        let module_name = name;
        let parsed = ratio_syntax::parse(source);
        for d in &parsed.diagnostics {
            internal.push(format!("built-in `{name}`: {d:?}"));
        }
        let mut scope = HashMap::new();
        for (index, item) in parsed.module.items.iter().enumerate() {
            if let Some(ident) = item_name(&item.kind) {
                let name = builtins::builtin_name(&ident.name).to_owned();
                // A name given twice (in one table, or in two joined ones) is an error in the
                // tables, never a silent choice of one.
                if scope.insert(name.clone(), index).is_some() {
                    internal.push(format!(
                        "built-in `{name}` is declared twice in `{module_name}`"
                    ));
                }
            }
        }
        all.push(StdModule {
            name,
            module: parsed.module,
            scope,
            source: source.clone(),
        });
    }
    all
}

/// The name a declaration defines.
pub(crate) fn item_name(kind: &ItemKind) -> Option<&Ident> {
    match kind {
        ItemKind::Type(d) => Some(&d.name),
        ItemKind::Enum(d) => Some(&d.name),
        ItemKind::Const(d) => Some(&d.name),
        ItemKind::Fn(d) => Some(&d.name),
        ItemKind::Protocol(d) => Some(&d.name),
        ItemKind::Slot(d) => Some(&d.name),
        ItemKind::Harness(d) => Some(&d.name),
        ItemKind::Prompt(d) => Some(&d.name),
        ItemKind::Import(_) | ItemKind::State(_) | ItemKind::Test(_) | ItemKind::Obligation(_) => {
            None
        }
    }
}

/// The name a declaration's field or variant has: as written, except that the built-in
/// sources write a name that is a keyword (`type`, `harness`) with a trailing `_`, which is
/// dropped, as for built-in functions and parameters ([`builtins::builtin_name`]).
fn declared_name(origin: Origin, name: &str) -> &str {
    if matches!(origin, Origin::Std(_)) {
        builtins::builtin_name(name)
    } else {
        name
    }
}

/// A lazily computed type, with a marker for "being computed" to find cycles.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Lazy {
    Todo,
    Busy,
    Done(TypeId),
}

/// What kind of callable a signature belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FnKind {
    Fn,
    Harness,
    Prompt,
    /// A built-in, pure or not.
    Builtin {
        pure: bool,
    },
}

/// A parameter of a declared callable.
#[derive(Clone, Debug)]
pub(crate) struct ParamSig {
    pub(crate) name: String,
    pub(crate) ty: TypeId,
    pub(crate) has_default: bool,
}

/// The signature of a declared function, harness, prompt or built-in.
#[derive(Clone, Debug)]
pub(crate) struct FnSig {
    pub(crate) type_params: Vec<ParamId>,
    pub(crate) params: Vec<ParamSig>,
    pub(crate) ret: TypeId,
    pub(crate) kind: FnKind,
    /// Parameter indexes by name (the first of a repeated name).
    pub(crate) by_name: HashMap<String, usize>,
    /// What a built-in's attributes say about it (the default for user declarations).
    pub(crate) traits: Traits,
}

impl FnSig {
    /// The index of the parameter called `name`.
    pub(crate) fn param_index(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }
}

/// What the checker knows about an item.
#[derive(Clone, Debug)]
pub(crate) enum ItemSig {
    None,
    Alias { params: Vec<ParamId>, body: Lazy },
    Enum(EnumId),
    Const(Lazy),
    Fn(Rc<FnSig>),
}

/// The checker.
pub(crate) struct Checker<'a> {
    pub(crate) loaded: &'a Loaded,
    pub(crate) std: &'a [StdModule],
    pub(crate) types: Types,
    pub(crate) memo: Memo,
    pub(crate) user_sigs: Vec<Vec<ItemSig>>,
    pub(crate) std_sigs: Vec<Vec<ItemSig>>,
    pub(crate) tables: Vec<ModuleTable>,
    pub(crate) diags: Vec<Diagnostic>,
    pub(crate) internal: Vec<String>,
    /// Which modules are checked (reached and parsed without errors).
    pub(crate) checked: Vec<bool>,
    /// The current nesting of the checker's recursion, and its bound.
    pub(crate) depth: usize,
    pub(crate) max_depth: usize,
    pub(crate) deep_reported: bool,
    /// An exhaustiveness check went over its bound; later ones are skipped.
    pub(crate) exhaust_refused: bool,
    pub(crate) fuel_reported: bool,
    /// The spans of the elements of the list literals written as the `tools` argument of a
    /// `model.chat` or `model.loop` being checked: the only places a `tool` item names a Ratio
    /// tool (R-HL/S1); anywhere else it is refused (`C0060`).
    pub(crate) tool_offers: Vec<Span>,
    /// The effect logs of user items, by item; harness configurations under their harness's
    /// reference in `configs`.
    pub(crate) logs: HashMap<ItemRef, EffectLog>,
    pub(crate) config_logs: HashMap<ItemRef, EffectLog>,
    /// The static effect class of each `fn` and harness (chapter 03, "Effect classes").
    pub(crate) effect_classes: HashMap<(ModuleId, usize), crate::EffectClass>,
    /// The user functions and prompts each item's `where` bindings call (slice F): refused
    /// when impure, as in a constant.
    pub(crate) where_calls: HashMap<ItemRef, Vec<(ItemRef, Span)>>,
    /// The prompt declarations' inferred result types.
    pub(crate) prompt_types: HashMap<ItemRef, Lazy>,
    /// The `state` declarations' types, lowered once (by the declaration's body check or the
    /// first `state.*` call that needs it).
    pub(crate) state_types: HashMap<ItemRef, TypeId>,
    /// The nesting of on-demand constant and prompt checks.
    pub(crate) demand_depth: usize,
    /// For each origin, the enums visible at its top level by variant name (built on use).
    pub(crate) variant_index: HashMap<Origin, HashMap<String, Vec<EnumId>>>,
    /// Trust sites, `meta.harness` loads and harness-value calls, for the analysis.
    pub(crate) records: crate::analysis::Records,
    /// The declaration of each enum, by [`EnumId`] (for stage 6's lowering).
    pub(crate) enum_items: Vec<ItemRef>,
    /// The stated analysis's walk budget over the call graph, when a test sets one (the lint's
    /// own bound otherwise).
    pub(crate) stated_budget: Option<usize>,
    /// The expressions the guarded-effect analysis found derived, by module index (for the
    /// obligation-guard lint, R-HL/R6).
    pub(crate) derived_exprs: std::collections::HashSet<(usize, crate::tables::Key)>,
    /// Each package's guarantees (R-HL/R6).
    pub(crate) guarantees: Vec<crate::obligation::Guarantee>,
    pub(crate) slot_tune_rules: Option<crate::obligation::SlotTuneRules>,
    /// Each package's obligation verdict (R-HL/R6).
    pub(crate) verdicts: Vec<crate::obligation::Verdict>,
}

/// How deep on-demand checks of constants and prompts (and alias lowering) may nest.
pub(crate) const MAX_DEMAND_DEPTH: usize = 64;

impl<'a> Checker<'a> {
    pub(crate) fn new(loaded: &'a Loaded, std: &'a [StdModule], max_depth: usize) -> Self {
        let checked: Vec<bool> = loaded.modules.iter().map(|m| m.syntax.is_empty()).collect();
        Checker {
            loaded,
            std,
            types: Types::new(),
            memo: Memo::default(),
            user_sigs: loaded
                .modules
                .iter()
                .map(|m| vec![ItemSig::None; m.ast.items.len()])
                .collect(),
            std_sigs: std
                .iter()
                .map(|m| vec![ItemSig::None; m.module.items.len()])
                .collect(),
            tables: loaded
                .modules
                .iter()
                .map(|m| ModuleTable {
                    items: vec![None; m.ast.items.len()],
                    ..ModuleTable::default()
                })
                .collect(),
            diags: Vec::new(),
            internal: Vec::new(),
            checked,
            depth: 0,
            max_depth,
            deep_reported: false,
            exhaust_refused: false,
            fuel_reported: false,
            tool_offers: Vec::new(),
            logs: HashMap::new(),
            config_logs: HashMap::new(),
            effect_classes: HashMap::new(),
            where_calls: HashMap::new(),
            prompt_types: HashMap::new(),
            state_types: HashMap::new(),
            demand_depth: 0,
            variant_index: HashMap::new(),
            records: crate::analysis::Records::default(),
            enum_items: Vec::new(),
            stated_budget: None,
            derived_exprs: std::collections::HashSet::new(),
            guarantees: Vec::new(),
            slot_tune_rules: None,
            verdicts: Vec::new(),
        }
    }

    /// Every origin the checker declares items for.
    pub(crate) fn origins(&self) -> Vec<Origin> {
        let std = (0..self.std.len()).map(Origin::Std);
        let user = (0..self.loaded.modules.len())
            .filter(|i| self.checked[*i])
            .map(|i| Origin::Module(ModuleId(i)));
        std.chain(user).collect()
    }

    /// The modules the pipeline checks (those not skipped as empty), in order.
    pub(crate) fn checked_modules(&self) -> Vec<ModuleId> {
        (0..self.loaded.modules.len())
            .filter(|&m| self.checked[m])
            .map(ModuleId)
            .collect()
    }

    /// The loaded module `m`: ids come from this load, so they are in range.
    pub(crate) fn module(&self, m: ModuleId) -> &'a ratio_names::LoadedModule {
        &self.loaded.modules[m.0]
    }

    pub(crate) fn items(&self, origin: Origin) -> &'a [ast::Item] {
        match origin {
            Origin::Module(m) => &self.module(m).ast.items,
            Origin::Std(s) => &self.std[s].module.items,
        }
    }

    pub(crate) fn item(&self, r: ItemRef) -> &'a ast::Item {
        &self.items(r.origin)[r.index]
    }

    pub(crate) fn sig(&self, r: ItemRef) -> &ItemSig {
        match r.origin {
            Origin::Module(m) => &self.user_sigs[m.0][r.index],
            Origin::Std(s) => &self.std_sigs[s][r.index],
        }
    }

    pub(crate) fn set_sig(&mut self, r: ItemRef, sig: ItemSig) {
        match r.origin {
            Origin::Module(m) => self.user_sigs[m.0][r.index] = sig,
            Origin::Std(s) => self.std_sigs[s][r.index] = sig,
        }
    }

    /// Reports a diagnostic in a user module; one in a built-in source is a bug, kept for the
    /// tests.
    pub(crate) fn report(&mut self, origin: Origin, code: Code, span: Span, message: String) {
        match origin {
            Origin::Module(module) => self.diags.push(Diagnostic {
                code,
                message,
                module,
                span,
            }),
            Origin::Std(s) => self.internal.push(format!(
                "built-in `{}` {}:{}: {code} {message}",
                self.std[s].name, span.line, span.col
            )),
        }
    }

    /// Enters one level of recursion; `false` (after reporting once) when too deep.
    pub(crate) fn enter(&mut self, origin: Origin, span: Span) -> bool {
        if self.depth >= self.max_depth {
            if !self.deep_reported {
                self.deep_reported = true;
                self.report(
                    origin,
                    Code::TooComplex,
                    span,
                    "this is nested too deeply for the checker".to_owned(),
                );
            }
            return false;
        }
        self.depth += 1;
        true
    }

    pub(crate) fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Reports a type that grew past the depth limit, or the work budget running out, at
    /// `span`, if either happened since the last call.
    pub(crate) fn check_limits(&mut self, origin: Origin, span: Span) {
        if std::mem::take(&mut self.types.too_deep) {
            self.report(
                origin,
                Code::TooComplex,
                span,
                format!(
                    "this type is nested deeper than {} levels",
                    crate::types::MAX_TYPE_DEPTH
                ),
            );
        }
        if self.types.fuel == 0 && !self.fuel_reported {
            self.fuel_reported = true;
            self.report(
                origin,
                Code::TooComplex,
                span,
                "the program's types are too large to check within the checker's work budget"
                    .to_owned(),
            );
        }
    }

    /// The tables of module `m`: ids come from this load, so they are in range.
    pub(crate) fn table_of(&self, m: ModuleId) -> &ModuleTable {
        &self.tables[m.0]
    }

    pub(crate) fn table(&mut self, module: ModuleId) -> &mut ModuleTable {
        &mut self.tables[module.0]
    }

    pub(crate) fn record_type(&mut self, module: ModuleId, span: Span, ty: TypeId) {
        self.tables[module.0].types.insert(Key::from(span), ty);
    }
}

/// A module as the object of a member access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModRef {
    User(ModuleId),
    Std(usize),
    /// A standard module the checker has no signatures for yet.
    Missing(&'static str),
    /// An import that failed to load (already reported).
    Broken,
}

impl ModRef {
    pub(crate) fn origin(self) -> Option<Origin> {
        match self {
            ModRef::User(m) => Some(Origin::Module(m)),
            ModRef::Std(s) => Some(Origin::Std(s)),
            ModRef::Missing(_) | ModRef::Broken => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{std_modules, std_modules_from};

    #[test]
    fn a_built_in_declared_twice_in_joined_tables_is_an_error() {
        let mut internal = Vec::new();
        let tables = [
            ("meta", "@local fn depth() -> Int {}"),
            ("meta", "@local fn depth() -> Int {}"),
        ];
        let _ = std_modules_from(tables.into_iter(), &mut internal);
        assert_eq!(internal.len(), 1, "{internal:?}");
        assert!(internal[0].contains("declared twice"));
    }

    #[test]
    fn the_real_tables_have_no_duplicates() {
        let mut internal = Vec::new();
        let _ = std_modules(&mut internal);
        assert!(internal.is_empty(), "{internal:?}");
    }
}
