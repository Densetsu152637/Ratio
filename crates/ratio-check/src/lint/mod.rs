//! The guarded-effect lint (chapter 03, "What the guarantee covers"): a warning (`C0039`)
//! where a condition derived from an untrusted value (a model-derived scalar) is the only
//! guard on an effect that writes, runs a command, delegates, reaches the network or runs a
//! tool a model chooses. Taint tracks explicit flows only; this shows a reviewer each place
//! where a model's output alone decides such an effect. The same analysis warns (`C0053`) where a trust site (`trust`, `as_task`, `declassify`) has only model-only guards, such
//! as a model's confidence: the site is audited already, and the warning says a model's own
//! signal decided it. `@allow(model_guard)` on the item silences both there (statements take
//! no attributes, chapter 02).
//!
//! **Derived** values, over-approximated (the safe direction for a warning):
//!
//! - a value whose type may hold untrusted text (`Untrusted<…>`, `Brief`, `Json`, a type
//!   parameter), and anything computed from a derived value, including the value of an `if`
//!   or `match` whose condition is derived (implicit flow);
//! - the result of a built-in that makes effects (model and tool output), unless its result
//!   is the person's answer (`session.request_approval`, `session.ask`); of a harness; of a
//!   function that makes effects; and of any call of a function value (`declassify`'s result
//!   is as derived as its argument: the person approves removing the label, not the value's
//!   origin);
//! - a local bound from a derived value, a `var` assigned one or assigned under a derived
//!   condition, a pattern variable of a derived scrutinee, a closure's parameters (their
//!   values come from wherever the closure is called), and a caught error.
//!
//! A function's or harness's own parameters count by their type only: a `Bool` parameter is
//! not derived, even when a caller passes a model's answer (the call site, if itself under a
//! model-derived guard, is where that is reported).
//!
//! **Guards** are the conditions of `if`, `if let` and `while`, `match` and `catch` arms (a
//! refutable pattern of a derived scrutinee, and arm guards), and the left side of `and`, `or`
//! and `??` for their right side. A condition is *model-only* when it is derived and no
//! conjunct of it is trusted: `if v.pass and approved` has a trusted guard as well. An effect is
//! reported when it has at least one guard in its item and every one is model-only. A
//! closure's body counts as running where it is written.
//!
//! Locals can become derived after their first use (a `var` in a loop), so each item is walked
//! until nothing changes, at most [`MAX_ROUNDS`] times; past that every local of the item counts
//! as derived. Each round is linear in the item, so the lint is linear in the program.
//!
//! **Stated** values (chapter 03, *Stated values*; [`crate::stated`]) are computed by the same
//! walk, beside the derived bit and without changing it: a value a model or another agent
//! wrote. Each expression carries a value bit and a quote bit (for the `Quote` and `Computed`
//! it holds), each as a [`Dep`]: stated for certain, or stated when one of the item's
//! parameters is at its call. A declaration's [`StatedSummary`] (its result's bits and which
//! parameters reach an input of a formal evaluation) is computed over the call graph with a
//! worklist, callees before callers, and `C0058` is reported where a stated value is an input
//! of `formal.eval` or `think.formalise`, where a stated argument is passed for a parameter that
//! reaches one, and where a function with such a parameter is named as a value.

use std::collections::{HashMap, HashSet};

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Block, Expr, ExprKind, FieldInit, StmtKind};

use crate::analysis::{Effects, Results};
use crate::check::Checker;
use crate::diag::Code;
use crate::stated::{Dep, Flow, StatedSummary};
use crate::tables::{ItemRef, Key, LocalId, Origin, PatRes, Stated};
use crate::types::TypeId;

mod arms;
mod calls;
mod expr;
mod fixpoint;
mod funcs;
mod items;
mod propagation;
mod rules;
mod stmts;
mod values;

/// Why a generic declaration instantiated at a secret is refused.
const SECRET_INSTANCE: &str = "a generic function that may reach a secrecy sink cannot be \
     instantiated at a type holding a secret: its body cannot see the label (`declassify` asks \
     the user)";

