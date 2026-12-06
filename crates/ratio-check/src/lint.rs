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

use std::collections::{HashMap, HashSet, VecDeque};

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{
    self, BinaryOp, Block, Catch, Condition, Else, Expr, ExprKind, FieldInit, ItemKind,
    PatternKind, StmtKind, UnaryOp,
};

use crate::analysis::{Effects, Results};
use crate::check::{Checker, FnKind, FnSig, ItemSig};
use crate::diag::Code;
use crate::stated::{self, Dep, Flow, Haystack, Row, STATED_EFFECTS, Src, StatedSummary};
use crate::tables::{ArgSource, CallInfo, ItemRef, Key, LocalId, Origin, PatRes, Res};
use crate::types::{EnumId, Ty, TypeId};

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
}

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
    global: &'r Global,
    /// The module's package, by its first module.
    package: usize,
    derived: HashSet<LocalId>,
    /// The enclosing guards: whether each is derived, and whether it is model-only.
    guards: Vec<(bool, bool)>,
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
    /// Whether the statement being walked holds a `?` on a derived `Result`: the
    /// statements after it are guarded by it).
    propagated: bool,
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
        binds: &'r [(usize, usize, LocalId)],
        global: &'r Global,
        package: usize,
    ) -> Self {
        St {
            module,
            results,
            binds,
            global,
            package,
            derived: HashSet::new(),
            guards: Vec::new(),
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
            stages: Vec::new(),
            stated: HashMap::new(),
            changed_s: false,
            sguards: Vec::new(),
            breaks: Vec::new(),
            raised: Vec::new(),
            cb_known: HashSet::new(),
            cb_params: HashMap::new(),
            seen: HashMap::new(),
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
    #[allow(
        clippy::too_many_lines,
        clippy::needless_range_loop,
        reason = "one pass over the items, then the reports of each kind; modules by index"
    )]
    pub(crate) fn lint(&mut self, results: &Results) {
        let mut found: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut trusted: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut errors: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut quotes: Vec<(ModuleId, Span, Vec<TypeId>, u8)> = Vec::new();
        let mut stated_errors: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut exposed: Vec<(usize, Vec<(Key, Flow)>)> = Vec::new();
        let binds = self.all_binds();
        let packages = self.packages();
        let global = self.stated_fixpoint(results, &binds, &packages);
        for m in 0..self.loaded.modules.len() {
            if !self.checked[m] {
                continue;
            }
            let module = ModuleId(m);
            let mut seen: Vec<(Key, Flow)> = Vec::new();
            for (index, item) in self.loaded.modules[m].ast.items.iter().enumerate() {
                let allowed = item.attrs.iter().any(|a| {
                    a.name.name == "allow"
                        && a.args.iter().flatten().any(|x| {
                            matches!(&x.value.kind, ExprKind::Name(id) if id.name == "model_guard")
                        })
                });
                let st = self.walk(module, index, results, &binds[m], &global, &packages, true);
                errors.extend(st.errors.into_iter().map(|(s, w)| (module, s, w)));
                quotes.extend(st.quotes.into_iter().map(|(s, t, k)| (module, s, t, k)));
                if !allowed {
                    found.extend(st.warnings.into_iter().map(|(s, w)| (module, s, w)));
                    trusted.extend(st.trust.into_iter().map(|(s, w)| (module, s, w)));
                }
                {
                    stated_errors.extend(st.stated_errors.into_iter().map(|(s, w)| (module, s, w)));
                    for (span, r) in st.fn_values {
                        let Origin::Module(om) = r.origin else {
                            continue;
                        };
                        let reach = global
                            .summaries
                            .get(&(om, r.index))
                            .map_or_else(|| self.reach_all(r, global.formal), |s| s.reach);
                        if reach.has_params() {
                            stated_errors.push((
                                module,
                                span,
                                "a function whose parameter reaches an input of a formal \
                                 evaluation cannot be named as a value: its calls' arguments \
                                 cannot be checked for values a model stated"
                                    .to_owned(),
                            ));
                        }
                    }
                    seen.extend(
                        st.seen
                            .into_iter()
                            .filter(|(_, f)| !f.s.is_empty() || !f.q.is_empty()),
                    );
                }
            }
            exposed.push((m, seen));
        }
        for (m, seen) in exposed {
            let table = &mut self.tables[m].stated;
            for (key, f) in seen {
                table.insert(
                    key,
                    crate::tables::Stated {
                        value: f.s.is_stated(),
                        quote: f.q.is_stated(),
                        from_params: f.s.has_params() || f.q.has_params(),
                    },
                );
            }
        }
        for (module, span, message) in found {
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
    fn all_binds(&self) -> Vec<Vec<(usize, usize, LocalId)>> {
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
    #[allow(clippy::too_many_arguments, reason = "the item and the shared tables")]
    fn walk<'r>(
        &self,
        module: ModuleId,
        index: usize,
        results: &'r Results,
        binds: &'r [(usize, usize, LocalId)],
        global: &'r Global,
        packages: &[usize],
        collect: bool,
    ) -> St<'r> {
        let item = &self.loaded.modules[module.0].ast.items[index];
        let mut st = St::new(module, results, binds, global, packages[module.0]);
        let (mut settled, mut settled_s) = (false, false);
        for _ in 0..MAX_ROUNDS {
            st.changed = false;
            st.changed_s = false;
            self.lint_item(&mut st, item);
            settled |= !st.changed;
            settled_s |= !st.changed_s;
            if settled && settled_s {
                break;
            }
        }
        if !settled || !settled_s {
            for (start, end, l) in binds {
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
                global.formal,
            );
            st.state_writes = (Dep::STATED, Dep::STATED);
        }
        st
    }

    /// Every parameter bit of `r`, for a summary that fails closed (missing, unsettled, or past
    /// the budget); none when the program makes no formal evaluation (`formal`), as nothing
    /// can reach one then.
    fn reach_all(&self, r: ItemRef, formal: bool) -> Dep {
        let mut reach = Dep::NONE;
        if !formal {
            return reach;
        }
        let n = match self.sig(r) {
            ItemSig::Fn(sig) => sig.params.len(),
            _ => 0,
        };
        for i in 0..n {
            reach |= Dep::value_of(i) | Dep::quote_of(i);
        }
        reach
    }

    /// Whether any checked module calls or names `formal.eval` or `think.formalise`.
    fn uses_formal(&self) -> bool {
        let formal = |r: &ItemRef| {
            matches!(
                self.builtin_names(*r),
                Some(("formal", "eval") | ("think", "formalise"))
            )
        };
        self.tables.iter().enumerate().any(|(m, table)| {
            self.checked[m]
                && (table
                    .res
                    .values()
                    .any(|r| matches!(r, Res::Item(r) if formal(r)))
                    || table
                        .calls
                        .values()
                        .any(|i| i.callee.as_ref().is_some_and(formal)))
        })
    }

    /// Each item's [`StatedSummary`] and each package's `state` bits, over the call graph: a
    /// worklist from every item, re-walking an item's callers when its summary grows. Past
    /// [`MAX_WALKS_PER_ITEM`] walks per item, every result and `state` counts as stated and
    /// every parameter as reaching an input.
    #[allow(clippy::too_many_lines, reason = "the graph, then the worklist")]
    fn stated_fixpoint(
        &self,
        results: &Results,
        binds: &[Vec<(usize, usize, LocalId)>],
        packages: &[usize],
    ) -> Global {
        let mut global = Global {
            packages: packages.to_vec(),
            formal: self.uses_formal(),
            ..Global::default()
        };
        let mut nodes: Vec<(ModuleId, usize)> = Vec::new();
        let mut node_of: HashMap<(ModuleId, usize), usize> = HashMap::new();
        let mut starts: Vec<Vec<(usize, usize)>> = vec![Vec::new(); self.loaded.modules.len()];
        for (m, starts) in starts.iter_mut().enumerate() {
            if !self.checked[m] {
                continue;
            }
            for (index, item) in self.loaded.modules[m].ast.items.iter().enumerate() {
                node_of.insert((ModuleId(m), index), nodes.len());
                nodes.push((ModuleId(m), index));
                starts.push((item.span.start, index));
                global
                    .summaries
                    .insert((ModuleId(m), index), StatedSummary::default());
            }
            starts.sort_unstable();
        }
        let mut callers: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        for (m, table) in self.tables.iter().enumerate() {
            if !self.checked[m] {
                continue;
            }
            for (key, r) in &table.res {
                let Res::Item(ItemRef {
                    origin: Origin::Module(to),
                    index,
                }) = r
                else {
                    continue;
                };
                let i = starts[m].partition_point(|(s, _)| *s <= key.start);
                let Some(&(_, from)) = i.checked_sub(1).and_then(|i| starts[m].get(i)) else {
                    continue;
                };
                if let (Some(&f), Some(&t)) = (
                    node_of.get(&(ModuleId(m), from)),
                    node_of.get(&(*to, *index)),
                ) {
                    callers[t].push(f);
                }
            }
        }
        for c in &mut callers {
            c.sort_unstable();
            c.dedup();
        }
        let in_package: Vec<usize> = nodes.iter().map(|(m, _)| packages[m.0]).collect();
        let mut queued = vec![true; nodes.len()];
        let mut work: VecDeque<usize> = (0..nodes.len()).collect();
        let budget = self
            .stated_budget
            .unwrap_or_else(|| nodes.len().saturating_mul(MAX_WALKS_PER_ITEM) + 1024);
        let mut spent = 0usize;
        while let Some(i) = work.pop_front() {
            queued[i] = false;
            spent += 1;
            if spent > budget {
                self.give_up(&mut global, &nodes);
                return global;
            }
            let (module, index) = nodes[i];
            let (summary, writes) = {
                let st = self.walk(
                    module,
                    index,
                    results,
                    &binds[module.0],
                    &global,
                    packages,
                    false,
                );
                (self.summary_of(&st, module, index), st.state_writes)
            };
            let old = global.summaries.entry((module, index)).or_default();
            let mut grown = summary;
            grown.result = (grown.result.0 | old.result.0, grown.result.1 | old.result.1);
            grown.reach |= old.reach;
            if grown.sections.len() == old.sections.len() {
                for (n, o) in grown.sections.iter_mut().zip(&old.sections) {
                    n.1 |= o.1;
                }
            }
            if grown != *old {
                *old = grown;
                for &c in &callers[i] {
                    if !queued[c] {
                        queued[c] = true;
                        work.push_back(c);
                    }
                }
            }
            let package = packages[module.0];
            let e = global.state.entry(package).or_default();
            let next = (e.0 | writes.0, e.1 | writes.1);
            if next != *e {
                *e = next;
                for (n, p) in in_package.iter().enumerate() {
                    if *p == package && !queued[n] {
                        queued[n] = true;
                        work.push_back(n);
                    }
                }
            }
        }
        global
    }

    /// The analysis did not settle within its budget: everything counts as stated, and every
    /// parameter reaches an input when the program makes a formal evaluation at all.
    fn give_up(&self, global: &mut Global, nodes: &[(ModuleId, usize)]) {
        for (module, index) in nodes {
            let r = ItemRef {
                origin: Origin::Module(*module),
                index: *index,
            };
            let reach = self.reach_all(r, global.formal);
            global.summaries.insert(
                (*module, *index),
                StatedSummary {
                    result: (Dep::STATED, Dep::STATED),
                    reach,
                    sections: Vec::new(),
                },
            );
        }
        for v in global.state.values_mut() {
            *v = (Dep::STATED, Dep::STATED);
        }
        for p in self.packages() {
            global.state.insert(p, (Dep::STATED, Dep::STATED));
        }
    }

    /// What a walked item exports.
    fn summary_of(&self, st: &St<'_>, module: ModuleId, index: usize) -> StatedSummary {
        let item = &self.loaded.modules[module.0].ast.items[index];
        let mut sections = Vec::new();
        if let ItemKind::Prompt(decl) = &item.kind {
            self.sections(st, &decl.body, &mut sections);
        }
        StatedSummary {
            result: st.result.bits(),
            reach: st.reach.params(),
            sections,
        }
    }

    /// A prompt's text `data` and `include` sections, with their bits from the last walk.
    fn sections(&self, st: &St<'_>, body: &ast::PromptBody, out: &mut Vec<(Option<String>, Dep)>) {
        use ast::SectionKind as S;
        let flow = |e: &Expr| {
            st.seen
                .get(&Key::from(e.span))
                .copied()
                .map_or(Dep::STATED, Flow::choice)
        };
        for section in &body.sections {
            // A `priority n` is an include of `model.prioritize(prompt { … }, n)`: its bits join
            // the section's.
            let level = section
                .priority
                .as_ref()
                .map_or(Dep::NONE, |p| flow(&p.value));
            match &section.kind {
                S::Data { value, label } => {
                    if self.text_at(st, value.span) {
                        out.push((label.as_ref().and_then(literal_text), flow(value) | level));
                    }
                }
                S::Include(e) => out.push((None, flow(e) | level)),
                // `include model.examples(…)`: the result of a model effect is stated.
                S::Examples { .. } => out.push((None, Dep::STATED)),
                S::If { then, else_, .. } => {
                    self.sections(st, then, out);
                    if let Some(e) = else_ {
                        self.sections(st, e, out);
                    }
                }
                S::For { body, .. } => self.sections(st, body, out),
                _ => {}
            }
        }
    }

    /// Whether the value at `span` may be text (a text `data` section's body).
    fn text_at(&self, st: &St<'_>, span: Span) -> bool {
        self.tables[st.module.0]
            .types
            .get(&Key::from(span))
            .is_none_or(|t| {
                matches!(
                    self.types.get(*t),
                    Ty::Str
                        | Ty::UntrustedStr
                        | Ty::UserText
                        | Ty::Brief
                        | Ty::Param(_)
                        | Ty::Var(_)
                        | Ty::Error
                )
            })
    }

    /// `C0054` where a generic declaration that may restore a value of its type parameters is
    /// instantiated at a type holding a `Quote`: by a call (`quotes`), or named as a value.
    fn quote_instances(
        &mut self,
        results: &Results,
        mut quotes: Vec<(ModuleId, Span, Vec<TypeId>, u8)>,
    ) {
        for (module, span, r, targs) in &results.value_uses {
            let Origin::Module(m) = r.origin else {
                continue;
            };
            let kinds = results
                .summaries
                .get(&(m, r.index))
                .map_or(0, |s| s.quote_generic);
            if kinds != 0 {
                quotes.push((*module, *span, targs.clone(), kinds));
            }
        }
        quotes.sort_by_key(|(m, s, _, k)| (*m, s.start, s.end, *k));
        quotes.dedup_by_key(|(m, s, _, k)| (*m, s.start, s.end, *k));
        for (module, span, targs, kinds) in quotes {
            if kinds & crate::analysis::VERIFIED_UNCHECKED != 0
                && let Some(t) = targs.iter().find(|t| self.types.holds_verified(**t))
            {
                let shown = self.types.display(*t);
                self.report(
                    Origin::Module(module),
                    Code::VerifiedUnminted,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to `cached`, `memo` or `once` cannot be instantiated at `{shown}`, which holds a `Verified`: nothing there can check one"
                    ),
                );
            }
            if kinds & crate::analysis::COMPUTED_UNCHECKED != 0
                && let Some(t) = targs.iter().find(|t| self.types.holds_computed(**t))
            {
                let shown = self.types.display(*t);
                self.report(
                    Origin::Module(module),
                    Code::ComputedUnminted,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to `json.decode`, a model's reply type, `cached`, `memo` or `once` cannot be instantiated at `{shown}`, which holds a `Computed`: nothing there can check one"
                    ),
                );
            }
            let Some(t) = targs.iter().find(|t| self.types.holds_quote(**t)) else {
                continue;
            };
            let shown = self.types.display(*t);
            for (bit, code, keepers) in [
                (
                    crate::analysis::QUOTE_UNCHECKED,
                    Code::QuoteUnchecked,
                    "`cached`, `memo`, `once` or `json.decode`",
                ),
                (
                    crate::analysis::QUOTE_NO_EVIDENCE,
                    Code::QuoteNoEvidence,
                    "`model.chat_as` or `think.steps`",
                ),
            ] {
                if kinds & bit == 0 {
                    continue;
                }
                self.report(
                    Origin::Module(module),
                    code,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to {keepers}                          cannot be instantiated at `{shown}`, which holds a `Quote`: nothing there                          can check one"
                    ),
                );
            }
        }
    }

    fn lint_item(&self, st: &mut St<'_>, item: &ast::Item) {
        match &item.kind {
            ItemKind::Fn(decl) => {
                self.stated_params(st, item, &decl.params);
                for p in &decl.params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                st.returned.push(Flow::CLEAN);
                let body = self.lint_body(st, &decl.body, decl.where_.as_ref());
                let ret = st.returned.pop().unwrap_or(Flow::ALL);
                st.result = body | ret;
            }
            ItemKind::Harness(decl) => {
                self.stated_params(st, item, &decl.params);
                if let Some(config) = &decl.config {
                    self.fields(st, &config.fields);
                }
                for p in &decl.params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                st.returned.push(Flow::CLEAN);
                let body = self.lint_body(st, &decl.body, decl.where_.as_ref());
                let ret = st.returned.pop().unwrap_or(Flow::ALL);
                st.result = body | ret;
            }
            ItemKind::Const(decl) => {
                self.ex(st, &decl.value);
            }
            ItemKind::State(decl) => {
                self.ex(st, &decl.value);
            }
            ItemKind::Prompt(decl) => {
                self.stated_params(st, item, &decl.params);
                st.result = self.prompt(st, &decl.body);
            }
            ItemKind::Test(decl) => {
                self.lint_block(st, &decl.body);
            }
            ItemKind::Import(_) | ItemKind::Type(_) | ItemKind::Enum(_) => {}
        }
    }

    /// The stated bits of a declaration's parameters: its own parameter bits, so its calls
    /// decide; or, where no call can be seen, stated (a `pub` harness, which another package or
    /// a model through `run_harness` may call, and a `@task` entry, whose brief another agent
    /// wrote); a `@turn` entry's `Turn` is the person's message and data, not stated; a suite
    /// scorer's `run` is stated except `spent` and `error`, the engine's measurements, and its
    /// `task` is the suite's own.
    fn stated_params(&self, st: &mut St<'_>, item: &ast::Item, params: &[ast::Param]) {
        let attr = |n: &str| item.attrs.iter().any(|a| a.name.name == n);
        let task = attr("task");
        let turn = attr("turn");
        let public_harness = item.public && matches!(item.kind, ItemKind::Harness(_));
        let named = |p: &ast::Param, name: &str| {
            matches!(&p.ty.kind, ast::TypeKind::Named { path, args }
                if args.is_empty() && path.len() == 1 && path[0].name == name)
        };
        let scorer = item.public
            && matches!(item.kind, ItemKind::Fn(_))
            && params.len() == 2
            && named(&params[0], "EvalTask")
            && named(&params[1], "RunRecord");
        for (i, p) in params.iter().enumerate() {
            let Some(PatRes::Bind(l)) = self.tables[st.module.0]
                .patterns
                .get(&Key::from(p.name.span))
                .copied()
            else {
                continue;
            };
            let (s, q) = if task || public_harness {
                (Dep::STATED, Dep::STATED)
            } else if turn || (scorer && i == 0) {
                (Dep::NONE, Dep::NONE)
            } else if scorer {
                st.clean_fields.insert(l, &["spent", "error"]);
                (Dep::STATED, Dep::STATED)
            } else {
                (Dep::value_of(i), Dep::quote_of(i))
            };
            st.add_local(l, s, q);
        }
    }

    /// Marks every binding inside `span` with `f`: derived when it is, and its stated bits.
    fn bind(st: &mut St<'_>, span: Span, f: Flow) {
        let from = st.binds.partition_point(|(s, _, _)| *s < span.start);
        let binds = st.binds;
        for (start, end, l) in &binds[from..] {
            if *start > span.end {
                break;
            }
            if *end <= span.end {
                if f.d && st.derived.insert(*l) {
                    st.changed = true;
                }
                st.add_local(*l, f.s, f.q);
            }
        }
    }

    /// The local a simple pattern (a bare name) binds.
    fn pattern_local(&self, st: &St<'_>, span: Span) -> Option<LocalId> {
        match self.tables[st.module.0].patterns.get(&Key::from(span)) {
            Some(PatRes::Bind(l)) => Some(*l),
            _ => None,
        }
    }

    /// Whether the expression at `span` has a type that may hold untrusted text (function
    /// types aside: a function is not data).
    fn tainted_at(&self, st: &St<'_>, span: Span) -> bool {
        self.tables[st.module.0]
            .types
            .get(&Key::from(span))
            .is_some_and(|t| {
                !matches!(self.types.get(*t), Ty::Fn(..) | Ty::Harness(..))
                    && self.types.tainted(*t)
            })
    }

    /// A block. A bind of a chain block guards the statements after it by its source (the
    /// closure the rest becomes is the callback of `and_then`), and so does a `?` on a derived
    /// `Result`.
    /// An item's body with its `where` bindings first, as one list of statements (they are
    /// lowered so): a `?` in a binding guards the body.
    fn lint_body(&self, st: &mut St<'_>, body: &Block, where_: Option<&Block>) -> Flow {
        let stmts: Vec<&ast::Stmt> = where_
            .map_or(&[][..], |w| &w.stmts[..])
            .iter()
            .chain(&body.stmts)
            .collect();
        self.lint_stmts(st, &stmts)
    }

    fn lint_block(&self, st: &mut St<'_>, block: &Block) -> Flow {
        let stmts: Vec<&ast::Stmt> = block.stmts.iter().collect();
        self.lint_stmts(st, &stmts)
    }

    #[allow(clippy::too_many_lines, reason = "one arm per kind of statement")]
    fn lint_stmts(&self, st: &mut St<'_>, stmts: &[&ast::Stmt]) -> Flow {
        let mut last = Flow::CLEAN;
        let mut pushed = 0usize;
        let mut spushed = 0usize;
        let outer = std::mem::take(&mut st.propagated);
        let mut any = false;
        let mut chain = Flow::CLEAN;
        for (i, stmt) in stmts.iter().enumerate() {
            st.propagated = false;
            let value = match &stmt.kind {
                StmtKind::Bind { pattern, value } => {
                    let f = self.ex(st, value);
                    chain |= f;
                    // A closure's parameter, as every bound value of a chain.
                    Self::bind(st, pattern.span, Flow { d: true, ..f });
                    st.guards.push((f.d, f.d));
                    pushed += 1;
                    st.sguards.push(f.choice());
                    spushed += 1;
                    Flow::CLEAN
                }
                StmtKind::Let { pattern, value, .. } => {
                    let f = self.ex(st, value);
                    Self::bind(st, pattern.span, f);
                    self.bind_fn_value(st, pattern.span, value);
                    if matches!(pattern.kind, PatternKind::Name(_))
                        && let Some(m) = self.maker_call(st, value)
                        && let Some(l) = self.pattern_local(st, pattern.span)
                    {
                        st.exempt.insert(l, m);
                    }
                    Flow::CLEAN
                }
                StmtKind::Var { name, value, .. } => {
                    let f = self.ex(st, value);
                    Self::bind(st, name.span, f);
                    if let Some(m) = self.maker_call(st, value)
                        && let Some(l) = self.pattern_local(st, name.span)
                    {
                        st.exempt.insert(l, m);
                    }
                    Flow::CLEAN
                }
                StmtKind::Assign { target, value, .. } => {
                    let f = self.ex(st, value);
                    let derived = f.d || st.guards.iter().any(|(d, _)| *d);
                    let chosen = f.chosen(st.sguard());
                    self.ex(st, target);
                    let mut root = target;
                    while let ExprKind::Member { object, .. } | ExprKind::Index { object, .. } =
                        &root.kind
                    {
                        root = object;
                    }
                    let local = match self.tables[st.module.0].res.get(&Key::from(root.span)) {
                        Some(Res::Local(l)) => Some(*l),
                        _ => None,
                    };
                    if derived && local.is_some_and(|l| st.derived.insert(l)) {
                        st.changed = true;
                    }
                    if let Some(l) = local {
                        st.add_local(l, chosen.s, chosen.q);
                        if st.reassigned.insert(l) {
                            st.changed_s = true;
                        }
                    }
                    Flow::CLEAN
                }
                StmtKind::Defer(b) => {
                    self.lint_block(st, b);
                    Flow::CLEAN
                }
                StmtKind::Expr(e) => self.ex(st, e),
            };
            if st.propagated {
                st.guards.push((true, true));
                pushed += 1;
                any = true;
            }
            if i + 1 == stmts.len() {
                last = value;
            }
        }
        for _ in 0..pushed {
            st.guards.pop();
        }
        for _ in 0..spushed {
            st.sguards.pop();
        }
        st.propagated = outer || any;
        // A chain block's value is decided by every bind (each `and_then` adds its receiver's
        // labels).
        last | chain
    }

    /// Expressions evaluated in order: after one holding a `?` on a derived `Result`, the rest
    /// are guarded by it, as later statements are.
    fn siblings<'e>(&self, st: &mut St<'_>, xs: impl Iterator<Item = &'e Expr>) -> Flow {
        let outer = std::mem::take(&mut st.propagated);
        let mut d = Flow::CLEAN;
        let mut pushed = false;
        for x in xs {
            d |= self.ex(st, x);
            if st.propagated && !pushed {
                st.guards.push((true, true));
                pushed = true;
            }
        }
        if pushed {
            st.guards.pop();
        }
        st.propagated |= outer;
        d
    }

    /// Whether `r` is a combinator that calls its callback on one branch only:
    /// the callback is guarded by the receiver.
    fn branching(&self, r: crate::tables::ItemRef) -> bool {
        let Origin::Std(s) = r.origin else {
            return false;
        };
        let module = self.std[s].name;
        let name = crate::check::item_name(&self.item(r).kind).map(|i| i.name.as_str());
        matches!(
            (module, name),
            (
                "either",
                Some("map" | "and_then" | "map_err" | "or_else" | "unwrap_or_else")
            ) | (
                "maybe",
                Some("map" | "and_then" | "or_else" | "unwrap_or_else" | "filter")
            )
        )
    }

    /// A comprehension: the `for` patterns bind as closure parameters do (derived) with the
    /// stated bits of what they iterate, and each `if` clause guards the element and every
    /// later clause. Its value is derived when its source, element or any condition is
    /// (filter semantics), and stated likewise.
    fn lint_comprehension(
        &self,
        st: &mut St<'_>,
        element: &Expr,
        clauses: &[ast::CompClause],
    ) -> Flow {
        let mut d = Flow::CLEAN;
        let mut pushed = 0usize;
        for clause in clauses {
            match &clause.kind {
                ast::CompClauseKind::For { pattern, iter } => {
                    let f = self.ex(st, iter);
                    d |= f;
                    Self::bind(st, pattern.span, Flow { d: true, ..f });
                }
                ast::CompClauseKind::If(c) => {
                    let (gd, gm, gf) = self.cond(st, c);
                    d |= Flow {
                        d: gd,
                        s: gf.choice(),
                        q: gf.choice(),
                    };
                    st.guards.push((gd, gm));
                    st.sguards.push(gf.choice());
                    pushed += 1;
                }
            }
        }
        d |= self.ex(st, element);
        for _ in 0..pushed {
            st.guards.pop();
            st.sguards.pop();
        }
        d
    }

    /// What `e` is: derived, and its stated bits.
    fn ex(&self, st: &mut St<'_>, e: &Expr) -> Flow {
        if st.depth >= self.max_depth {
            return Flow::ALL;
        }
        st.depth += 1;
        let mut f = self.ex_inner(st, e);
        st.depth -= 1;
        f.d = f.d || self.tainted_at(st, e.span);
        st.seen.insert(Key::from(e.span), f);
        f
    }

    /// A condition: whether it is derived, whether it is model-only, and its flow.
    fn cond(&self, st: &mut St<'_>, e: &Expr) -> (bool, bool, Flow) {
        if st.depth >= self.max_depth {
            return (true, true, Flow::ALL);
        }
        st.depth += 1;
        let out = self.cond_inner(st, e);
        st.depth -= 1;
        out
    }

    fn cond_inner(&self, st: &mut St<'_>, e: &Expr) -> (bool, bool, Flow) {
        match &e.kind {
            ExprKind::Paren(inner) => self.cond(st, inner),
            ExprKind::Unary {
                op: UnaryOp::Not,
                operand,
            } => self.cond(st, operand),
            ExprKind::Binary {
                op: op @ (BinaryOp::And | BinaryOp::Or),
                lhs,
                rhs,
            } => {
                let (d1, m1, f1) = self.cond(st, lhs);
                st.guards.push((d1, m1));
                st.sguards.push(f1.choice());
                let (d2, m2, f2) = self.cond(st, rhs);
                st.guards.pop();
                st.sguards.pop();
                let model = if *op == BinaryOp::And {
                    m1 && m2
                } else {
                    m1 || m2
                };
                (d1 || d2, model, f1 | f2)
            }
            _ => {
                let f = self.ex(st, e);
                (f.d, f.d, f)
            }
        }
    }

    fn guarded<T>(st: &mut St<'_>, guard: (bool, bool), f: impl FnOnce(&mut St<'_>) -> T) -> T {
        st.guards.push(guard);
        let out = f(st);
        st.guards.pop();
        out
    }

    /// Runs `f` under a stated condition with bits `by`.
    fn sguarded<T>(st: &mut St<'_>, by: Dep, f: impl FnOnce(&mut St<'_>) -> T) -> T {
        st.sguards.push(by);
        let out = f(st);
        st.sguards.pop();
        out
    }

    fn fields(&self, st: &mut St<'_>, fields: &[FieldInit]) -> Flow {
        let mut d = Flow::CLEAN;
        for f in fields {
            d |= match f {
                FieldInit::Field { value, .. } | FieldInit::Spread(value) => self.ex(st, value),
                FieldInit::Shorthand(id) => {
                    let mut flow = match self.tables[st.module.0].res.get(&Key::from(id.span)) {
                        Some(Res::Local(l)) => st.local(*l),
                        _ => Flow::CLEAN,
                    };
                    flow.d = flow.d || self.tainted_at(st, id.span);
                    st.seen.insert(Key::from(id.span), flow);
                    flow
                }
            };
        }
        d
    }

    fn prompt(&self, st: &mut St<'_>, body: &ast::PromptBody) -> Flow {
        if st.depth >= self.max_depth {
            return Flow::ALL;
        }
        st.depth += 1;
        let d = self.prompt_inner(st, body);
        st.depth -= 1;
        d
    }

    fn prompt_inner(&self, st: &mut St<'_>, body: &ast::PromptBody) -> Flow {
        use ast::SectionKind as S;
        let mut d = Flow::CLEAN;
        for section in &body.sections {
            // A `priority n` decides what `model.fit` drops, so it is read as the section is.
            let level = section
                .priority
                .as_ref()
                .map_or(Flow::CLEAN, |p| self.ex(st, &p.value));
            let flow = match &section.kind {
                S::System(e)
                | S::Instruct(e)
                | S::Task(e)
                | S::Note(e)
                | S::Steps(e)
                | S::Context(e)
                | S::Include(e) => self.ex(st, e),
                S::Examples { pool, args } => {
                    // `include model.examples(…)` written out: a model effect where it runs, a
                    // raise that may depend on its arguments, and a stated result.
                    let mut given = self.ex(st, pool);
                    for arg in args {
                        given |= self.ex(st, &arg.value);
                    }
                    if let Some(top) = st.acc.last_mut() {
                        *top = top.union(Effects::MODEL);
                    }
                    let raises = given.choice() | st.sguard();
                    if let Some(top) = st.raised.last_mut() {
                        *top |= raises;
                    }
                    // `builtin_stated` for a model effect with a `Prompt` result: stated, and no
                    // quotes (`holds_evidence` is false for a prompt).
                    Flow {
                        d: true,
                        s: Dep::STATED,
                        q: Dep::NONE,
                    }
                }
                S::Data { value, label } | S::Image { value, label } => {
                    let v = self.ex(st, value);
                    match label {
                        Some(l) => self.ex(st, l) | v,
                        None => v,
                    }
                }
                S::Example { input, output } => {
                    let a = self.ex(st, input);
                    self.ex(st, output) | a
                }
                S::Format(_) => Flow::CLEAN,
                S::If { cond, then, else_ } => {
                    let (gd, gm, gf) = self.cond(st, cond);
                    let inner = Self::guarded(st, (gd, gm), |st| {
                        Self::sguarded(st, gf.choice(), |st| {
                            let a = self.prompt(st, then);
                            match else_ {
                                Some(x) => self.prompt(st, x) | a,
                                None => a,
                            }
                        })
                    });
                    Flow {
                        d: inner.d || gd,
                        ..inner.chosen(gf.choice())
                    }
                }
                S::For {
                    pattern,
                    iter,
                    body,
                } => {
                    let f = self.ex(st, iter);
                    Self::bind(st, pattern.span, f);
                    let b = self.prompt(st, body);
                    Flow {
                        d: b.d,
                        s: b.s | f.choice(),
                        q: b.q | f.choice(),
                    }
                }
            };
            d |= level | flow;
            // `include model.prioritize(prompt { S }, n)` written out: a priority outside 1 to
            // 9 raises `Invalid`, so whether it raises depends on the priority and the section,
            // as a call on what it is given. A literal in range cannot raise.
            if let Some(p) = &section.priority
                && !matches!(p.value.kind, ExprKind::Lit(ast::Lit::Int(1..=9)))
            {
                let raises = (level | flow).choice() | st.sguard();
                if let Some(top) = st.raised.last_mut() {
                    *top |= raises;
                }
            }
        }
        d
    }

    /// Whether a pattern always matches (a binding or `_`), so it is no guard.
    fn catch_all(&self, st: &St<'_>, p: &ast::Pattern) -> bool {
        match &p.kind {
            PatternKind::Wildcard => true,
            PatternKind::Name(_) => matches!(
                self.tables[st.module.0].patterns.get(&Key::from(p.span)),
                Some(PatRes::Bind(_))
            ),
            _ => false,
        }
    }

    /// The arms of a `match` or `catch` over a scrutinee that is derived or not, and whose
    /// choice of arm has the stated bits `choice` (none for one arm without a guard, or for
    /// the tag of a `Formalised` straight from `think.formalise`). A bound variable has the
    /// scrutinee's bits and `bind`'s (the choice's, except where the tag says only whether a
    /// value exists); the value has the arms' and, when more than one arm gives a value, the
    /// choice's. An arm that returns or raises gives no value: what it hands on is chosen
    /// where it goes (the item's result, the enclosing `try`).
    fn arms(
        &self,
        st: &mut St<'_>,
        scrutinee: Flow,
        (choice, bind): (Dep, Dep),
        arms: &[ast::Arm],
    ) -> Flow {
        let mut d = Flow::derived(scrutinee.d);
        let giving = arms.iter().filter(|a| !diverges(&a.body)).count();
        for arm in arms {
            Self::bind(st, arm.pattern.span, scrutinee.chosen(bind));
            let catch_all = self.catch_all(st, &arm.pattern);
            let guard = arm.guard.as_ref().map(|g| self.cond(st, g));
            let pushed = match (catch_all, guard) {
                (true, None) => None,
                (true, Some((gd, gm, _))) => Some((gd, gm)),
                (false, None) => Some((scrutinee.d, scrutinee.d)),
                (false, Some((gd, gm, _))) => Some((scrutinee.d || gd, scrutinee.d && gm)),
            };
            let by = choice | guard.map_or(Dep::NONE, |(_, _, f)| f.choice());
            let v = Self::sguarded(st, by, |st| match pushed {
                Some(g) => Self::guarded(st, g, |st| self.ex(st, &arm.body)),
                None => self.ex(st, &arm.body),
            });
            d |= if diverges(&arm.body) {
                Flow::derived(v.d)
            } else if giving > 1 {
                v.chosen(by)
            } else {
                v
            };
        }
        if giving > 1 { d.chosen(choice) } else { d }
    }

    /// Whether choosing among these arms is a choice (more than one arm, or a guard).
    fn chooses(arms: &[ast::Arm]) -> bool {
        arms.len() > 1 || arms.iter().any(|a| a.guard.is_some())
    }

    /// The stated bits of a condition that chooses between values.
    fn choice_of(&self, st: &St<'_>, scrutinee: &Expr, flow: Flow) -> Dep {
        if self.exempt(st, scrutinee) {
            Dep::NONE
        } else {
            flow.choice()
        }
    }

    #[allow(clippy::too_many_lines, reason = "one arm per kind of expression")]
    fn ex_inner(&self, st: &mut St<'_>, e: &Expr) -> Flow {
        match &e.kind {
            ExprKind::Lit(ast::Lit::Str(s)) => {
                let mut d = Flow::CLEAN;
                for part in &s.parts {
                    if let ast::StrPart::Interp { expr, .. } = part {
                        d |= self.ex(st, expr);
                    }
                }
                d
            }
            ExprKind::Lit(_) | ExprKind::Error | ExprKind::Continue => Flow::CLEAN,
            ExprKind::Receiver => st.stages.last().copied().unwrap_or(Flow::ALL),
            ExprKind::Comprehension { element, clauses } => {
                self.lint_comprehension(st, element, clauses)
            }
            ExprKind::Propagate(x) => {
                let d = self.ex(st, x);
                if d.d {
                    st.propagated = true;
                }
                let by = d.choice() | st.sguard();
                if let Some(top) = st.raised.last_mut() {
                    *top |= by;
                }
                d
            }
            ExprKind::Implicit { hole, body } => {
                let p = Self::cb_param(st, e, 0);
                Self::bind(st, *hole, Flow { d: true, ..p });
                self.closure_body(st, e, |this, st| {
                    let outer = std::mem::take(&mut st.propagated);
                    let gives = this.ex(st, body);
                    st.propagated = outer;
                    gives
                });
                Flow::CLEAN
            }
            ExprKind::Placeholder | ExprKind::Name(_) => self.name_flow(st, e, true),
            ExprKind::Paren(x) => self.ex(st, x),
            ExprKind::Raise(x) => {
                let d = self.ex(st, x);
                let by = d.choice() | st.sguard();
                if let Some(top) = st.raised.last_mut() {
                    *top |= by;
                }
                d
            }
            ExprKind::Return(x) => {
                let d = match x {
                    Some(x) => self.ex(st, x),
                    None => Flow::CLEAN,
                };
                let by = st.sguard();
                if let Some(top) = st.returned.last_mut() {
                    top.d |= d.d;
                    top.s |= d.s | by;
                    top.q |= d.q | by;
                }
                d
            }
            ExprKind::Break(x) => {
                let d = match x {
                    Some(x) => self.ex(st, x),
                    None => Flow::CLEAN,
                };
                let by = st.sguard();
                if let Some(top) = st.breaks.last_mut() {
                    *top |= Flow {
                        d: false,
                        ..d.chosen(by)
                    };
                }
                d
            }
            // Every part is walked (for its effects), so no short circuit.
            ExprKind::Tuple(xs) => self.siblings(st, xs.iter()),
            ExprKind::Par(xs) | ExprKind::Race(xs) => {
                let mut d = Flow::CLEAN;
                for x in xs {
                    d |= self.ex(st, x);
                }
                d
            }
            ExprKind::List(items) => {
                let mut d = Flow::CLEAN;
                for x in items {
                    d |= self.ex(st, &x.expr);
                }
                d
            }
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                self.fields(st, &lit.fields)
            }
            ExprKind::Block(b) | ExprKind::Do(b) => self.lint_block(st, b),
            ExprKind::Loop(b) => {
                st.breaks.push(Flow::CLEAN);
                let v = self.lint_block(st, b);
                let broke = st.breaks.pop().unwrap_or(Flow::ALL);
                Flow {
                    d: v.d,
                    s: v.s | broke.s,
                    q: v.q | broke.q,
                }
            }
            ExprKind::Unary { operand, .. } => self.ex(st, operand),
            ExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::Pipe => {
                    let left = self.ex(st, lhs);
                    if crate::call::stage_receiver(rhs) {
                        st.stages.push(left);
                        let d = self.ex(st, rhs);
                        st.stages.pop();
                        return d;
                    }
                    match &rhs.kind {
                        ExprKind::Call { callee, args, .. } => {
                            self.lint_call(st, e.span, Some(callee), args, (left, Some(lhs)))
                        }
                        _ => self.lint_call(st, e.span, Some(rhs), &[], (left, Some(lhs))),
                    }
                }
                BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce => {
                    let (gd, gm, gf) = self.cond(st, lhs);
                    let r = Self::guarded(st, (gd, gm), |st| {
                        Self::sguarded(st, gf.choice(), |st| self.ex(st, rhs))
                    });
                    Flow {
                        d: r.d || gd,
                        s: r.s | gf.s,
                        q: r.q | gf.q,
                    }
                }
                _ => {
                    let a = self.ex(st, lhs);
                    self.ex(st, rhs) | a
                }
            },
            ExprKind::Call { callee, args, .. }
                if self.tables[st.module.0].sugar.get(&Key::from(e.span))
                    == Some(&crate::tables::Sugar::UnwrapOr) =>
            {
                // `x.unwrap_or(d)` is `x ?? d`: `x` guards `d`.
                let (x, d) = match (&callee.kind, args.as_slice()) {
                    (_, [x, d]) => (&x.value, &d.value),
                    (ExprKind::Member { object, .. }, [d]) => (&**object, &d.value),
                    _ => return Flow::ALL,
                };
                let (gd, gm, gf) = self.cond(st, x);
                let r = Self::guarded(st, (gd, gm), |st| {
                    Self::sguarded(st, gf.choice(), |st| self.ex(st, d))
                });
                Flow {
                    d: r.d || gd,
                    s: r.s | gf.s,
                    q: r.q | gf.q,
                }
            }
            ExprKind::Call { callee, args, .. } => {
                self.lint_call(st, e.span, Some(callee), args, (Flow::CLEAN, None))
            }
            ExprKind::Member { object, name, .. } => {
                let module = matches!(
                    self.tables[st.module.0].res.get(&Key::from(object.span)),
                    Some(Res::Module(_))
                );
                if module {
                    return self.name_flow(st, e, true);
                }
                let obj = self.ex(st, object);
                self.member_flow(st, obj, object, &name.name)
            }
            ExprKind::Index { object, index } => {
                let a = self.ex(st, object);
                self.ex(st, index) | a
            }
            ExprKind::WithOverride { call, config } => {
                let a = self.ex(st, call);
                self.fields(st, &config.fields) | a
            }
            ExprKind::If { cond, then, else_ } => {
                let (gd, gm, by) = match &**cond {
                    Condition::Expr(c) => {
                        let (gd, gm, gf) = self.cond(st, c);
                        (gd, gm, gf.choice())
                    }
                    Condition::Let { pattern, value } => {
                        let f = self.ex(st, value);
                        let by = self.choice_of(st, value, f);
                        let bind = if self.bind_exempt(st, value) {
                            Dep::NONE
                        } else {
                            by
                        };
                        Self::bind(st, pattern.span, f.chosen(bind));
                        (f.d, f.d, by)
                    }
                };
                // A branch that returns or raises gives no value: the other is no choice.
                let gives = |b: Flow, div: bool| if div { Flow::derived(b.d) } else { b };
                let (then_div, else_div) = match else_.as_deref() {
                    Some(Else::Block(b)) => (block_diverges(then), block_diverges(b)),
                    Some(Else::If(x)) => (block_diverges(then), diverges(x)),
                    None => (false, false),
                };
                let inner = Self::guarded(st, (gd, gm), |st| {
                    Self::sguarded(st, by, |st| {
                        let a = gives(self.lint_block(st, then), then_div);
                        let b = match else_.as_deref() {
                            Some(Else::If(x)) => self.ex(st, x),
                            Some(Else::Block(b)) => self.lint_block(st, b),
                            None => Flow::CLEAN,
                        };
                        a | gives(b, else_div)
                    })
                });
                let chosen = if then_div || else_div {
                    inner
                } else {
                    inner.chosen(by)
                };
                Flow {
                    d: inner.d || gd,
                    ..chosen
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                let s = self.ex(st, scrutinee);
                let choice = if Self::chooses(arms) {
                    self.choice_of(st, scrutinee, s)
                } else {
                    Dep::NONE
                };
                let bind = if self.bind_exempt(st, scrutinee) {
                    Dep::NONE
                } else {
                    choice
                };
                self.arms(st, s, (choice, bind), arms)
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                let f = self.ex(st, iter);
                Self::bind(st, pattern.span, f);
                st.breaks.push(Flow::CLEAN);
                Self::sguarded(st, f.choice(), |st| self.lint_block(st, body));
                st.breaks.pop();
                Flow::CLEAN
            }
            ExprKind::While { cond, body } => {
                let (gd, gm, by) = match &**cond {
                    Condition::Expr(c) => {
                        let (gd, gm, gf) = self.cond(st, c);
                        (gd, gm, gf.choice())
                    }
                    Condition::Let { pattern, value } => {
                        let f = self.ex(st, value);
                        let by = self.choice_of(st, value, f);
                        Self::bind(st, pattern.span, f.chosen(by));
                        (f.d, f.d, by)
                    }
                };
                st.breaks.push(Flow::CLEAN);
                Self::guarded(st, (gd, gm), |st| {
                    Self::sguarded(st, by, |st| self.lint_block(st, body))
                });
                st.breaks.pop();
                Flow::CLEAN
            }
            ExprKind::Repeat { count, body } => {
                let c = self.ex(st, count);
                st.breaks.push(Flow::CLEAN);
                Self::sguarded(st, c.choice(), |st| self.lint_block(st, body));
                st.breaks.pop();
                Flow::CLEAN
            }
            ExprKind::Try { body, catch } => {
                st.raised.push(Dep::NONE);
                st.acc.push(Effects::NONE);
                let d = self.lint_block(st, body);
                let made = st.acc.pop().unwrap_or(Effects::ALL);
                if let Some(top) = st.acc.last_mut() {
                    *top = top.union(made);
                }
                let raised = st.raised.pop().unwrap_or(Dep::STATED);
                // Whether the body raised is the choice: a model's effect may fail on the
                // model's say, and a raise or a call may depend on what it was given.
                let by = raised
                    | if made.intersects(STATED_EFFECTS) {
                        Dep::STATED
                    } else {
                        Dep::NONE
                    };
                if let Some(top) = st.raised.last_mut() {
                    *top |= raised;
                }
                // A caught error comes from an effect: what it says is derived, and stated.
                let (c, catch_gives) = match catch {
                    Catch::Arms(arms) => (
                        self.arms(st, Flow::stated(true), (by, by), arms),
                        arms.iter().any(|a| !diverges(&a.body)),
                    ),
                    Catch::Bind { name, body } => {
                        Self::bind(st, name.span, Flow::stated(true));
                        let b = Self::guarded(st, (true, true), |st| {
                            Self::sguarded(st, by, |st| self.lint_block(st, body))
                        });
                        if block_diverges(body) {
                            (Flow::derived(true), false)
                        } else {
                            (Flow { d: true, ..b }, true)
                        }
                    }
                };
                // Whether the body raised chooses between values only when both the body and
                // a catch give one: a catch that returns or raises is no choice.
                let body_gives = !block_diverges(body);
                let d = if body_gives { d } else { Flow::derived(d.d) };
                let choice = if body_gives && catch_gives {
                    by
                } else {
                    Dep::NONE
                };
                Flow {
                    d: d.d || c.d,
                    s: d.s | c.s | choice,
                    q: d.q | c.q | choice,
                }
            }
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => {
                self.ex(st, duration);
                let a = self.lint_block(st, body);
                match else_ {
                    Some(b) => self.lint_block(st, b) | a,
                    None => a,
                }
            }
            ExprKind::With { config, body } => {
                self.fields(st, &config.fields);
                self.lint_block(st, body)
            }
            ExprKind::Closure { params, body } => {
                for (i, p) in params.iter().enumerate() {
                    let f = Self::cb_param(st, e, i);
                    Self::bind(st, p.pattern.span, Flow { d: true, ..f });
                }
                self.closure_body(st, e, |this, st| {
                    let outer = std::mem::take(&mut st.propagated);
                    let gives = this.ex(st, body);
                    st.propagated = outer;
                    gives
                });
                Flow::CLEAN
            }
            ExprKind::FnExpr { params, body, .. } => {
                for p in params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                for (i, p) in params.iter().enumerate() {
                    let f = Self::cb_param(st, e, i);
                    if let Some(l) = self.pattern_local(st, p.name.span) {
                        st.add_local(l, f.s, f.q);
                    }
                }
                self.closure_body(st, e, |this, st| this.lint_block(st, body));
                Flow::CLEAN
            }
            ExprKind::Prompt(body) => self.prompt(st, body),
        }
    }

    /// The stated bits of parameter `i` of the closure `e`: from the callback row of the
    /// built-in it is passed to, or stated (a closure called anywhere else).
    fn cb_param(st: &St<'_>, e: &Expr, i: usize) -> Flow {
        let key = span_key(e);
        if st.cb_known.contains(&key) {
            let (s, q) = st
                .cb_params
                .get(&key)
                .and_then(|p| p.get(i))
                .copied()
                .unwrap_or_default();
            Flow { d: false, s, q }
        } else {
            Flow::stated(false)
        }
    }

    /// Walks a closure's body with its own effect, `return` and `raise` frames, and records
    /// what it may do and return.
    fn closure_body(
        &self,
        st: &mut St<'_>,
        e: &Expr,
        walk: impl FnOnce(&Self, &mut St<'_>) -> Flow,
    ) {
        st.acc.push(Effects::NONE);
        st.returned.push(Flow::CLEAN);
        st.raised.push(Dep::NONE);
        let breaks = std::mem::take(&mut st.breaks);
        let gives = walk(self, st);
        st.breaks = breaks;
        st.raised.pop();
        let returned = st.returned.pop().unwrap_or(Flow::ALL);
        let made = st.acc.pop().unwrap_or(Effects::ALL);
        st.closures.insert(span_key(e), made);
        st.closure_flow.insert(span_key(e), gives | returned);
    }

    /// A name: a local's flow, or a declaration's (clean: constants are constant). A
    /// declaration of a checked module named as a value (not called) is noted.
    fn name_flow(&self, st: &mut St<'_>, e: &Expr, as_value: bool) -> Flow {
        match self.tables[st.module.0].res.get(&Key::from(e.span)) {
            Some(Res::Local(l)) => st.local(*l),
            Some(Res::Item(r)) => {
                if as_value
                    && matches!(r.origin, Origin::Module(_))
                    && matches!(self.sig(*r), ItemSig::Fn(_))
                {
                    st.fn_values.push((e.span, *r));
                }
                Flow::CLEAN
            }
            _ => Flow::CLEAN,
        }
    }

    /// A field of a value with flow `obj`. A `Quote`'s `text` and `label` are as stated as its
    /// haystack (its quote bit), and a `Computed`'s `value` as its quote bit (stated only when
    /// a stated condition chose it); their other fields (`start`, `matches`, `object`, …) have
    /// the value's own bits too. A scorer's `run.spent` and `run.error` are not stated.
    fn member_flow(&self, st: &St<'_>, obj: Flow, object: &Expr, field: &str) -> Flow {
        if let ExprKind::Name(_) = &bare(object).kind
            && let Some(Res::Local(l)) = self.tables[st.module.0].res.get(&Key::from(object.span))
            && st
                .clean_fields
                .get(l)
                .is_some_and(|clean| clean.contains(&field))
        {
            return Flow::derived(obj.d);
        }
        let ty = self.tables[st.module.0]
            .types
            .get(&Key::from(object.span))
            .map(|t| self.types.get(*t));
        let (evidence, own) = match ty {
            Some(Ty::Quote) => (true, matches!(field, "text" | "label")),
            Some(Ty::Computed(_)) => (true, field == "value"),
            _ => (false, false),
        };
        if !evidence {
            return obj;
        }
        let q = if own { obj.q } else { obj.s | obj.q };
        Flow { d: obj.d, s: q, q }
    }

    /// Whether a value of type `t` holds a `Quote` (with `computed`, or a `Computed`). Function
    /// types hold no data; a type parameter may hold anything. Deeper than [`MAX_FN_DEPTH`], it
    /// may.
    fn holds_evidence(
        &self,
        t: TypeId,
        computed: bool,
        depth: usize,
        seen: &mut Vec<EnumId>,
    ) -> bool {
        if depth > MAX_FN_DEPTH {
            return true;
        }
        let deeper = depth + 1;
        match self.types.get(t) {
            Ty::Quote | Ty::Param(_) => true,
            Ty::Computed(_) => computed,
            Ty::Option(a) | Ty::List(a) | Ty::Task(a) | Ty::Untrusted(a) | Ty::Secret(a) => {
                self.holds_evidence(*a, computed, deeper, seen)
            }
            Ty::Map(k, v) => {
                self.holds_evidence(*k, computed, deeper, seen)
                    || self.holds_evidence(*v, computed, deeper, seen)
            }
            Ty::Tuple(items) => items
                .iter()
                .any(|i| self.holds_evidence(*i, computed, deeper, seen)),
            Ty::Record(fields) => fields
                .iter()
                .any(|f| self.holds_evidence(f.ty, computed, deeper, seen)),
            Ty::Enum(id, args) => {
                if args
                    .iter()
                    .any(|a| self.holds_evidence(*a, computed, deeper, seen))
                {
                    return true;
                }
                if seen.contains(id) {
                    return false;
                }
                seen.push(*id);
                self.types
                    .enum_def(*id)
                    .variants
                    .iter()
                    .filter_map(|v| v.payload)
                    .any(|p| self.holds_evidence(p, computed, deeper, seen))
            }
            _ => false,
        }
    }

    /// Whether a built-in's declared result type `t` names `Quote` itself (not through a type
    /// parameter, which passes its arguments' values on): the built-in makes quotes.
    fn declares_quote(&self, t: TypeId, depth: usize) -> bool {
        if depth > MAX_FN_DEPTH {
            return true;
        }
        let deeper = depth + 1;
        match self.types.get(t) {
            Ty::Quote => true,
            Ty::Option(a) | Ty::List(a) | Ty::Task(a) | Ty::Untrusted(a) | Ty::Secret(a) => {
                self.declares_quote(*a, deeper)
            }
            Ty::Map(k, v) => self.declares_quote(*k, deeper) || self.declares_quote(*v, deeper),
            Ty::Tuple(items) => items.iter().any(|i| self.declares_quote(*i, deeper)),
            Ty::Record(fields) => fields.iter().any(|f| self.declares_quote(f.ty, deeper)),
            Ty::Enum(_, args) => args.iter().any(|a| self.declares_quote(*a, deeper)),
            _ => false,
        }
    }

    /// Whether every part of a value of type `t` that carries a number is a `Quote` or a
    /// `Computed` (or a list or option of one), so that only its quote bit can be stated.
    fn evidence_only(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::Quote | Ty::Computed(_) => true,
            Ty::Option(a) | Ty::List(a) | Ty::Untrusted(a) => self.evidence_only(*a),
            _ => false,
        }
    }

    /// Which of the built-ins whose result's tag may be no stated choice the call `e` (a call
    /// or a pipe) calls: `think.formalise`, `think.answer_from`, or another built-in that makes
    /// quotes.
    fn maker_call(&self, st: &St<'_>, e: &Expr) -> Option<Maker> {
        let e = bare(e);
        let r = self.tables[st.module.0]
            .calls
            .get(&Key::from(e.span))
            .and_then(|i| i.callee)?;
        let (module, name) = self.builtin_names(r)?;
        match (module, name) {
            ("think", "formalise") => Some(Maker::Formalise),
            ("think", "answer_from") => Some(Maker::AnswerFrom),
            _ if stated::haystack(module, name).is_some() => Some(Maker::Quotes),
            _ => None,
        }
    }

    /// What made the scrutinee `e`, when it is such a call itself, or a local bound directly
    /// from one by `let` or by a `var` that is never reassigned.
    fn maker_of(&self, st: &St<'_>, e: &Expr) -> Option<Maker> {
        let e = bare(e);
        match &e.kind {
            ExprKind::Name(_) => match self.tables[st.module.0].res.get(&Key::from(e.span)) {
                Some(Res::Local(l)) if !st.reassigned.contains(l) => st.exempt.get(l).copied(),
                _ => None,
            },
            _ => self.maker_call(st, e),
        }
    }

    /// The type of the expression at `span`, through `Untrusted`, when it is one whose tag may
    /// be no stated choice: the prelude's `Formalised` or `PassageAnswer`, or an optional
    /// `Quote`.
    fn tag_kind(&self, st: &St<'_>, span: Span) -> Option<TagKind> {
        let mut t = *self.tables[st.module.0].types.get(&Key::from(span))?;
        while let Ty::Untrusted(a) = self.types.get(t) {
            t = *a;
        }
        match self.types.get(t) {
            Ty::Option(a) if matches!(self.types.get(*a), Ty::Quote) => {
                Some(TagKind::OptionalQuote)
            }
            Ty::Enum(id, _) => {
                let prelude = usize::try_from(id.0)
                    .ok()
                    .and_then(|i| self.enum_items.get(i))
                    .is_some_and(|r| r.origin == Origin::Std(0));
                match self.types.enum_def(*id).name.as_str() {
                    "Formalised" if prelude => Some(TagKind::Formalised),
                    "PassageAnswer" if prelude => Some(TagKind::PassageAnswer),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether a scrutinee's tag is no stated choice (FM-6's narrowing): its type is
    /// `Formalised<_>` and it is the `think.formalise` call itself or a local bound directly
    /// from one; or its type is `Quote?` and it is a quote-making call or such a local, or an
    /// optional `Quote` field of one. Any other scrutinee, whatever made it (a model's enum
    /// reply from `model.generate_as`, `generate_rated`, `cascade` or `extract`), is an
    /// ordinary choice.
    fn exempt(&self, st: &St<'_>, e: &Expr) -> bool {
        let e = bare(e);
        match self.tag_kind(st, e.span) {
            Some(TagKind::Formalised) => self.maker_of(st, e) == Some(Maker::Formalise),
            Some(TagKind::OptionalQuote) => {
                let quotes =
                    |m: Option<Maker>| matches!(m, Some(Maker::Quotes | Maker::AnswerFrom));
                match &e.kind {
                    ExprKind::Member { object, .. } => quotes(self.maker_of(st, object)),
                    _ => quotes(self.maker_of(st, e)),
                }
            }
            Some(TagKind::PassageAnswer) | None => false,
        }
    }

    /// Whether the variables a pattern binds from scrutinee `e` keep the scrutinee's own bits,
    /// without its tag's choice: the tag of `think.answer_from`'s `PassageAnswer` (called
    /// directly, or a local bound directly from the call) says whether the model answered, and
    /// the `quotes` it binds are as stated as the passages, their haystack. Which arm's value
    /// the program uses stays a stated choice.
    fn bind_exempt(&self, st: &St<'_>, e: &Expr) -> bool {
        let e = bare(e);
        self.tag_kind(st, e.span) == Some(TagKind::PassageAnswer)
            && self.maker_of(st, e) == Some(Maker::AnswerFrom)
    }

    /// A built-in's module and name (a trailing `_` dropped).
    fn builtin_names(&self, r: ItemRef) -> Option<(&str, &str)> {
        let Origin::Std(s) = r.origin else {
            return None;
        };
        if !matches!(self.sig(r), ItemSig::Fn(_)) {
            return None;
        }
        let name = crate::check::item_name(&self.item(r).kind)?;
        Some((self.std[s].name, crate::builtins::builtin_name(&name.name)))
    }

    /// Whether a value of type `t` may hold a function: a function or harness, or a list,
    /// option, map, tuple, record, task or enum argument that holds one (`[fn() -> T]`,
    /// `Check<T>`'s `run`, `Stop`'s `until`). Deeper than [`MAX_FN_DEPTH`], it may.
    fn holds_fn(&self, t: TypeId, depth: usize) -> bool {
        self.holds_fn_in(t, depth, &mut Vec::new())
    }

    /// [`Checker::holds_fn`], looking into each enum's variant payloads once (`seen` stops a
    /// recursive enum; a payload's own type parameters are covered by the enum's arguments).
    fn holds_fn_in(&self, t: TypeId, depth: usize, seen: &mut Vec<EnumId>) -> bool {
        if depth > MAX_FN_DEPTH {
            return true;
        }
        let deeper = depth + 1;
        match self.types.get(t) {
            Ty::Fn(..) | Ty::Harness(..) => true,
            Ty::Option(a)
            | Ty::List(a)
            | Ty::Task(a)
            | Ty::Computed(a)
            | Ty::Untrusted(a)
            | Ty::Secret(a) => self.holds_fn_in(*a, deeper, seen),
            Ty::Map(k, v) => {
                self.holds_fn_in(*k, deeper, seen) || self.holds_fn_in(*v, deeper, seen)
            }
            Ty::Tuple(items) => items.iter().any(|i| self.holds_fn_in(*i, deeper, seen)),
            Ty::Record(fields) => fields.iter().any(|f| self.holds_fn_in(f.ty, deeper, seen)),
            Ty::Enum(id, args) => {
                if args.iter().any(|a| self.holds_fn_in(*a, deeper, seen)) {
                    return true;
                }
                if seen.contains(id) {
                    return false;
                }
                seen.push(*id);
                self.types
                    .enum_def(*id)
                    .variants
                    .iter()
                    .filter_map(|v| v.payload)
                    .any(|p| self.holds_fn_in(p, deeper, seen))
            }
            _ => false,
        }
    }

    /// What calling the function values `e` holds may do, joined: a closure's calls (when
    /// `closures`; a closure written as a call's argument is linted in place instead), a
    /// declaration's summary, a built-in's effects, a local bound to such values; everything
    /// for a harness, or for a function value whose origin is unknown (a parameter, a field, a
    /// call's result). Lists, tuples and records written out are looked into. `None` when `e`
    /// holds no function.
    fn held_fn_effects(&self, st: &St<'_>, e: &Expr, closures: bool) -> Option<Effects> {
        let join = |acc: Option<Effects>, more: Option<Effects>| match (acc, more) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
        match &e.kind {
            ExprKind::Paren(inner) => self.held_fn_effects(st, inner, closures),
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => {
                closures.then(|| {
                    st.closures
                        .get(&(e.span.start, e.span.end))
                        .copied()
                        .unwrap_or(Effects::ALL)
                })
            }
            ExprKind::Tuple(items) => items.iter().fold(None, |acc, i| {
                join(acc, self.held_fn_effects(st, i, closures))
            }),
            ExprKind::List(items) => items.iter().fold(None, |acc, i| {
                join(acc, self.held_fn_effects(st, &i.expr, closures))
            }),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                lit.fields.iter().fold(None, |acc, f| {
                    let more = match f {
                        FieldInit::Field { value, .. } | FieldInit::Spread(value) => {
                            self.held_fn_effects(st, value, closures)
                        }
                        FieldInit::Shorthand(name) => self.value_fn_effects(st, name.span),
                    };
                    join(acc, more)
                })
            }
            _ => self.value_fn_effects(st, e.span),
        }
    }

    /// What calling the function values held by the value at `span` may do, from its type and
    /// what it resolved to.
    fn value_fn_effects(&self, st: &St<'_>, span: Span) -> Option<Effects> {
        let table = &self.tables[st.module.0];
        let ty = *table.types.get(&Key::from(span))?;
        if !self.holds_fn(ty, 0) {
            return None;
        }
        if matches!(self.types.get(ty), Ty::Harness(..)) {
            return Some(Effects::ALL);
        }
        let known = match table.res.get(&Key::from(span)) {
            Some(Res::Local(l)) => st.fn_locals.get(l).copied(),
            Some(Res::Item(r)) if matches!(self.types.get(ty), Ty::Fn(..)) => {
                Some(match (r.origin, self.sig(*r)) {
                    (Origin::Std(_), ItemSig::Fn(sig)) => sig.traits.effects,
                    (Origin::Module(m), _) => st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .map_or(Effects::ALL, |s| s.effects),
                    _ => Effects::ALL,
                })
            }
            _ => None,
        };
        Some(known.unwrap_or(Effects::ALL))
    }

    /// Whether a built-in is a callback combinator whose result is its callbacks' (`retry`, the
    /// scheduler's `par`, `race`, `par_map`, `timeout`): `@local`, of no effect kind but
    /// `other`, and taking a function. Its result is derived exactly when a callback's is, as
    /// for a pure combinator (`result`, `fallback`).
    fn combinator(&self, sig: &crate::check::FnSig) -> bool {
        sig.traits.local
            && sig.traits.effects == Effects::OTHER
            && sig.params.iter().any(|p| self.holds_fn(p.ty, 0))
    }

    /// Whether a call may call into its arguments: a call of a function value (its parameters
    /// are not known), or of a declaration one of whose parameters may hold a function
    /// (`retry`'s `f`, `par`'s `fs`, `think.until`'s `stop`, a program's `f: fn(T) -> ()`).
    /// When it may, every argument and the receiver count, by what they actually hold, so a
    /// function inside a generic argument (`each([go], invoke)`) is seen too; a declaration
    /// that cannot call anything (`meta.signature`'s `h: H`) calls none of them.
    fn calls_into_args(&self, info: Option<&crate::tables::CallInfo>) -> bool {
        let Some(r) = info.and_then(|i| i.callee) else {
            return true;
        };
        let ItemSig::Fn(sig) = self.sig(r) else {
            return true;
        };
        sig.params.iter().any(|p| self.holds_fn(p.ty, 0))
    }

    /// Records what a local bound by `let` to a function value may do when called.
    fn bind_fn_value(&self, st: &mut St<'_>, pattern: Span, value: &Expr) {
        let Some(effects) = self.held_fn_effects(st, value, true) else {
            return;
        };
        let from = st.binds.partition_point(|(s, _, _)| *s < pattern.start);
        let inside: Vec<LocalId> = st.binds[from..]
            .iter()
            .take_while(|(start, _, _)| *start <= pattern.end)
            .filter(|(_, end, _)| *end <= pattern.end)
            .map(|(_, _, l)| *l)
            .collect();
        if let [local] = inside.as_slice() {
            st.fn_locals.insert(*local, effects);
            let derived = self.held_fn_derived(st, value);
            let returns = self.cb_result(st, value, None);
            let old = st.fn_flow.get(local).copied();
            if old.map(|o| o.d) != Some(derived) {
                st.changed = true;
            }
            let (s, q) = old.map_or((Dep::NONE, Dep::NONE), |o| (o.s, o.q));
            let next = Flow {
                d: derived,
                s: s | returns.s,
                q: q | returns.q,
            };
            if old.is_none_or(|o| (o.s, o.q) != (next.s, next.q)) {
                st.changed_s = true;
            }
            st.fn_flow.insert(*local, next);
        }
    }

    /// Whether calling a function value `e` holds may return a derived value: a closure whose
    /// result is derived, a local bound to one, a declaration or built-in whose result is (one
    /// that makes effects, other than the person's answers), and any function value of unknown
    /// origin. Lists, tuples and records written out are looked into.
    fn held_fn_derived(&self, st: &St<'_>, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Paren(inner) => self.held_fn_derived(st, inner),
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => st
                .closure_flow
                .get(&(e.span.start, e.span.end))
                .is_none_or(|f| f.d),
            ExprKind::Tuple(items) => items.iter().any(|i| self.held_fn_derived(st, i)),
            ExprKind::List(items) => items.iter().any(|i| self.held_fn_derived(st, &i.expr)),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                lit.fields.iter().any(|f| match f {
                    FieldInit::Field { value, .. } | FieldInit::Spread(value) => {
                        self.held_fn_derived(st, value)
                    }
                    FieldInit::Shorthand(name) => self.value_fn_derived(st, name.span),
                })
            }
            _ => self.value_fn_derived(st, e.span),
        }
    }

    /// [`Checker::held_fn_derived`] for the value at `span`, from its type and resolution.
    fn value_fn_derived(&self, st: &St<'_>, span: Span) -> bool {
        let table = &self.tables[st.module.0];
        let Some(ty) = table.types.get(&Key::from(span)).copied() else {
            return false;
        };
        if !self.holds_fn(ty, 0) {
            return false;
        }
        match table.res.get(&Key::from(span)) {
            Some(Res::Local(l)) => st.fn_flow.get(l).is_none_or(|f| f.d),
            Some(Res::Item(r)) if matches!(self.types.get(ty), Ty::Fn(..)) => {
                match (r.origin, self.sig(*r)) {
                    (Origin::Std(_), ItemSig::Fn(sig)) => {
                        let pure = matches!(sig.kind, FnKind::Builtin { pure: true });
                        !pure && !sig.traits.user
                    }
                    (Origin::Module(m), _) => st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .is_none_or(|s| !s.effects.is_empty()),
                    _ => true,
                }
            }
            _ => true,
        }
    }

    /// What calling the function values `e` holds may return (stated bits only; `d` is
    /// [`Checker::held_fn_derived`]'s): a closure written in place, as its body gave in the last
    /// round; a local bound to function values; a declaration, its summary's result with its
    /// parameters given `params` (stated when they are not known) and stated when it makes
    /// stated effects; a built-in, stated when it makes them, else its arguments'. Lists and
    /// records written out are looked into. Any other function value's calls are stated.
    fn cb_result(&self, st: &St<'_>, e: &Expr, params: Option<&[(Dep, Dep)]>) -> Flow {
        let e = bare(e);
        match &e.kind {
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => st
                .closure_flow
                .get(&span_key(e))
                .map_or(Flow::CLEAN, |f| Flow { d: false, ..*f }),
            ExprKind::List(items) => items.iter().fold(Flow::CLEAN, |acc, i| {
                acc | self.cb_result(st, &i.expr, params)
            }),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                lit.fields.iter().fold(Flow::CLEAN, |acc, f| {
                    let value_span = match f {
                        FieldInit::Field { value, .. } | FieldInit::Spread(value) => value.span,
                        FieldInit::Shorthand(name) => name.span,
                    };
                    let holds = self.tables[st.module.0]
                        .types
                        .get(&Key::from(value_span))
                        .is_none_or(|t| self.holds_fn(*t, 0));
                    if !holds {
                        return acc;
                    }
                    acc | match f {
                        FieldInit::Field { value, .. } | FieldInit::Spread(value) => {
                            self.cb_result(st, value, params)
                        }
                        FieldInit::Shorthand(_) => Flow::stated(false),
                    }
                })
            }
            _ => {
                let table = &self.tables[st.module.0];
                match table.res.get(&Key::from(e.span)) {
                    Some(Res::Local(l)) => st
                        .fn_flow
                        .get(l)
                        .map_or(Flow::stated(false), |f| Flow { d: false, ..*f }),
                    Some(Res::Item(r)) => match (r.origin, self.sig(*r)) {
                        (Origin::Module(m), ItemSig::Fn(sig)) => {
                            let stated_effects = st
                                .results
                                .summaries
                                .get(&(m, r.index))
                                .is_none_or(|s| s.effects.intersects(STATED_EFFECTS));
                            if sig.kind == FnKind::Harness || stated_effects {
                                return Flow::stated(false);
                            }
                            let Some(sum) = st.global.summaries.get(&(m, r.index)) else {
                                return Flow::stated(false);
                            };
                            let all: Vec<(Dep, Dep)>;
                            let args = if let Some(p) = params {
                                p
                            } else {
                                all = vec![(Dep::STATED, Dep::STATED); sig.params.len()];
                                &all
                            };
                            Flow {
                                d: false,
                                s: sum.result.0.subst(args),
                                q: sum.result.1.subst(args),
                            }
                        }
                        (Origin::Std(_), ItemSig::Fn(sig)) => {
                            if sig.traits.effects.intersects(STATED_EFFECTS) {
                                return Flow::stated(false);
                            }
                            let joined = params.map_or((Dep::STATED, Dep::STATED), |p| {
                                p.iter()
                                    .fold((Dep::NONE, Dep::NONE), |a, b| (a.0 | b.0, a.1 | b.1))
                            });
                            Flow {
                                d: false,
                                s: joined.0,
                                q: joined.1,
                            }
                        }
                        _ => Flow::stated(false),
                    },
                    _ => Flow::stated(false),
                }
            }
        }
    }

    /// Walks a call's arguments; what each is, and all of them joined. A branching combinator's
    /// callback runs on one branch of its receiver: it is guarded by it, a model-only guard
    /// when the receiver is derived.
    fn walk_args(
        &self,
        st: &mut St<'_>,
        args: &[ast::Arg],
        branching: bool,
        has_receiver: bool,
        mut from_receiver: Flow,
    ) -> (Flow, Vec<Flow>) {
        let outer = std::mem::take(&mut st.propagated);
        let mut pushed = false;
        let mut d = Flow::CLEAN;
        let mut each = Vec::with_capacity(args.len());
        for (k, a) in args.iter().enumerate() {
            let callback = branching && (k > 0 || has_receiver);
            let x = if callback {
                let r = from_receiver;
                Self::guarded(st, (r.d, r.d), |st| {
                    Self::sguarded(st, r.choice(), |st| self.ex(st, &a.value))
                })
            } else {
                self.ex(st, &a.value)
            };
            if branching && k == 0 && !has_receiver {
                from_receiver = x;
            }
            d |= x;
            each.push(x);
            // An argument after one holding a `?` on a derived `Result` runs only if it held.
            if st.propagated && !pushed {
                st.guards.push((true, true));
                pushed = true;
            }
        }
        if pushed {
            st.guards.pop();
        }
        st.propagated |= outer;
        (d, each)
    }

    /// The expression that fills parameter `i` of a call, if it is written.
    fn param_expr<'e>(
        info: &CallInfo,
        i: usize,
        args: &'e [ast::Arg],
        receiver: Option<&'e Expr>,
    ) -> Option<&'e Expr> {
        match info.args.get(i)? {
            ArgSource::Arg(k) => args.get(*k).map(|a| &a.value),
            ArgSource::Receiver => receiver,
            ArgSource::Default => None,
        }
    }

    /// The index of the parameter called `name`.
    fn param_named(sig: &FnSig, name: &str) -> Option<usize> {
        sig.params
            .iter()
            .position(|p| crate::builtins::builtin_name(&p.name) == name)
    }

    /// A call: walks its parts, reports it if it is a watched effect under model-only guards,
    /// and says what its result is.
    #[allow(
        clippy::too_many_lines,
        reason = "one walk of a call: effects, derived, stated, guards, then the instance rules"
    )]
    fn lint_call(
        &self,
        st: &mut St<'_>,
        span: Span,
        callee: Option<&Expr>,
        args: &[ast::Arg],
        (receiver, lhs): (Flow, Option<&Expr>),
    ) -> Flow {
        let mut d = receiver;
        let info = self.tables[st.module.0].calls.get(&Key::from(span));
        let has_receiver = info.is_some_and(|i| i.args.contains(&ArgSource::Receiver));
        let branching = info
            .and_then(|i| i.callee)
            .is_some_and(|r| self.branching(r));
        let mut from_receiver = receiver;
        let mut recv_flow = receiver;
        if let Some(c) = callee {
            let dc = match &c.kind {
                ExprKind::Member { object, .. } => {
                    let module = matches!(
                        self.tables[st.module.0].res.get(&Key::from(object.span)),
                        Some(Res::Module(_))
                    );
                    if module {
                        Flow::CLEAN
                    } else {
                        self.ex(st, object)
                    }
                }
                ExprKind::Name(_) => {
                    let f = self.name_flow(st, c, false);
                    Flow {
                        d: f.d,
                        ..Flow::CLEAN
                    }
                }
                _ => self.ex(st, c),
            };
            if has_receiver {
                from_receiver |= dc;
                recv_flow |= dc;
            }
            d |= dc;
        }
        // The receiver as written: a pipe's left side, or a method call's object.
        let receiver_expr: Option<&Expr> = lhs.or(match callee.map(|c| &c.kind) {
            Some(ExprKind::Member { object, .. }) if has_receiver => Some(&**object),
            _ => None,
        });
        // Closures written for a callback whose row gives their parameters.
        let builtin = info
            .and_then(|i| i.callee)
            .and_then(|r| Some((r, self.builtin_names(r)?)));
        if let (Some(info), Some((r, (module, name)))) = (info, builtin)
            && let Some(Row::Callbacks(cbs, _)) = stated::callbacks(module, name)
            && let ItemSig::Fn(sig) = self.sig(r)
        {
            for cb in cbs {
                let Some(e) = Self::param_named(sig, cb.param)
                    .and_then(|i| Self::param_expr(info, i, args, receiver_expr))
                else {
                    continue;
                };
                for c in callback_exprs(e, cb.field) {
                    st.cb_known.insert(span_key(c));
                }
            }
        }
        let (walked, flows) = self.walk_args(st, args, branching, has_receiver, from_receiver);
        d |= walked;
        let model_only = !st.guards.is_empty() && st.guards.iter().all(|(_, model)| *model);
        let (effects, derived) = if let Some(r) = info.and_then(|i| i.callee) {
            match (r.origin, self.sig(r)) {
                (Origin::Std(_), ItemSig::Fn(sig)) => {
                    if let Some(kind) = sig.traits.audited {
                        Self::trust_site(st, span, kind, model_only);
                    }
                    let pure = matches!(sig.kind, FnKind::Builtin { pure: true });
                    (
                        sig.traits.effects,
                        d.d || (!pure && !sig.traits.user && !self.combinator(sig)),
                    )
                }
                (Origin::Module(m), ItemSig::Fn(sig)) => {
                    let effects = st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .map_or(Effects::ALL, |s| s.effects);
                    let harness = sig.kind == FnKind::Harness;
                    (effects, d.d || harness || !effects.is_empty())
                }
                _ => (Effects::NONE, true),
            }
        } else {
            // A call of a function value: what the value is known to do (a closure or a
            // declaration bound to a local), else anything.
            let effects = callee
                .and_then(|c| self.held_fn_effects(st, c, true))
                .unwrap_or(Effects::NONE);
            (effects, true)
        };
        // Function values passed to a call run when it calls them (`retry(go)`): what they may
        // do counts here. A closure written at the call is linted in place instead.
        let mut effects = effects;
        let mut derived = derived;
        if self.calls_into_args(info) {
            for a in args {
                if let Some(more) = self.held_fn_effects(st, &a.value, false) {
                    effects = effects.union(more);
                }
                // A combinator's result is what its callbacks return (`fallback`, `result`,
                // `timeout`), whether it is pure or not.
                derived |= self.held_fn_derived(st, &a.value);
            }
            // The receiver: a pipe's left side (`go |> retry()`), or a method call's object.
            let receiver_at = lhs.map(|l| l.span).or(match callee.map(|c| &c.kind) {
                Some(ExprKind::Member { object, .. })
                    if info.is_some_and(|i| i.args.contains(&ArgSource::Receiver)) =>
                {
                    Some(object.span)
                }
                _ => None,
            });
            if let Some(more) = receiver_at.and_then(|at| self.value_fn_effects(st, at)) {
                effects = effects.union(more);
            }
            derived |= receiver_at.is_some_and(|at| self.value_fn_derived(st, at));
        }
        if let Some(top) = st.acc.last_mut() {
            *top = top.union(effects);
        }
        // A call may raise on what it is given, or on anything when it is unknown.
        let call_raises = match info.and_then(|i| i.callee) {
            Some(_) => d.choice(),
            None => Dep::STATED,
        } | st.sguard();
        if let Some(top) = st.raised.last_mut() {
            *top |= call_raises;
        }
        let (s, q) = self.call_stated(
            st,
            span,
            info,
            args,
            &flows,
            recv_flow,
            receiver_expr,
            effects,
        );
        if st.collect && effects.intersects(Effects::GUARDED) && model_only {
            let kinds: Vec<&str> = effects
                .names()
                .into_iter()
                .filter(|n| !matches!(*n, "model" | "other" | "secrecy_sink"))
                .collect();
            st.warnings.push((
                span,
                format!(
                    "this effect ({}) is guarded only by a condition derived from model or tool \
                     output; check the decision is meant to be the model's \
                     (`@allow(model_guard)` on the item silences this)",
                    kinds.join(", ")
                ),
            ));
        }
        if st.collect {
            if effects.intersects(Effects::SINK) {
                self.secret_into_generic(st, span, receiver_expr, args, info);
            }
            Self::note_quote_instance(st, span, info);
        }
        Flow { d: derived, s, q }
    }

    /// The stated bits of a call's result, checking its inputs on the way: a built-in's
    /// ([`Checker::builtin_stated`]); a declaration's summary at its arguments, after checking
    /// the arguments for the parameters that reach a formal evaluation (a harness's result is
    /// stated); a call of a function value is stated.
    #[allow(clippy::too_many_arguments, reason = "a call's parts")]
    fn call_stated(
        &self,
        st: &mut St<'_>,
        span: Span,
        info: Option<&CallInfo>,
        args: &[ast::Arg],
        flows: &[Flow],
        recv: Flow,
        receiver: Option<&Expr>,
        effects: Effects,
    ) -> (Dep, Dep) {
        let Some(info) = info else {
            return (Dep::STATED, Dep::STATED);
        };
        let Some(r) = info.callee else {
            return (Dep::STATED, Dep::STATED);
        };
        let ItemSig::Fn(sig) = self.sig(r) else {
            return (Dep::STATED, Dep::STATED);
        };
        let call = Call {
            span,
            info,
            sig,
            args,
            flows,
            recv,
            receiver,
        };
        match r.origin {
            Origin::Std(_) => {
                let Some((module, name)) = self.builtin_names(r) else {
                    return (Dep::STATED, Dep::STATED);
                };
                self.builtin_stated(st, &call, module, name)
            }
            Origin::Module(m) => {
                let bits: Vec<(Dep, Dep)> = (0..sig.params.len())
                    .map(|i| call.param(i).bits())
                    .collect();
                let global = st.global;
                // A missing summary fails closed: a stated result, and every parameter reaches.
                let summary = global.summaries.get(&(m, r.index));
                let reach = summary.map_or_else(|| self.reach_all(r, global.formal), |s| s.reach);
                let result = summary.map_or((Dep::STATED, Dep::STATED), |s| s.result);
                let callee_name = crate::check::item_name(&self.item(r).kind)
                    .map_or("the function", |n| n.name.as_str());
                for (i, quote) in reach.each_param() {
                    let Some((value, haystack)) = bits.get(i).copied() else {
                        continue;
                    };
                    let at = Self::param_expr(info, i, args, receiver).map_or(span, |e| e.span);
                    let pname = sig.params.get(i).map_or("", |p| p.name.as_str());
                    let what = if quote {
                        format!(
                            "this argument holds a `Quote` or `Computed` a model's choice or \
                             statement decided, and `{callee_name}`'s parameter `{pname}` reaches \
                             an input of a formal evaluation"
                        )
                    } else {
                        format!(
                            "this argument is a value a model stated, and `{callee_name}`'s \
                             parameter `{pname}` reaches an input of a formal evaluation"
                        )
                    };
                    Self::input(st, if quote { haystack } else { value }, at, &what);
                }
                if sig.kind == FnKind::Harness {
                    // A harness's result is stated. A `Computed` it returns is as stated as its
                    // summary says, as a function's is, when the harness is known (in the
                    // caller's package, called by name), so a harness's computed verdict
                    // composes; a `Quote`, or anything from another package, stays stated.
                    let same_package = global.packages.get(m.0) == Some(&st.package);
                    let computed_only = self.tables[st.module.0]
                        .types
                        .get(&Key::from(span))
                        .is_some_and(|t| {
                            self.holds_evidence(*t, true, 0, &mut Vec::new())
                                && !self.holds_evidence(*t, false, 0, &mut Vec::new())
                        });
                    let q = if same_package && computed_only && summary.is_some() {
                        result.1.subst(&bits)
                    } else {
                        Dep::STATED
                    };
                    return (Dep::STATED, q);
                }
                let mut s = result.0.subst(&bits);
                let q = result.1.subst(&bits);
                if effects.intersects(STATED_EFFECTS) {
                    s |= Dep::STATED;
                }
                (s, q)
            }
        }
    }

    /// An input of a formal evaluation with bits `dep`: `C0058` when it is stated; a parameter
    /// bit makes the parameter reach one.
    fn input(st: &mut St<'_>, dep: Dep, at: Span, what: &str) {
        if dep.is_stated() && st.collect {
            st.stated_errors.push((
                at,
                format!(
                    "{what}: a value a model or another agent stated cannot become a computed \
                     value (pass evidence as a `Quote` of data no model wrote, or a `Computed`)"
                ),
            ));
        }
        st.reach |= dep.params();
    }

    /// A built-in's result bits (the default rule: every data argument's and every callback's
    /// result; a model's, another agent's or a chosen tool's result is stated, its quotes as
    /// stated as their haystack), the callback rows' parameters, `state`, and the inputs of the
    /// two formal built-ins.
    #[allow(
        clippy::too_many_lines,
        reason = "the default rule, then each kind of row"
    )]
    fn builtin_stated(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        module: &str,
        name: &str,
    ) -> (Dep, Dep) {
        let sig = call.sig;
        let row = stated::callbacks(module, name);
        // The callback rows' parameters, for closures written at the call.
        let mut row_params: HashMap<&str, Vec<(Dep, Dep)>> = HashMap::new();
        if let Some(Row::Callbacks(cbs, _)) = row {
            for cb in cbs {
                let bits: Vec<(Dep, Dep)> = cb
                    .params
                    .iter()
                    .map(|src| self.src_flow(st, call, *src).bits())
                    .collect();
                if let Some(e) = Self::param_named(sig, cb.param)
                    .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
                {
                    for c in callback_exprs(e, cb.field) {
                        let key = span_key(c);
                        let entry = st.cb_params.entry(key).or_default();
                        if entry.len() < bits.len() {
                            entry.resize(bits.len(), (Dep::NONE, Dep::NONE));
                            st.changed_s = true;
                        }
                        for (have, add) in entry.iter_mut().zip(&bits) {
                            let next = (have.0 | add.0, have.1 | add.1);
                            if next != *have {
                                *have = next;
                                st.changed_s = true;
                            }
                        }
                    }
                }
                if cb.field.is_none() {
                    row_params.insert(cb.param, bits);
                }
            }
        }
        // The default rule.
        let mut out = Flow::CLEAN;
        for (i, p) in sig.params.iter().enumerate() {
            if self.holds_fn(p.ty, 0) {
                if let Some(e) = Self::param_expr(call.info, i, call.args, call.receiver) {
                    let params = row_params.get(crate::builtins::builtin_name(&p.name));
                    out |= self.cb_result(st, e, params.map(Vec::as_slice));
                    // A record argument's data fields (`Stop.max_rounds`).
                    if !matches!(self.types.get(p.ty), Ty::Fn(..)) {
                        out |= Flow {
                            d: false,
                            ..call.param(i)
                        };
                    }
                }
            } else {
                out |= call.param(i);
            }
        }
        // A named tool's result (a file read, an MCP tool the program names, a test run) is
        // data: the tool is never a source of stated values. It still takes its arguments'
        // bits under the default rule, or a tool that echoes what it is given (an MCP tool, a
        // file at a path a model wrote) would turn a stated value into data.
        let (mut s, mut q) = out.bits();
        let result_ty = self.tables[st.module.0]
            .types
            .get(&Key::from(call.span))
            .copied();
        let holds = |computed: bool| {
            result_ty.is_none_or(|t| self.holds_evidence(t, computed, 0, &mut Vec::new()))
        };
        let haystack = stated::haystack(module, name);
        if sig.traits.effects.intersects(STATED_EFFECTS) {
            s = Dep::STATED;
            q = match haystack {
                Some(h) => self.haystack_dep(st, call, h),
                None if (module, name) == ("think", "formalise") => Dep::NONE,
                None if holds(true) => Dep::STATED,
                None => Dep::NONE,
            };
        } else if let Some(h) = haystack {
            q = self.haystack_dep(st, call, h);
        } else if self.declares_quote(sig.ret, 0) {
            // It makes quotes and has no haystack row.
            q = Dep::STATED;
        }
        let all_stated = match row {
            Some(Row::Stated | Row::Callbacks(_, true)) => true,
            Some(Row::Callbacks(_, false)) => false,
            None => sig.params.iter().any(|p| self.holds_fn(p.ty, 0)),
        };
        if all_stated {
            s = Dep::STATED;
            q = Dep::STATED;
        }
        let global = st.global;
        let state = global.state.get(&st.package).copied().unwrap_or_default();
        let guard = st.sguard();
        match (module, name) {
            ("state", "get") => {
                s |= state.0;
                q |= state.1;
            }
            ("state", "set") => {
                let v = call.param(0);
                st.state_writes.0 |= v.s | guard;
                st.state_writes.1 |= v.q | guard;
            }
            ("state", "update") => {
                s |= state.0;
                q |= state.1;
                st.state_writes.0 |= out.s | guard;
                st.state_writes.1 |= out.q | guard;
            }
            ("formal", "eval") => {
                q = Dep::NONE;
                self.formal_inputs(st, call, false);
            }
            ("think", "formalise") => self.formal_inputs(st, call, true),
            _ => {}
        }
        (s, q)
    }

    /// A callback row's source.
    fn src_flow(&self, st: &St<'_>, call: &Call<'_>, src: Src) -> Flow {
        let named = |n: &str| Self::param_named(call.sig, n);
        match src {
            Src::Arg(n) => named(n).map_or(Flow::CLEAN, |i| call.param(i)),
            Src::Clean => Flow::CLEAN,
            Src::Stated => Flow::stated(false),
            Src::Result(n) => named(n)
                .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
                .map_or(Flow::CLEAN, |e| self.cb_result(st, e, None)),
            Src::State => {
                let (s, q) = st
                    .global
                    .state
                    .get(&st.package)
                    .copied()
                    .unwrap_or_default();
                Flow { d: false, s, q }
            }
            Src::Minted => Flow {
                d: false,
                s: Dep::STATED,
                q: Dep::NONE,
            },
            Src::Join(xs) => xs
                .iter()
                .fold(Flow::CLEAN, |acc, x| acc | self.src_flow(st, call, *x)),
        }
    }

    /// The bits of the haystack of the quotes a quote-making built-in makes.
    #[allow(
        clippy::many_single_char_names,
        reason = "short names for a call's parts, as elsewhere in the walk"
    )]
    fn haystack_dep(&self, st: &St<'_>, call: &Call<'_>, h: Haystack) -> Dep {
        let named = |n: &str| Self::param_named(call.sig, n);
        match h {
            Haystack::Arg(n) => named(n).map_or(Dep::STATED, |i| call.param(i).choice()),
            Haystack::Sections => {
                let opts = named("opts")
                    .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver));
                let ground = match opts {
                    None => Ground::Absent,
                    Some(o) if !matches!(bare(o).kind, ExprKind::Record(_)) => Ground::Unknown,
                    Some(o) => match record_field(o, "quote") {
                        None => Ground::Absent,
                        Some(q) if !matches!(bare(q).kind, ExprKind::Record(_)) => Ground::Unknown,
                        Some(q) => match record_field(q, "ground").map(|g| &bare(g).kind) {
                            None => Ground::Absent,
                            Some(ExprKind::List(items)) => {
                                let labels: Option<Vec<String>> = items
                                    .iter()
                                    .map(|i| {
                                        if i.spread {
                                            None
                                        } else {
                                            literal_text(&i.expr)
                                        }
                                    })
                                    .collect();
                                labels.map_or(Ground::Unknown, Ground::Labels)
                            }
                            Some(_) => Ground::Unknown,
                        },
                    },
                };
                let Some(p) = named("p")
                    .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
                else {
                    return Dep::STATED;
                };
                let mut sections = Vec::new();
                if let ExprKind::Prompt(body) = &bare(p).kind {
                    self.sections(st, body, &mut sections);
                } else {
                    // A call of a named prompt item: its sections at the call's arguments.
                    let inner = bare(p);
                    let Some(info) = self.tables[st.module.0].calls.get(&Key::from(inner.span))
                    else {
                        return Dep::STATED;
                    };
                    let Some(ItemRef {
                        origin: Origin::Module(m),
                        index,
                    }) = info.callee
                    else {
                        return Dep::STATED;
                    };
                    let r = ItemRef {
                        origin: Origin::Module(m),
                        index,
                    };
                    let ItemSig::Fn(sig) = self.sig(r) else {
                        return Dep::STATED;
                    };
                    if sig.kind != FnKind::Prompt {
                        return Dep::STATED;
                    }
                    let Some(summary) = st.global.summaries.get(&(m, index)) else {
                        return Dep::STATED;
                    };
                    let inner_args: &[ast::Arg] = if let ExprKind::Call { args, .. } = &inner.kind {
                        args
                    } else {
                        &[]
                    };
                    let bits: Vec<(Dep, Dep)> = (0..sig.params.len())
                        .map(|i| match info.args.get(i) {
                            Some(ArgSource::Arg(k)) => inner_args
                                .get(*k)
                                .and_then(|a| st.seen.get(&Key::from(a.value.span)))
                                .map_or((Dep::STATED, Dep::STATED), |f| f.bits()),
                            Some(ArgSource::Default) => (Dep::NONE, Dep::NONE),
                            _ => (Dep::STATED, Dep::STATED),
                        })
                        .collect();
                    for (label, dep) in &summary.sections {
                        sections.push((label.clone(), dep.subst(&bits)));
                    }
                }
                sections
                    .into_iter()
                    .filter(|(label, _)| match (&ground, label) {
                        (Ground::Labels(ls), Some(l)) => ls.contains(l),
                        _ => true,
                    })
                    .fold(Dep::NONE, |acc, (_, dep)| acc | dep)
            }
        }
    }

    /// The inputs of `formal.eval` (its object, operands and solver) or `think.formalise` (its
    /// operands, and the constants and solver of its options): none may be stated (`C0058`).
    fn formal_inputs(&self, st: &mut St<'_>, call: &Call<'_>, formalise: bool) {
        let named = |n: &str| Self::param_named(call.sig, n);
        let at = |i: usize| {
            Self::param_expr(call.info, i, call.args, call.receiver).map_or(call.span, |e| e.span)
        };
        if let Some(i) = named("operands") {
            if let Some(Expr {
                kind: ExprKind::Record(lit),
                ..
            }) = Self::param_expr(call.info, i, call.args, call.receiver).map(bare)
            {
                for f in &lit.fields {
                    let (name, span) = match f {
                        FieldInit::Field { name, value } => (name.name.as_str(), value.span),
                        FieldInit::Shorthand(id) => (id.name.as_str(), id.span),
                        FieldInit::Spread(value) => ("..", value.span),
                    };
                    let flow = st.seen.get(&Key::from(span)).copied().unwrap_or(Flow::ALL);
                    let evidence = self.tables[st.module.0]
                        .types
                        .get(&Key::from(span))
                        .is_some_and(|t| self.evidence_only(*t));
                    if evidence {
                        Self::input(
                            st,
                            flow.q,
                            span,
                            &format!(
                                "the operand `{name}` holds a `Quote` whose haystack a model \
                                 stated, or a value a model's statement chose"
                            ),
                        );
                    } else {
                        Self::input(
                            st,
                            flow.s | flow.q,
                            span,
                            &format!("the operand `{name}` is a value a model stated"),
                        );
                    }
                }
            } else {
                let flow = call.param(i);
                let evidence = self.tables[st.module.0]
                    .types
                    .get(&Key::from(at(i)))
                    .is_some_and(|t| {
                        if let Ty::Record(fields) = self.types.get(*t) {
                            fields.iter().all(|f| self.evidence_only(f.ty))
                        } else {
                            false
                        }
                    });
                let dep = if evidence { flow.q } else { flow.s | flow.q };
                Self::input(st, dep, at(i), "the operands hold a value a model stated");
            }
        }
        let plain = |st: &mut St<'_>, i: usize, what: &str| {
            let f = call.param(i);
            Self::input(st, f.s | f.q, at(i), what);
        };
        if formalise {
            if let Some(i) = named("formal") {
                match Self::param_expr(call.info, i, call.args, call.receiver) {
                    Some(o) if matches!(bare(o).kind, ExprKind::Record(_)) => {
                        for (field, what) in [
                            ("consts", "an element of `consts` is a value a model stated"),
                            ("via", "the solver (`via`) is a value a model stated"),
                        ] {
                            if let Some(v) = record_field(o, field) {
                                let f = st
                                    .seen
                                    .get(&Key::from(v.span))
                                    .copied()
                                    .unwrap_or(Flow::ALL);
                                Self::input(st, f.s | f.q, v.span, what);
                            }
                        }
                    }
                    Some(_) => plain(
                        st,
                        i,
                        "the options' `consts` or `via` hold a value a model stated",
                    ),
                    None => {}
                }
            }
        } else {
            if let Some(i) = named("object") {
                plain(st, i, "the object is a value a model stated");
            }
            if let Some(i) = named("via") {
                plain(st, i, "the solver (`via`) is a value a model stated");
            }
        }
    }

    /// Notes a call of a generic declaration that may restore a value of its type parameters,
    /// for [`Checker::quote_instances`].
    fn note_quote_instance(st: &mut St<'_>, span: Span, info: Option<&crate::tables::CallInfo>) {
        if let Some(info) = info
            && let Some(ItemRef {
                origin: Origin::Module(m),
                index,
            }) = info.callee
            && !info.type_args.is_empty()
            && let Some(kinds) = st
                .results
                .summaries
                .get(&(m, index))
                .map(|s| s.quote_generic)
            && kinds != 0
        {
            st.quotes.push((span, info.type_args.clone(), kinds));
        }
    }

    /// A trust site decided by a model's own signal (`C0053`): the site is audited
    /// already; this tells the reviewer what decided it.
    fn trust_site(st: &mut St<'_>, span: Span, kind: crate::builtins::TrustKind, model_only: bool) {
        if st.collect && model_only {
            st.trust.push((
                span,
                format!(
                    "this `{}` is guarded only by a condition derived from model or tool output                      (a model's confidence or answer decides the conversion); check the                      decision is meant to be the model's (`@allow(model_guard)` on the item                      silences this)",
                    kind.name()
                ),
            ));
        }
    }

    /// A statically secret value passed for a generic parameter of a declaration that may
    /// reach a secrecy sink ([`Effects::SINK`]) is refused (`C0037`): the callee's body is
    /// checked at its type parameter, which carries no label, so it cannot refuse the sink
    /// itself. A call whose type arguments hold a secret some other way (from the expected
    /// type, a turbofish) is refused at the call. (A parameter declared `Secret<…>` is checked
    /// in the callee; the built-in secrecy sinks refuse their own arguments.)
    fn secret_into_generic(
        &self,
        st: &mut St<'_>,
        span: Span,
        receiver: Option<&Expr>,
        args: &[ast::Arg],
        info: Option<&crate::tables::CallInfo>,
    ) {
        let Some(info) = info else {
            return;
        };
        let Some(r) = info.callee else {
            return;
        };
        let (Origin::Module(_), ItemSig::Fn(sig)) = (r.origin, self.sig(r)) else {
            return;
        };
        let table = &self.tables[st.module.0];
        let mut found = false;
        for (param, source) in sig.params.iter().zip(&info.args) {
            if !self.types.has_params(param.ty) {
                continue;
            }
            let at = match source {
                ArgSource::Arg(k) => args.get(*k).map(|a| a.value.span),
                ArgSource::Receiver => receiver.map(|e| e.span),
                ArgSource::Default => None,
            };
            let Some(at) = at else {
                continue;
            };
            if table
                .types
                .get(&Key::from(at))
                .is_some_and(|t| self.types.secret_inside(*t))
            {
                found = true;
                st.errors.push((
                    at,
                    format!(
                        "a secret cannot be passed for the generic parameter `{}` of a function \
                         that may reach a secrecy sink (a model, a tool, the network, a \
                         command, a write, delegation): it could send the secret on \
                         (`declassify` asks the user)",
                        param.name
                    ),
                ));
            }
        }
        if !found && info.type_args.iter().any(|t| self.types.secret_inside(*t)) {
            st.errors.push((span, SECRET_INSTANCE.to_owned()));
        }
    }
}

/// A call being walked: what the stated rules read of it.
struct Call<'c> {
    span: Span,
    info: &'c CallInfo,
    sig: &'c FnSig,
    args: &'c [ast::Arg],
    flows: &'c [Flow],
    recv: Flow,
    receiver: Option<&'c Expr>,
}

impl Call<'_> {
    /// What fills parameter `i`: its argument's flow, the receiver's, or a default (clean).
    fn param(&self, i: usize) -> Flow {
        match self.info.args.get(i) {
            Some(ArgSource::Arg(k)) => self.flows.get(*k).copied().unwrap_or(Flow::ALL),
            Some(ArgSource::Receiver) => self.recv,
            Some(ArgSource::Default) | None => Flow::CLEAN,
        }
    }
}
