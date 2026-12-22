//! Ratio's type checker: stages 4 and 5 of the implementation plan (chapter 10).
//!
//! [`check`] takes a loaded package (stage 3's [`ratio_names::Loaded`]) and checks every module
//! that loaded without syntax errors: records, enums, options, tuples, generic functions,
//! subtyping (chapter 03), contextual variants and variant literals (chapter 02, rules 3 and
//! 10), exhaustiveness, turbofish calls and the constant evaluation rules. It reports
//! diagnostics of the `C` series ([`Code`]) and leaves side tables for the later stages: the
//! type of every expression, what each name resolved to, how each call was instantiated, and
//! every local binding ([`ModuleTable`]), keyed by source span.
//!
//! Stage 5 adds **schemas and taint** (chapter 03): the sinks (untrusted text in an
//! instruction position, a `task` section that is not a `Brief`, a secret where an unlabelled
//! value is needed), `Brief` and `TrustedPrompt` inference, monomorphic `trust`, `as_task` and
//! `declassify` recorded as trust sites ([`TrustSite`], listed transitively per item in
//! [`Summary`]), static `Secret<T>` where the label is known, the guarded-effect lint, schema
//! derivation and type digests ([`schema`], [`digest`]), and `harnesses.check` as a library
//! call ([`harnesses_check`], [`report`]).
//!
//! Source text is model-written and hostile, so the work is bounded: types are interned and
//! limited in depth, relations are memoised and spend a fixed budget, exhaustiveness has its
//! own budget per match, the analyses are linear in the program, and the recursive walk runs on
//! a large stack with a depth bound. No input makes it panic.

mod analysis;
mod authored;
mod body;
mod builtins;
mod call;
mod check;
mod diag;
pub mod dialect;
mod effect_class;
mod effects;
mod exhaust;
mod expr;
mod lint;
pub mod obligation;
mod pattern;
mod quote;
mod relate;
pub mod report;
mod scc;
mod schema;
mod sha256;
mod stack;
mod stated;
mod tables;
mod tools;
pub mod tune;
mod types;

pub use analysis::{Effects, Load, MAX_SITE_WORK, Summary, TrustSite};
pub use builtins::{SETTING_KEY_MAX, SETTING_VALUE_MAX, TrustKind, is_setting_key};
pub use diag::{Code, Diagnostic};
pub use effect_class::EffectClass;
pub use lint::MAX_ROUNDS;
pub use obligation::{
    Guarantee, GuaranteeKind, NON_DECIDING, Verdict, Weakening, assumed_changes, weakenings,
};
pub use report::{
    HarnessCheck, HarnessInfo, PackageCheck, SiteInfo, harnesses_check, package_readings,
};
pub use schema::{
    Digest, MAX_SCHEMA_BYTES, MAX_SCHEMA_DEPTH, QUOTE_DESCRIPTION, SchemaError, canonical_form,
    digest, regex_problem, schema, snake_case,
};
pub use sha256::{hex, sha256};
pub use tables::{
    ArgSource, CallInfo, Coercion, ItemRef, Key, LocalId, LocalInfo, ModuleTable, Origin, PatRes,
    Res, Stated, Sugar,
};
pub use types::{
    Bound, EnumDef, EnumId, Field, FieldMeta, Handle, MAX_TYPE_DEPTH, ParamDef, ParamId, Ty,
    TypeId, Types, VarId, VariantDef,
};

use std::collections::HashMap;

use ratio_names::{Loaded, ModuleId};
use ratio_syntax::Span;

use crate::check::Checker;