/// How deep [`Checker::holds_fn`] looks into a type before it assumes a function is there.
const MAX_FN_DEPTH: usize = 16;

/// How many times an item is walked for its derived locals to settle.
pub const MAX_ROUNDS: usize = 8;

/// How many item walks, per item, the stated analysis spends on the call graph before it gives
/// up and counts every result and parameter as stated.
const MAX_WALKS_PER_ITEM: usize = 64;

/// The stated analysis's results across items.
#[derive(Default)]
struct Global {
    /// Every item's summary, by module and index.
    summaries: HashMap<(ModuleId, usize), StatedSummary>,
    /// Each package's `state`, by the index of its first module: stated when any assignment to
    /// it is.
    state: HashMap<usize, (Dep, Dep)>,
    /// Each module's package, by the index of the package's first module.
    packages: Vec<usize>,
    /// Whether any checked module calls or names `formal.eval` or `think.formalise`. Without
    /// one nothing reaches an input of a formal evaluation, so a summary that fails closed makes
    /// no parameter reach one (and no `C0058` floods a program that never evaluates).
    formal: bool,
    /// Whether the fixpoint gave up: the summaries then hold no prompt sections, so a named
    /// prompt's sections cannot be known and its quotes count as stated.
    gave_up: bool,
}

/// A guard's existing diagnostic bits and the expressions that make the choice.
#[derive(Clone, Copy)]
struct Guard {
    derived: bool,
    model_only: bool,
    subject: Option<Key>,
    condition: Option<Key>,
}

impl Guard {
    fn when((derived, model_only): (bool, bool), condition: Span) -> Self {
        Self {
            derived,
            model_only,
            subject: None,
            condition: Some(Key::from(condition)),
        }
    }
}

type ModuleBindings = Vec<(usize, usize, LocalId)>;

/// The lint's state over one item.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent flags of one walk"
)]
struct St<'r> {
    module: ModuleId,
    results: &'r Results,
    /// Every binding of the module, by its pattern's span start.
    binds: &'r [(usize, usize, LocalId)],
    /// Binding tables of all checked modules, for analyzing imported stopping callbacks.
    module_bindings: &'r [ModuleBindings],
    global: &'r Global,
    /// The module's package, by its first module.
    package: usize,
    derived: HashSet<LocalId>,
    /// The enclosing guards: whether each is derived, and whether it is model-only.
    guards: Vec<Guard>,
    /// The exact guards of sites where this walk reports `C0039` or `C0053`.
    model_guard_spans: HashSet<Key>,
    /// Scrutinees exempted by the stated choice rule in the reporting walk.
    exempt_choices: HashSet<Key>,
    /// Implicit stated selections reached during the reporting walk.
    stated_selections: HashSet<Key>,
    changed: bool,
    /// Whether this walk reports (the last one).
    collect: bool,
    warnings: Vec<(Span, String)>,
    /// Trust sites under model-only guards (`C0053`), silenced like `C0039`.
    trust: Vec<(Span, String)>,
    /// Secrets passed where the callee cannot see their label (errors, not silenced).
    errors: Vec<(Span, String)>,
    /// Calls of a declaration that may restore a value of its type parameters, with their
    /// type arguments (`C0054` where one holds a `Quote`).
    quotes: Vec<(Span, Vec<TypeId>, u8)>,
    depth: usize,
    /// What the calls written in each enclosing closure body may do, innermost last.
    acc: Vec<Effects>,
    /// What each closure written in the item may do when called, by its span.
    closures: HashMap<(usize, usize), Effects>,
    /// What each local bound to a known function value may do when called.
    fn_locals: HashMap<LocalId, Effects>,
    /// What each closure written in the item returns, by its span.
    closure_flow: HashMap<(usize, usize), Flow>,
    /// What calling the function values bound to each local may return.
    fn_flow: HashMap<LocalId, Flow>,
    /// For each enclosing closure body (and the item's own), what a `return` in it gave.
    returned: Vec<Flow>,
    /// A `?` on a derived `Result` in the statement being walked guards later statements.
    propagated: bool,
    /// Shared source keys for propagation guards, collected only on the reporting walk.
    propagation_sites: Vec<Key>,
    propagation_guards: Vec<propagation::PropagationGuard>,
    /// The piped value of each enclosing method stage.
    stages: Vec<Flow>,
    /// The stated bits of each local.
    stated: HashMap<LocalId, (Dep, Dep)>,
    /// Whether a stated bit changed in this round.
    changed_s: bool,
    /// The enclosing conditions' stated bits (an assignment or `return` under one is chosen by
    /// it).
    sguards: Vec<Dep>,
    /// For each enclosing loop, what a `break` in it gave.
    breaks: Vec<Flow>,
    /// For each enclosing `try` body, what decides whether it raises.
    raised: Vec<Dep>,
    /// The closures written as an argument of a built-in whose callback row gives their
    /// parameters (any other closure's parameters are stated).
    cb_known: HashSet<(usize, usize)>,
    /// What those rows give each parameter, by the closure's span.
    cb_params: HashMap<(usize, usize), Vec<(Dep, Dep)>>,
    /// Every expression's flow in the last round, by its span.
    seen: HashMap<Key, Flow>,
    /// Gate callback results observed in the reporting walk.
    stated_callbacks: HashMap<Key, Stated>,
    gate_budget_exhausted: bool,
    /// Immutable local callback bindings, observed in the reporting walk.
    gate_bindings: HashMap<LocalId, rules::gate_callbacks::GateValue>,
    /// Bounded specializations for the side table, isolated from checker diagnostics.
    gate_memo: rules::gate_callbacks::GateMemo,
    /// Locals that hold the stopping callback's round record, including immutable aliases.
    gate_round_records: HashSet<LocalId>,
    /// Stated guard dependencies at each closure's definition in the reporting walk.
    gate_definition_choices: HashMap<(usize, usize), Dep>,
    /// Locals bound directly from `think.formalise`, `think.answer_from` or another
    /// quote-making built-in, by `let` or `var`, and which made them: matching on them may be no
    /// stated choice ([`Checker::exempt`]), unless they are reassigned.
    exempt: HashMap<LocalId, Maker>,
    reassigned: HashSet<LocalId>,
    /// Parameters whose fields are stated except these (a scorer's `run`).
    clean_fields: HashMap<LocalId, &'static [&'static str]>,
    /// The item's parameter bits that reach an input of a formal evaluation.
    reach: Dep,
    /// What the item returns (a function's, harness's or prompt item's result).
    result: Flow,
    /// What the item assigns to its package's `state`.
    state_writes: (Dep, Dep),
    /// Whether the item's stated bits did not settle within [`MAX_ROUNDS`]: what it exports
    /// fails closed.
    unsettled: bool,
    /// `C0058`, reported by the last walk.
    stated_errors: Vec<(Span, String)>,
    /// Declarations of a checked module named as values (not called).
    fn_values: Vec<(Span, ItemRef)>,
}

impl<'r> St<'r> {
    fn new(
        module: ModuleId,
        results: &'r Results,
        module_bindings: &'r [ModuleBindings],
        global: &'r Global,
        package: usize,
    ) -> Self {
        St {
            module,
            results,
            binds: &module_bindings[module.0],
            module_bindings,
            global,
            package,
            derived: HashSet::new(),
            guards: Vec::new(),
            model_guard_spans: HashSet::new(),
            exempt_choices: HashSet::new(),
            stated_selections: HashSet::new(),
            changed: false,
            collect: false,
            warnings: Vec::new(),
            trust: Vec::new(),
            errors: Vec::new(),
            quotes: Vec::new(),
            depth: 0,
            acc: Vec::new(),
            closures: HashMap::new(),
            fn_locals: HashMap::new(),
            closure_flow: HashMap::new(),
            fn_flow: HashMap::new(),
            returned: Vec::new(),
            propagated: false,
            propagation_sites: Vec::new(),
            propagation_guards: Vec::new(),
            stages: Vec::new(),
            stated: HashMap::new(),
            changed_s: false,
            sguards: Vec::new(),
            breaks: Vec::new(),
            raised: Vec::new(),
            cb_known: HashSet::new(),
            cb_params: HashMap::new(),
            seen: HashMap::new(),
            stated_callbacks: HashMap::new(),
            gate_budget_exhausted: false,
            gate_bindings: HashMap::new(),
            gate_memo: rules::gate_callbacks::GateMemo::default(),
            gate_round_records: HashSet::new(),
            gate_definition_choices: HashMap::new(),
            exempt: HashMap::new(),
            reassigned: HashSet::new(),
            clean_fields: HashMap::new(),
            reach: Dep::NONE,
            result: Flow::CLEAN,
            state_writes: (Dep::NONE, Dep::NONE),
            unsettled: false,
            stated_errors: Vec::new(),
            fn_values: Vec::new(),
        }
    }