/// The result of a check.
#[derive(Clone, Debug)]
pub struct Checked {
    /// Every type the tables refer to.
    pub types: Types,
    /// The tables of each module, by [`ModuleId`] (empty for modules not checked: those with
    /// syntax errors).
    pub tables: Vec<ModuleTable>,
    /// The checker's diagnostics, in module and source order (loading and syntax diagnostics
    /// stay on the [`Loaded`]).
    pub diagnostics: Vec<Diagnostic>,
    /// Every `trust`, `as_task` and `declassify` call of the checked modules, in module and
    /// source order.
    pub trust_sites: Vec<TrustSite>,
    /// Every `meta.harness` call of the checked modules, in module and source order.
    pub loads: Vec<Load>,
    /// Whether the trust-site lists of [`Checked::summary`] were cut short by
    /// [`MAX_SITE_WORK`] (then every item lists every site: a superset).
    pub approximate: bool,
    /// The declaration of each enum, by [`EnumId`]: what stage 6's lowering names it by.
    pub enum_items: Vec<ItemRef>,
    /// Each package's guarantees: its obligations, invariants, opt-outs and canary, hashed
    /// (R-HL/R6). Compare two versions with [`weakenings`].
    pub guarantees: Vec<Guarantee>,
    /// Checker-derived tune restrictions for selecting delegation slots in this load.
    pub slot_tune_rules: Option<std::sync::Arc<obligation::SlotTuneRules>>,
    /// Each package's obligation verdict (R-HL/R6): what the obligation check discharged,
    /// assumed and found uncovered, for packages that declare an obligation, an invariant, an
    /// opt-out or a canary.
    pub verdicts: Vec<Verdict>,
    summaries: HashMap<(ModuleId, usize), Summary>,
    /// The static effect class of each `fn` and harness of the checked modules (chapter 03,
    /// "Effect classes").
    effect_classes: HashMap<(ModuleId, usize), EffectClass>,
    std_names: Vec<&'static str>,
    /// The name each built-in source gives each of its items, by [`Origin::Std`] index and item
    /// index (`None` for items that define no name).
    std_items: Vec<Vec<Option<String>>>,
    internal: Vec<String>,
}

impl Checked {
    /// Whether the check found no error (warnings allowed).
    #[must_use]
    pub fn is_clean(&self) -> bool {
        // An error in the built-in tables themselves (a duplicate name) fails closed.
        self.internal.is_empty() && self.diagnostics.iter().all(|d| d.code.is_warning())
    }

    /// The tables of module `id`.
    #[must_use]
    pub fn table(&self, id: ModuleId) -> Option<&ModuleTable> {
        self.tables.get(id.0)
    }

    /// What item `index` of module `module` may do and which trust sites it reaches, its own
    /// and through everything it names (`None` for imports, types and enums, and for modules
    /// not checked).
    #[must_use]
    pub fn summary(&self, module: ModuleId, index: usize) -> Option<&Summary> {
        self.summaries.get(&(module, index))
    }

    /// The static effect class of item `index` of module `module` (chapter 03, "Effect
    /// classes"; R-RT/EFFECT): [`EffectClass::Model`] for a `fn` or harness declared
    /// `effects: model` whose body the check found within the class, [`EffectClass::Any`] for
    /// every other `fn` and harness (one with no class, or whose class was refused), and `None`
    /// for other items and for modules not checked. A gate that needs a model-only thought
    /// (`tune`, chapter 07) tests for `Some(EffectClass::Model)` on a clean check.
    #[must_use]
    pub fn effect_class(&self, module: ModuleId, index: usize) -> Option<EffectClass> {
        self.effect_classes.get(&(module, index)).copied()
    }

    /// The JSON Schema of `t` (chapter 03, "Types are schemas").
    ///
    /// # Errors
    ///
    /// When `t` is not schema-able, or its schema is over the bounds.
    pub fn schema(&mut self, t: TypeId) -> Result<String, SchemaError> {
        schema::schema(&mut self.types, t)
    }

    /// The type digest of `t` (chapter 03, "Type digests").
    ///
    /// # Errors
    ///
    /// As [`Checked::schema`].
    pub fn digest(&mut self, t: TypeId) -> Result<Digest, SchemaError> {
        schema::digest(&mut self.types, t)
    }

    /// The name of each built-in source, by the index [`Origin::Std`] carries: `prelude` (the
    /// shared types), then the standard modules the checker has signatures for.
    #[must_use]
    pub fn std_names(&self) -> &[&'static str] {
        &self.std_names
    }