    /// Records the guards of an actual diagnostic, using their own spans instead of the site.
    fn record_model_guards(&mut self) {
        self.model_guard_spans.extend(
            self.guards
                .iter()
                .flat_map(|g| [g.subject, g.condition])
                .flatten(),
        );
        self.record_propagation_guards();
    }

    /// Exposes choices already tracked by stated flow without changing the flow itself.
    fn record_selection(&mut self, span: Span, choice: Dep) {
        if self.collect && choice.is_stated() {
            self.stated_selections.insert(Key::from(span));
        }
    }

    /// The enclosing conditions' stated bits, joined.
    fn sguard(&self) -> Dep {
        self.sguards.iter().fold(Dep::NONE, |a, b| a | *b)
    }

    /// Adds stated bits to a local.
    fn add_local(&mut self, l: LocalId, s: Dep, q: Dep) {
        let e = self.stated.entry(l).or_default();
        let next = (e.0 | s, e.1 | q);
        if next != *e {
            *e = next;
            self.changed_s = true;
        }
    }

    fn local(&self, l: LocalId) -> Flow {
        let (s, q) = self.stated.get(&l).copied().unwrap_or_default();
        Flow {
            d: self.derived.contains(&l),
            s,
            q,
        }
    }
}

/// `e` without parentheses.
fn bare(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}

/// Whether `e` is a function written in place.
fn is_closure(e: &Expr) -> bool {
    matches!(
        bare(e).kind,
        ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. }
    )
}

fn span_key(e: &Expr) -> (usize, usize) {
    (e.span.start, e.span.end)
}

/// The text of a string literal without interpolations.
fn literal_text(e: &Expr) -> Option<String> {
    let ExprKind::Lit(ast::Lit::Str(s)) = &bare(e).kind else {
        return None;
    };
    let mut out = String::new();
    for part in &s.parts {
        match part {
            ast::StrPart::Text(t) => out.push_str(t),
            ast::StrPart::Interp { .. } => return None,
        }
    }
    Some(out)
}

/// The value of field `name` of a record literal.
fn record_field<'e>(e: &'e Expr, name: &str) -> Option<&'e Expr> {
    let (ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. }) = &bare(e).kind else {
        return None;
    };
    lit.fields.iter().find_map(|f| match f {
        FieldInit::Field { name: n, value } if n.name == name => Some(value),
        _ => None,
    })
}

/// The closures written in place for a callback: the argument itself, or its record field
/// `field` (`Stop.until`), in each element when the argument is a list literal (`Check.run` in
/// `[Check<T>]`).
fn callback_exprs<'e>(e: &'e Expr, field: Option<&str>) -> Vec<&'e Expr> {
    let items: Vec<&Expr> = match &bare(e).kind {
        ExprKind::List(items) if field.is_some() => items.iter().map(|i| &i.expr).collect(),
        _ => vec![e],
    };
    items
        .into_iter()
        .filter_map(|i| match field {
            Some(f) => record_field(i, f),
            None => Some(i),
        })
        .filter(|c| is_closure(c))
        .map(bare)
        .collect()
}