    /// The name a program writes for the built-in declaration `r`: `list.push`, or a bare
    /// `fail` for the `control` functions and the prelude's items (`None` for a user item).
    #[must_use]
    pub fn builtin_name(&self, r: ItemRef) -> Option<String> {
        let Origin::Std(s) = r.origin else {
            return None;
        };
        let name = self.std_items.get(s)?.get(r.index)?.as_deref()?;
        let module = *self.std_names.get(s)?;
        Some(if module == "control" || module == "prelude" {
            name.to_owned()
        } else {
            format!("{module}.{name}")
        })
    }

    /// Problems in the checker's own built-in declarations: always empty unless the checker
    /// has a bug. For tests.
    #[doc(hidden)]
    #[must_use]
    pub fn internal_errors(&self) -> &[String] {
        &self.internal
    }
}

/// The version of the authored rules (chapter 07; `C0042` to `C0045` and the run-time rules of
/// authored frames): bumped whenever they change what an authored package may do, so a closure
/// hash (which names it) changes with them.
pub const AUTHORED_RULES_VERSION: u32 = 1;

/// The `sha256` of the checker's built-in tables: every table's module name and source text
/// (names, signatures and attributes), the prelude's shared types included, in table order.
/// A closure hash names it, so a changed built-in signature or attribute changes it.
#[must_use]
pub fn builtins_digest() -> [u8; 32] {
    let tables = std::iter::once(("prelude", builtins::PRELUDE))
        .chain(builtins::MODULES.iter().copied())
        .chain(std::iter::once(("prelude", builtins::FRAME_PRELUDE)))
        .chain(builtins::FRAME_MODULES.iter().copied());
    tables_digest(tables)
}

/// [`builtins_digest`] over given tables (`(module, source)` pairs), to show what it covers.
#[must_use]
pub fn tables_digest<'a>(tables: impl IntoIterator<Item = (&'a str, &'a str)>) -> [u8; 32] {
    use std::fmt::Write as _;
    let mut text = String::new();
    for (name, source) in tables {
        // Lengths first, so no two different table lists join to the same text.
        let _ = writeln!(
            text,
            "{} {} {name}
{source}",
            name.len(),
            source.len()
        );
    }
    sha256(text.as_bytes())
}

/// The passes, on the current thread, following expressions, patterns and types at most
/// `max_depth` deep.
fn check_on(loaded: &Loaded, max_depth: usize, fuel: u64) -> Checked {
    check_with(loaded, max_depth, fuel, &[])
}

/// [`check_on`] with further built-in tables after the checker's own (tests only).
fn check_with(
    loaded: &Loaded,
    max_depth: usize,
    fuel: u64,
    extra: &[(&'static str, &'static str)],
) -> Checked {
    check_budgeted(loaded, max_depth, fuel, extra, None)
}

/// [`check_with`] with the stated analysis's walk budget over the call graph, when given.
fn check_budgeted(
    loaded: &Loaded,
    max_depth: usize,
    fuel: u64,
    extra: &[(&'static str, &'static str)],
    stated_budget: Option<usize>,
) -> Checked {
    let mut internal = Vec::new();
    let std = check::std_modules_with(&mut internal, extra);
    let mut checker = Checker::new(loaded, &std, max_depth);
    checker.stated_budget = stated_budget;
    checker.types.fuel = fuel;
    checker.internal = internal;
    checker.declare_enums();
    checker.types.locked_enum = checker.prelude_enum("Locked");
    checker.lower_payloads();
    checker.lower_aliases();
    checker.types.compute_variance();
    checker.signatures();
    checker.slots();
    checker.bodies();
    checker.effects();
    checker.effect_classes();
    checker.finish_tables();
    let results = checker.analyse();
    checker.authored_rules(&results);
    checker.dialect_rules();
    checker.tool_rules();
    checker.quote_rules();
    checker.computed_rules();
    checker.lint(&results);
    checker.obligation_rules(&results);
    // A budget spent, or a type refused for its depth, after the last report still refuses
    // the package: the refused type stood as the error type, which relates to every type.
    let late = [
        (checker.types.fuel == 0 && !checker.fuel_reported).then_some(
            "the program's types are too large to check within the checker's work budget",
        ),
        std::mem::take(&mut checker.types.too_deep)
            .then_some("a type of this package is nested deeper than the checker's depth limit"),
    ];
    let at = loaded
        .entry
        .or_else(|| (!loaded.modules.is_empty()).then_some(ModuleId(0)));
    for message in late.into_iter().flatten() {
        if let Some(m) = at {
            let span = loaded.modules[m.0].ast.span;
            checker.report(
                tables::Origin::Module(m),
                Code::TooComplex,
                span,
                message.to_owned(),
            );
        }
    }
    let mut diagnostics = checker.diags;
    diagnostics.sort_by_key(|d| (d.module, d.span.start, d.span.end));
    Checked {
        types: checker.types,
        tables: checker.tables,
        diagnostics,
        trust_sites: results.trust_sites,
        loads: results.loads,
        approximate: results.approximate,
        enum_items: checker.enum_items,
        guarantees: checker.guarantees,
        slot_tune_rules: checker.slot_tune_rules.map(std::sync::Arc::new),
        verdicts: checker.verdicts,
        summaries: results.summaries,
        effect_classes: checker.effect_classes,
        std_names: std.iter().map(|m| m.name).collect(),
        std_items: std
            .iter()
            .map(|m| {
                m.module
                    .items
                    .iter()
                    .map(|item| {
                        check::item_name(&item.kind)
                            .map(|id| builtins::builtin_name(&id.name).to_owned())
                    })
                    .collect()
            })
            .collect(),
        internal: checker.internal,
    }
}