/// The built-ins whose result's tag may be no stated choice (FM-6's narrowing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Maker {
    Formalise,
    AnswerFrom,
    /// Another built-in that makes quotes (a row of the haystack table).
    Quotes,
}

/// The types whose tag may be no stated choice, by what made the value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TagKind {
    Formalised,
    PassageAnswer,
    OptionalQuote,
}

/// Whether `e` never gives a value: a `return` or a `raise`, or a block with one among its
/// statements. `break` and `continue` do not count: a loop's later state still depends on which
/// iterations took them. Missing one only makes more choices, the safe direction.
fn diverges(e: &Expr) -> bool {
    match &bare(e).kind {
        ExprKind::Return(_) | ExprKind::Raise(_) => true,
        ExprKind::Block(b) | ExprKind::Do(b) => block_diverges(b),
        _ => false,
    }
}

fn block_diverges(b: &Block) -> bool {
    b.stmts
        .iter()
        .any(|s| matches!(&s.kind, StmtKind::Expr(e) if diverges(e)))
}

/// Which `data` sections `opts.quote.ground` names.
enum Ground {
    /// No `ground`: the one text `data` section.
    Absent,
    Labels(Vec<String>),
    /// Not written as a literal: any section.
    Unknown,
}

impl Checker<'_> {
    /// Runs the lint over every checked module.
    pub(crate) fn lint(&mut self, results: &Results) {
        let binds = self.all_binds();
        let packages = self.packages();
        let global = self.stated_fixpoint(results, &binds, &packages);
        let cx = WalkCx {
            results,
            binds: &binds,
            global: &global,
            packages: &packages,
        };
        let mut found = Findings::default();
        let mut exposed = Vec::new();
        for module in self.checked_modules() {
            let seen = self.lint_module(&cx, module, &mut found);
            exposed.push((module.0, seen));
        }
        self.expose_stated(exposed);
        self.derived_exprs = std::mem::take(&mut found.derived);
        self.report_findings(results, found);
    }

    /// Walks every item of `module`, collecting diagnostics and side-table metadata.
    fn lint_module(&self, cx: &WalkCx<'_>, module: ModuleId, found: &mut Findings) -> Exposed {
        let mut exposed = Exposed::default();
        for (index, item) in self.module(module).ast.items.iter().enumerate() {
            let allowed = allows_model_guard(item);
            let st = self.walk(cx, module, index, true);
            self.collect_item(cx.global, module, st, allowed, found, &mut exposed);
        }
        exposed
    }

    /// Moves what one item's last walk reported into `found`: the warnings and trust sites
    /// unless the item allows `model_guard`, the errors and quotes always, and `C0058` for the
    /// stated values and for functions named as values whose parameters reach a formal input.
    fn collect_item(
        &self,
        global: &Global,
        module: ModuleId,
        st: St<'_>,
        allowed: bool,
        found: &mut Findings,
        exposed: &mut Exposed,
    ) {
        found
            .errors
            .extend(st.errors.into_iter().map(|(s, w)| (module, s, w)));
        found
            .quotes
            .extend(st.quotes.into_iter().map(|(s, t, k)| (module, s, t, k)));
        if !allowed {
            exposed.model_guard_spans.extend(st.model_guard_spans);
            found
                .warnings
                .extend(st.warnings.into_iter().map(|(s, w)| (module, s, w)));
            found
                .trusted
                .extend(st.trust.into_iter().map(|(s, w)| (module, s, w)));
        }
        found
            .stated_errors
            .extend(st.stated_errors.into_iter().map(|(s, w)| (module, s, w)));
        for (span, r) in st.fn_values {
            let Origin::Module(om) = r.origin else {
                continue;
            };
            let reach = global
                .summaries
                .get(&(om, r.index))
                .map_or_else(|| self.reach_all(r, global.formal), |s| s.reach);
            if reach.has_params() {
                found.stated_errors.push((
                    module,
                    span,
                    "a function whose parameter reaches an input of a formal \
                     evaluation or a commitment key cannot be named as a value: its calls' \
                     arguments cannot be checked for values a model stated"
                        .to_owned(),
                ));
            }
        }
        found.derived.extend(
            st.seen
                .iter()
                .filter(|(_, f)| f.d)
                .map(|(k, _)| (module.0, *k)),
        );
        exposed.stated_callbacks.extend(st.stated_callbacks);
        exposed.gate_budget_exhausted |= st.gate_budget_exhausted;
        exposed.exempt_choices.extend(st.exempt_choices);
        exposed.stated_selections.extend(st.stated_selections);
        exposed.seen.extend(
            st.seen
                .into_iter()
                .filter(|(_, f)| !f.s.is_empty() || !f.q.is_empty()),
        );
    }

    /// Records the lint's findings for downstream consumers of the module side tables.
    fn expose_stated(&mut self, exposed: Vec<(usize, Exposed)>) {
        for (m, exposed) in exposed {
            let table = &mut self.tables[m];
            table.stated.extend(
                exposed
                    .seen
                    .into_iter()
                    .map(|(key, flow)| (key, stated(flow))),
            );
            table.stated_callbacks.extend(exposed.stated_callbacks);
            table.gate_budget_exhausted = exposed.gate_budget_exhausted;
            table.model_guard_spans.extend(exposed.model_guard_spans);
            table.exempt_choices.extend(exposed.exempt_choices);
            table.stated_selections.extend(exposed.stated_selections);
        }
    }

    /// Reports what the walks found: `C0039`, `C0053`, `C0058`, then the secrets passed where
    /// the callee cannot see their label (`C0054` for quotes, in [`Checker::quote_instances`]).
    fn report_findings(&mut self, results: &Results, found: Findings) {
        let Findings {
            warnings,
            trusted,
            mut errors,
            quotes,
            mut stated_errors,
            derived: _,
        } = found;
        for (module, span, message) in warnings {
            self.report(Origin::Module(module), Code::ModelGuard, span, message);
        }
        for (module, span, message) in trusted {
            self.report(Origin::Module(module), Code::ModelTrust, span, message);
        }
        stated_errors.sort_by_key(|(m, s, _)| (*m, s.start, s.end));
        stated_errors.dedup_by_key(|(m, s, _)| (*m, s.start, s.end));
        for (module, span, message) in stated_errors {
            self.report(Origin::Module(module), Code::StatedInput, span, message);
        }
        // Generic declarations named as values at a type holding a secret.
        for (module, span, r, targs) in &results.value_uses {
            let may_sink = match r.origin {
                Origin::Module(m) => results
                    .summaries
                    .get(&(m, r.index))
                    .is_none_or(|s| s.effects.intersects(Effects::SINK)),
                Origin::Std(_) => true,
            };
            if may_sink && targs.iter().any(|t| self.types.secret_inside(*t)) {
                errors.push((*module, *span, SECRET_INSTANCE.to_owned()));
            }
        }
        self.quote_instances(results, quotes);
        errors.sort_by_key(|(m, s, _)| (*m, s.start, s.end));
        errors.dedup_by_key(|(m, s, _)| (*m, s.start, s.end));
        for (module, span, message) in errors {
            self.report(Origin::Module(module), Code::Secret, span, message);
        }
    }

    /// Every binding of each checked module, sorted by its pattern's span.
    fn all_binds(&self) -> Vec<ModuleBindings> {
        (0..self.loaded.modules.len())
            .map(|m| {
                if !self.checked[m] {
                    return Vec::new();
                }
                let mut binds: Vec<(usize, usize, LocalId)> = self.tables[m]
                    .patterns
                    .iter()
                    .filter_map(|(k, p)| match p {
                        PatRes::Bind(l) => Some((k.start, k.end, *l)),
                        PatRes::Variant(..) => None,
                    })
                    .collect();
                binds.sort_unstable();
                binds
            })
            .collect()
    }

    /// Each module's package, by the index of the package's first module.
    fn packages(&self) -> Vec<usize> {
        let modules = &self.loaded.modules;
        (0..modules.len())
            .map(|m| {
                modules
                    .iter()
                    .position(|o| o.package == modules[m].package)
                    .unwrap_or(m)
            })
            .collect()
    }

    /// Walks one item until its locals settle; with `collect`, once more to report.
    fn walk<'r>(&self, cx: &WalkCx<'r>, module: ModuleId, index: usize, collect: bool) -> St<'r> {
        let item = &self.module(module).ast.items[index];
        let mut st = St::new(
            module,
            cx.results,
            cx.binds,
            cx.global,
            cx.packages[module.0],
        );
        self.settle(&mut st, item);
        if collect {
            st.collect = true;
            self.lint_item(&mut st, item);
        }
        if st.unsettled {
            // What the item exports fails closed: its result and `state` writes are stated,
            // and every parameter reaches an input.
            st.result = Flow {
                d: st.result.d,
                s: Dep::STATED,
                q: Dep::STATED,
            };
            st.reach |= self.reach_all(
                ItemRef {
                    origin: Origin::Module(module),
                    index,
                },
                cx.global.formal,
            );
            st.state_writes = (Dep::STATED, Dep::STATED);
        }
        st
    }

    /// Walks `item` until its derived and stated locals settle, at most [`MAX_ROUNDS`] times;
    /// past that every local of the item counts as derived and stated, and the item is marked
    /// unsettled.
    fn settle(&self, st: &mut St<'_>, item: &ast::Item) {
        let (mut settled, mut settled_s) = (false, false);
        for _ in 0..MAX_ROUNDS {
            st.changed = false;
            st.changed_s = false;
            self.lint_item(st, item);
            settled |= !st.changed;
            settled_s |= !st.changed_s;
            if settled && settled_s {
                return;
            }
        }
        for (start, end, l) in st.binds {
            if *start >= item.span.start && *end <= item.span.end {
                if !settled {
                    st.derived.insert(*l);
                }
                if !settled_s {
                    st.add_local(*l, Dep::STATED, Dep::STATED);
                }
            }
        }
        if !settled_s {
            for params in st.cb_params.values_mut() {
                params.fill((Dep::STATED, Dep::STATED));
            }
            st.unsettled = true;
        }
    }
}