/// The check with further built-in declarations, appended to the standard modules' tables:
/// a test registers a built-in the checker's rules do not name, to see the safe default apply
/// (a quote-making built-in with no haystack row, a callback built-in with no callback row).
/// For tests only.
#[doc(hidden)]
pub mod testing {
    /// [`crate::check`] with `extra` `(module, source)` tables after the built-in ones.
    #[must_use]
    pub fn check_with_builtins(
        loaded: &ratio_names::Loaded,
        extra: &[(&'static str, &'static str)],
    ) -> crate::Checked {
        crate::check_with(
            loaded,
            crate::stack::FALLBACK_DEPTH,
            crate::types::FUEL,
            extra,
        )
    }

    /// [`crate::check`] with the stated analysis allowed `walks` item walks over the call
    /// graph, so a test can make it give up.
    #[must_use]
    pub fn check_with_stated_budget(loaded: &ratio_names::Loaded, walks: usize) -> crate::Checked {
        crate::check_budgeted(
            loaded,
            crate::stack::FALLBACK_DEPTH,
            crate::types::FUEL,
            &[],
            Some(walks),
        )
    }
}

/// The check forced onto the caller's own stack, as it runs when no thread with a large stack
/// can be started: nesting beyond 12 levels is refused (`C0022`). For tests only.
#[doc(hidden)]
pub mod fallback {
    /// [`crate::check`] in fallback mode.
    #[must_use]
    pub fn check(loaded: &ratio_names::Loaded) -> crate::Checked {
        crate::check_on(loaded, crate::stack::FALLBACK_DEPTH, crate::types::FUEL)
    }
}

/// The check with a given work budget instead of the default, so tests can make it run out at
/// a chosen point. For tests only.
#[doc(hidden)]
pub mod budget {
    /// [`crate::check`] with `fuel` units of work for relations and substitutions.
    #[must_use]
    pub fn check(loaded: &ratio_names::Loaded, fuel: u64) -> crate::Checked {
        crate::stack::run(|max_depth| crate::check_on(loaded, max_depth, fuel))
            .unwrap_or_else(|| crate::check(loaded))
    }
}

/// Checks the modules of a loaded package.
#[must_use]
pub fn check(loaded: &Loaded) -> Checked {
    let done = stack::run(|max_depth| check_on(loaded, max_depth, types::FUEL));
    done.unwrap_or_else(|| Checked {
        types: Types::new(),
        tables: Vec::new(),
        diagnostics: vec![Diagnostic {
            code: Code::TooComplex,
            message: "the checker could not run".to_owned(),
            module: loaded.entry.unwrap_or(ModuleId(0)),
            span: Span {
                start: 0,
                end: 0,
                line: 1,
                col: 1,
                end_line: 1,
                end_col: 1,
            },
        }],
        trust_sites: Vec::new(),
        loads: Vec::new(),
        approximate: false,
        enum_items: Vec::new(),
        guarantees: Vec::new(),
        slot_tune_rules: None,
        verdicts: Vec::new(),
        summaries: HashMap::new(),
        effect_classes: HashMap::new(),
        std_names: Vec::new(),
        std_items: Vec::new(),
        internal: Vec::new(),
    })
}