/// What an item's walks need besides the item: the analysis results and the tables shared by
/// every walk.
struct WalkCx<'r> {
    results: &'r Results,
    /// Every checked module's bindings, by module.
    binds: &'r [ModuleBindings],
    global: &'r Global,
    packages: &'r [usize],
}

/// Analysis findings exposed to downstream consumers for one module.
#[derive(Default)]
struct Exposed {
    seen: Vec<(Key, Flow)>,
    stated_callbacks: HashMap<Key, Stated>,
    gate_budget_exhausted: bool,
    model_guard_spans: HashSet<Key>,
    exempt_choices: HashSet<Key>,
    stated_selections: HashSet<Key>,
}

fn stated(flow: Flow) -> Stated {
    Stated {
        value: flow.s.is_stated(),
        quote: flow.q.is_stated(),
        from_params: flow.s.has_params() || flow.q.has_params(),
    }
}

/// What the walks of every item report, by module.
#[derive(Default)]
struct Findings {
    /// `C0039`, silenced by `@allow(model_guard)`.
    warnings: Vec<(ModuleId, Span, String)>,
    /// `C0053`, silenced like `C0039`.
    trusted: Vec<(ModuleId, Span, String)>,
    /// Secrets passed where the callee cannot see their label.
    errors: Vec<(ModuleId, Span, String)>,
    quotes: Vec<(ModuleId, Span, Vec<TypeId>, u8)>,
    stated_errors: Vec<(ModuleId, Span, String)>,
    /// The expressions found derived, by module index (for the obligation-guard lint).
    derived: HashSet<(usize, Key)>,
}

/// Whether `item` carries `@allow(model_guard)`.
fn allows_model_guard(item: &ast::Item) -> bool {
    item.attrs.iter().any(|a| {
        a.name.name == "allow"
            && a.args
                .iter()
                .flatten()
                .any(|x| matches!(&x.value.kind, ExprKind::Name(id) if id.name == "model_guard"))
    })
}