/// A built-in of the checker's table, for the test that every attribute-driven rule holds
/// for function values too.
#[doc(hidden)]
#[derive(Clone, Debug)]
#[allow(clippy::struct_excessive_bools, reason = "independent attributes")]
pub struct BuiltinRules {
    /// The name as a program writes it (`trust`, `meta.harness`).
    pub name: String,
    /// Its attributes' names, in order.
    pub attrs: Vec<String>,
    /// Whether it has type parameters.
    pub generic: bool,
    /// Its parameters in order, by name as a program writes it (a keyword's trailing `_`
    /// dropped), and whether each has a default.
    pub param_specs: Vec<(String, bool)>,
    /// Each parameter's type as the table writes it.
    pub param_types: Vec<String>,
    /// The kinds of effect it makes ([`Effects::names`]) as its attributes give them, the
    /// derived `other` and `secrecy_sink` included.
    pub effect_kinds: Vec<&'static str>,
    /// Why it may not be used as a function value, if it may not.
    pub refused_as_value: Option<&'static str>,
    /// Its parameters' names, in order (a host receives the arguments by these names).
    pub params: Vec<String>,
    /// The words of its `@effect(…)` attributes (`model`, `write`, `network`, …).
    pub effects: Vec<String>,
    /// The words of its `@tool(…)` attributes.
    pub tools: Vec<String>,
    /// `@pure`, `@local`, `@secrecy_sink` and `@user`.
    pub pure: bool,
    pub local: bool,
    pub secrecy_sink: bool,
    pub user: bool,
}

/// Every built-in function of the table, with its attributes and parameter names (for tests,
/// and for the interpreter, which names the arguments it hands a host).
#[doc(hidden)]
#[must_use]
pub fn builtin_rules() -> Vec<BuiltinRules> {
    builtin_rules_with_internal()
        .into_iter()
        .filter(|rule| rule.name != "model.generate_refined")
        .collect()
}

/// The built-in inventory including `model.generate_refined`, which is only emitted by
/// the checker. The interpreter uses this to name its arguments and classify its effects.
#[doc(hidden)]
#[must_use]
pub fn builtin_rules_with_internal() -> Vec<BuiltinRules> {
    let mut internal = Vec::new();
    let mut out = Vec::new();
    for m in check::std_modules(&mut internal).iter().skip(1) {
        let source = m.source.as_str();
        for item in &m.module.items {
            let ratio_syntax::ast::ItemKind::Fn(decl) = &item.kind else {
                continue;
            };
            let traits = builtins::Traits::of(&item.attrs, &mut internal);
            let plain = builtins::builtin_name(&decl.name.name);
            let name = if m.name == "control" {
                plain.to_owned()
            } else {
                format!("{}.{plain}", m.name)
            };
            let generic = !decl.type_params.is_empty();
            out.push(BuiltinRules {
                name,
                attrs: item.attrs.iter().map(|a| a.name.name.clone()).collect(),
                generic,
                param_specs: decl
                    .params
                    .iter()
                    .map(|p| {
                        (
                            builtins::builtin_name(&p.name.name).to_owned(),
                            p.default.is_some(),
                        )
                    })
                    .collect(),
                param_types: decl
                    .params
                    .iter()
                    .map(|p| {
                        source
                            .get(p.ty.span.start..p.ty.span.end)
                            .unwrap_or("")
                            .to_owned()
                    })
                    .collect(),
                refused_as_value: traits.value_refusal(generic),
                effect_kinds: traits.effects.names(),
                params: decl.params.iter().map(|p| p.name.name.clone()).collect(),
                effects: builtins::attr_words(&item.attrs, "effect"),
                tools: builtins::attr_words(&item.attrs, "tool"),
                pure: item.attrs.iter().any(|a| a.name.name == "pure"),
                local: traits.local,
                secrecy_sink: traits.secrecy_sink,
                user: traits.user,
            });
        }
    }
    out
}
