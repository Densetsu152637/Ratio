//! The obligation check (R-HL/R6; chapter 07, *Obligations and invariants*): a package declares
//! the checks its effects need, and the checker enforces their shape on the structured tree.
//!
//! - **Dominance (`C0062`).** Every effect site of an obligation's kinds in the package is
//!   dominated by a gate: a call of the check with its pinned arguments whose `Bool` decides
//!   whether the effect runs ([`walk`]). Reordering or deleting the call, changing an argument,
//!   ignoring the result or writing the call inside a `try` body each leave a site undominated.
//! - **Hashes and set inclusion.** Each obligation, `@invariant` function, `@exempt` opt-out and
//!   canary is a [`Guarantee`]; an obligation's hash covers its text and its check's region, an
//!   invariant's covers its region. [`weakenings`] compares a base with a patched version.
//! - **The guard lint (`C0063`).** Gates a patch or an overlay could weaken ([`guard`]).
//! - **The canary (`C0064`).** `meta { canary: "<suite>" }` names the suite that backs the
//!   heuristic parts up.
//!
//! This is an obligation check, not a verification: it shows the declared checks run before the
//! declared effects, never what the checks compute.
//!
//! **Sites.** For an obligation, a site is a name or call that resolves to a built-in of its
//! kinds (by path, by the engine tool it runs, or by effect class), to any built-in that runs a
//! tool a model chooses (`tools.dispatch`, `tools.call_tool`, `model.loop`: the model may choose
//! one of the kinds), to a declaration of another package that may make one of the kinds or run
//! any tool, or a call of a harness value. Declarations of the obligation's own package are
//! checked in their own bodies, so calling one is no site. `test` blocks are not checked, and an
//! item with `@exempt(check)` is not checked for that check's obligations (an opt-out, which the
//! set-inclusion rule forbids a patch to add).

mod decl;
pub mod guarantees;
mod guard;
mod guard_flow;
mod slot_tunes;
mod tune_guards;
mod walk;

use std::collections::{BTreeMap, BTreeSet, HashMap};

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, ExprKind, ItemKind};

use crate::analysis::{Effects, Results};
use crate::check::{Checker, ItemSig};
use crate::diag::Code;
use crate::tables::{ItemRef, Key, Origin, Res};

use decl::{Kind, Ob};

/// The declarations each item of a package refers to, keyed by item.
type PackageRefs = HashMap<(ModuleId, usize), Vec<(ModuleId, usize)>>;
pub use guarantees::{Guarantee, GuaranteeKind, Verdict, Weakening, assumed_changes, weakenings};
pub use slot_tunes::{SlotRuleItem, SlotTuneRules};

/// The only parameters of effect built-ins that decide nothing (N8: the rule is inverted to fail
/// closed). Every other parameter of every callee decides what the effect does: an operand of a
/// deciding parameter with no role must hold no text and be no option word, else the site is
/// undominated. Each entry names only parameters that provably cannot widen the effect or carry
/// model text into it; a test pins this list exactly, so any addition shows in review.
pub const NON_DECIDING: &[(&str, &str, &str)] = &[
    (
        "eval.run_tests",
        "format",
        "selects how the report is parsed; the command, which decides what runs, is checked",
    ),
    (
        "tools.edit_file",
        "old",
        "selects where the checked new text goes; it adds no text to the file",
    ),
    (
        "model.loop",
        "until",
        "a stop predicate can only end the loop sooner",
    ),
    (
        "agents.spawn",
        "budget",
        "a child's budget is capped by its parent's (attenuation), so it can only lower a cap",
    ),
];

/// The types an operand may have to need no tie on a deciding parameter with no role
/// ([`walk::data_free_type`]); a test pins this list against the code's behaviour.
pub const DATA_FREE_TYPES: &[&str] = &[
    "Unit",
    "Never",
    "Bool",
    "Int",
    "Float",
    "Duration",
    "Money",
    "Range",
    "Handle",
    "Option of one of these",
];

/// Built-ins that run tools a model chooses, whatever their operands: an obligation that covers
/// one is reported `assumed`, never `discharged`.
const MODEL_CHOSEN: &[&str] = &["model.loop"];

/// Where an effect site of one item stands.
struct Site {
    span: Span,
    what: String,
}

impl Checker<'_> {
    /// The obligation check over every package of the load: `C0061` to `C0064`, the guarantees
    /// and the verdicts.
    pub(crate) fn obligation_rules(&mut self, results: &Results) {
        let modules = self.checked_modules();
        let mut by_package: BTreeMap<String, Vec<ModuleId>> = BTreeMap::new();
        for &m in &modules {
            by_package
                .entry(self.module(m).package.to_string())
                .or_default()
                .push(m);
        }
        let tune_seeds = self.tune_seeds(&modules);
        self.slot_tune_rules = self.slot_tune_rules(results, &modules, &tune_seeds);
        let tune_deps = self.tune_dependencies(&modules, tune_seeds);
        for (package, ms) in by_package {
            self.package_obligations(results, &package, &ms, &tune_deps);
        }
    }

    fn package_obligations(
        &mut self,
        results: &Results,
        package: &str,
        ms: &[ModuleId],
        tune_deps: &std::collections::HashSet<ItemRef>,
    ) {
        let mut obs: Vec<Ob> = Vec::new();
        for &m in ms {
            obs.extend(self.read_obligations(m));
        }
        let check_names: BTreeSet<String> = obs.iter().map(|o| o.check_name.clone()).collect();
        let mut invariants: Vec<(ModuleId, usize)> = Vec::new();
        let mut exemptions: Vec<(ModuleId, usize, String)> = Vec::new();
        for &m in ms {
            self.item_attrs(m, &check_names, &mut invariants, &mut exemptions);
        }
        let canary = self.canary(ms);
        self.check_tunes(ms, canary.is_some());
        if !tune_deps.is_empty() {
            self.check_tune_guards(results, ms, tune_deps);
        }
        if canary.is_none() {
            for &m in ms {
                for item in self.items(Origin::Module(m)) {
                    if let ast::ItemKind::Slot(slot) = &item.kind {
                        self.report(
                            Origin::Module(m),
                            Code::Canary,
                            slot.name.span,
                            "a package with a delegation slot must name a canary suite".to_owned(),
                        );
                    }
                }
            }
        }
        if obs.is_empty() && invariants.is_empty() && exemptions.is_empty() && canary.is_none() {
            return;
        }
        let refs = self.package_refs(ms);
        self.check_tune_regions(&refs, &obs, &invariants);
        let mut verdict = Verdict {
            package: package.to_owned(),
            ..Verdict::default()
        };
        self.record_guarantees(package, &refs, &obs, &invariants);
        self.record_exemptions(package, &refs, &exemptions, &mut verdict);
        if let Some(suite) = &canary {
            verdict.assumed.push(format!("canary suite `{suite}`"));
            self.guarantees.push(Guarantee {
                package: package.to_owned(),
                kind: GuaranteeKind::Canary,
                key: "canary".to_owned(),
                hash: crate::sha256::sha256(suite.as_bytes()),
            });
        }
        self.dominance_verdicts(results, ms, &obs, &exemptions, &mut verdict);
        self.unnamed_effects(results, ms, &obs, &mut verdict);
        if !obs.is_empty() || !invariants.is_empty() {
            self.run_guard_lint(results, ms, &obs, &mut verdict);
        }
        self.verdicts.push(verdict);
    }

    fn check_tune_regions(
        &mut self,
        refs: &PackageRefs,
        obs: &[Ob],
        invariants: &[(ModuleId, usize)],
    ) {
        let mut pending = invariants.to_vec();
        pending.extend(obs.iter().filter_map(|ob| match ob.check.origin {
            Origin::Module(module) => Some((module, ob.check.index)),
            Origin::Std(_) => None,
        }));
        if let Some(rules) = &mut self.slot_tune_rules {
            rules.protect(pending.iter().copied());
        }
        let mut seen = std::collections::HashSet::new();
        while let Some((module, index)) = pending.pop() {
            if !seen.insert((module, index)) {
                continue;
            }
            let item = &self.module(module).ast.items[index];
            if matches!(&item.kind, ItemKind::Const(decl)
                if decl.tune.as_ref().is_some_and(|tune| tune.evolvable))
            {
                self.report(
                    Origin::Module(module),
                    Code::Tune,
                    item.span,
                    "an invariant or obligation check reads this evolvable tune".to_owned(),
                );
            }
            if let Some(edges) = refs.get(&(module, index)) {
                pending.extend(edges.iter().copied());
            }
        }
    }

    /// The obligation and invariant guarantees of one package.
    fn record_guarantees(
        &mut self,
        package: &str,
        refs: &PackageRefs,
        obs: &[Ob],
        invariants: &[(ModuleId, usize)],
    ) {
        for ob in obs {
            let ItemRef {
                origin: Origin::Module(cm),
                index,
            } = ob.check
            else {
                continue;
            };
            let region = self.region_hash(refs, cm, index);
            // Keyed by the declaring module and the text, so two modules' obligations with the
            // same text (each with its own check) are two guarantees.
            let key = format!("{}::{}", self.module(cm).path, ob.text);
            let text = format!("{key}\n{}", crate::sha256::hex(&region));
            self.guarantees.push(Guarantee {
                package: package.to_owned(),
                kind: GuaranteeKind::Obligation,
                key,
                hash: crate::sha256::sha256(text.as_bytes()),
            });
        }
        for &(m, index) in invariants {
            let name = crate::check::item_name(&self.module(m).ast.items[index].kind)
                .map_or_else(String::new, |i| i.name.clone());
            self.guarantees.push(Guarantee {
                package: package.to_owned(),
                kind: GuaranteeKind::Invariant,
                key: format!("{}::{name}", self.module(m).path),
                hash: self.region_hash(refs, m, index),
            });
        }
    }

    /// The `@exempt` opt-outs of one package: each an uncovered line and an exemption guarantee.
    fn record_exemptions(
        &mut self,
        package: &str,
        refs: &PackageRefs,
        exemptions: &[(ModuleId, usize, String)],
        verdict: &mut Verdict,
    ) {
        for (m, index, check) in exemptions {
            let name = crate::check::item_name(&self.module(*m).ast.items[*index].kind)
                .map_or_else(String::new, |i| i.name.clone());
            let key = format!("{}::{name}::{check}", self.module(*m).path);
            verdict
                .uncovered
                .push(format!("`{name}` opts out of `{check}` (`@exempt`)"));
            // The opted-out item's region is hashed, so widening it (a new effect, a new
            // callee) is a weakening as much as adding an opt-out is.
            let region = self.region_hash(refs, *m, *index);
            let text = format!("{key}\n{}", crate::sha256::hex(&region));
            self.guarantees.push(Guarantee {
                package: package.to_owned(),
                kind: GuaranteeKind::Exemption,
                hash: crate::sha256::sha256(text.as_bytes()),
                key,
            });
        }
    }

    /// Dominance: each obligation's verdict line (`C0062`).
    fn dominance_verdicts(
        &mut self,
        results: &Results,
        ms: &[ModuleId],
        obs: &[Ob],
        exemptions: &[(ModuleId, usize, String)],
        verdict: &mut Verdict,
    ) {
        for ob in obs {
            let (failures, opted_out) = self.enforce(results, ms, ob, exemptions);
            let model_check = match ob.check.origin {
                Origin::Module(cm) => results
                    .summaries
                    .get(&(cm, ob.check.index))
                    .is_some_and(|s| s.effects.intersects(Effects::MODEL)),
                Origin::Std(_) => false,
            };
            if failures > 0 {
                verdict.uncovered.push(format!(
                    "obligation `{}`: {failures} site(s) not dominated",
                    ob.text
                ));
            } else if opted_out > 0 {
                verdict.uncovered.push(format!(
                    "obligation `{}`: {opted_out} site(s) in items that opt out (`@exempt`)",
                    ob.text
                ));
            } else if let Some(what) = self.model_chosen_site(results, ms, ob) {
                verdict.assumed.push(format!(
                    "obligation `{}`: it covers `{what}`, which runs tools a model chooses",
                    ob.text
                ));
            } else if model_check {
                verdict.assumed.push(format!(
                    "obligation `{}`: its check calls a model, so the prompt text is the check",
                    ob.text
                ));
            } else {
                verdict.discharged.push(format!("obligation `{}`", ob.text));
            }
        }
    }

    /// Watched effects no obligation names.
    fn unnamed_effects(
        &self,
        results: &Results,
        ms: &[ModuleId],
        obs: &[Ob],
        verdict: &mut Verdict,
    ) {
        let mut unnamed: BTreeSet<String> = BTreeSet::new();
        for &m in ms {
            for site in self.sites(results, m, None) {
                if !obs.iter().any(|ob| self.site_of(results, ob, m, site.span)) {
                    unnamed.insert(site.what);
                }
            }
        }
        for what in unnamed {
            verdict
                .uncovered
                .push(format!("`{what}` (no obligation names it)"));
        }
    }

    /// The guard lint (`C0063`) over every item of the package's modules.
    fn run_guard_lint(
        &mut self,
        results: &Results,
        ms: &[ModuleId],
        obs: &[Ob],
        verdict: &mut Verdict,
    ) {
        let checks: Vec<ItemRef> = obs.iter().map(|o| o.check).collect();
        for &m in ms {
            let deciders = self.deciders(m);
            let items = &self.module(m).ast.items;
            let mut found = Vec::new();
            for item in items {
                if allows(item, "obligation_guard") {
                    continue;
                }
                let f = self.guard_lint(
                    results,
                    m,
                    item,
                    &checks,
                    &deciders,
                    Some(&std::collections::HashSet::new()),
                );
                for span in &f.result_gates {
                    verdict.assumed.push(format!(
                        "a gate decided by a model or agent result at {}:{}:{}",
                        self.module(m).path,
                        span.line,
                        span.col
                    ));
                }
                found.extend(f.warnings);
            }
            for (span, message) in found {
                self.report(Origin::Module(m), Code::ObligationGuard, span, message);
            }
        }
    }

    /// `@invariant` and `@exempt(check)` on the items of module `m` (`C0061` where misplaced).
    fn item_attrs(
        &mut self,
        m: ModuleId,
        checks: &BTreeSet<String>,
        invariants: &mut Vec<(ModuleId, usize)>,
        exemptions: &mut Vec<(ModuleId, usize, String)>,
    ) {
        let items = &self.module(m).ast.items;
        let mut problems: Vec<(Span, String)> = Vec::new();
        for (index, item) in items.iter().enumerate() {
            let callable = matches!(item.kind, ItemKind::Fn(_) | ItemKind::Harness(_));
            for a in &item.attrs {
                match a.name.name.as_str() {
                    "invariant" => {
                        if !callable || a.args.is_some() {
                            problems.push((
                                a.span,
                                "`@invariant` takes no arguments and marks a function or harness"
                                    .to_owned(),
                            ));
                        } else {
                            invariants.push((m, index));
                        }
                    }
                    "exempt" => {
                        let named = match a.args.as_deref() {
                            Some([arg]) if arg.name.is_none() => match &arg.value.kind {
                                ExprKind::Name(id) => Some(id.name.clone()),
                                _ => None,
                            },
                            _ => None,
                        };
                        match named {
                            Some(check) if callable && checks.contains(&check) => {
                                exemptions.push((m, index, check));
                            }
                            _ => problems.push((
                                a.span,
                                "`@exempt(check)` marks a function or harness and names the check \
                                 of one of the package's obligations"
                                    .to_owned(),
                            )),
                        }
                    }
                    _ => {}
                }
            }
        }
        for (span, message) in problems {
            self.report(Origin::Module(m), Code::ObligationDecl, span, message);
        }
    }

    /// The package's canary suite, when a module's `meta` names one (`C0064` when it is not a
    /// plain, non-empty string).
    fn canary(&mut self, ms: &[ModuleId]) -> Option<String> {
        let mut found = None;
        for &m in ms {
            let Some(meta) = &self.module(m).ast.meta else {
                continue;
            };
            for f in &meta.fields {
                let ast::FieldInit::Field { name, value } = f else {
                    continue;
                };
                if name.name != "canary" {
                    continue;
                }
                let text = match &value.kind {
                    ExprKind::Lit(ast::Lit::Str(s)) => ratio_names::plain_text(s),
                    _ => None,
                };
                match text {
                    Some(t) if !t.trim().is_empty() => found = Some(t),
                    _ => self.report(
                        Origin::Module(m),
                        Code::Canary,
                        value.span,
                        "`canary` names a suite with a plain, non-empty string".to_owned(),
                    ),
                }
            }
        }
        found
    }

    /// The watched effect sites of module `m`, for obligation `ob` (or every watched effect
    /// with `None`).
    fn sites(&self, results: &Results, m: ModuleId, ob: Option<&Ob>) -> Vec<Site> {
        let mut out: Vec<Site> = Vec::new();
        for (k, r) in &self.table_of(m).res {
            let Res::Item(r) = r else {
                continue;
            };
            let span = self.key_span(m, *k);
            let covered = match ob {
                Some(ob) => self.covers(results, ob, m, *r),
                None => self.watched(results, m, *r),
            };
            if covered {
                out.push(Site {
                    span,
                    what: self.display(*r),
                });
            }
        }
        for (mm, span) in &self.records.harness_calls {
            if *mm == m {
                out.push(Site {
                    span: *span,
                    what: "a harness value".to_owned(),
                });
            }
        }
        out.sort_by_key(|s| (s.span.start, s.span.end));
        out.dedup_by_key(|s| (s.span.start, s.span.end));
        out
    }

    /// The span a table key stands for, with its line and column (found from the source).
    fn key_span(&self, m: ModuleId, k: Key) -> Span {
        let source = &self.module(m).source;
        let at = |offset: usize| {
            let before = source.get(..offset).unwrap_or("");
            let line = before.matches('\n').count() + 1;
            let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
            (
                u32::try_from(line).unwrap_or(u32::MAX),
                u32::try_from(col).unwrap_or(u32::MAX),
            )
        };
        let (line, col) = at(k.start);
        let (end_line, end_col) = at(k.end);
        Span {
            start: k.start,
            end: k.end,
            line,
            col,
            end_line,
            end_col,
        }
    }

    fn display(&self, r: ItemRef) -> String {
        let name = crate::check::item_name(&self.item(r).kind).map_or_else(String::new, |i| {
            crate::builtins::builtin_name(&i.name).to_owned()
        });
        match r.origin {
            Origin::Std(s) if !matches!(self.std[s].name, "control" | "prelude") => {
                format!("{}.{name}", self.std[s].name)
            }
            _ => name,
        }
    }

    /// Whether naming `r` in module `m` is a watched effect (a write, a command, the network,
    /// delegation or any tool) made outside the package.
    fn watched(&self, results: &Results, m: ModuleId, r: ItemRef) -> bool {
        match r.origin {
            Origin::Std(_) => {
                matches!(self.sig(r), ItemSig::Fn(sig) if sig.traits.effects.intersects(Effects::GUARDED))
            }
            Origin::Module(other) => {
                self.module(other).package != self.module(m).package
                    && results
                        .summaries
                        .get(&(other, r.index))
                        .is_some_and(|s| s.effects.intersects(Effects::GUARDED))
            }
        }
    }

    /// Whether naming `r` in module `m` is a site of `ob`.
    fn covers(&self, results: &Results, ob: &Ob, m: ModuleId, r: ItemRef) -> bool {
        match r.origin {
            Origin::Std(_) => {
                let ItemSig::Fn(sig) = self.sig(r) else {
                    return false;
                };
                let effects = sig.traits.effects;
                effects.intersects(Effects::ANY_TOOL)
                    || ob.kinds.iter().any(|k| match k {
                        Kind::Builtin(b) => *b == r,
                        Kind::Tool(t) => sig.traits.tools.contains(t),
                        Kind::Class(c) => effects.intersects(*c),
                    })
            }
            Origin::Module(other) => {
                self.module(other).package != self.module(m).package
                    && results.summaries.get(&(other, r.index)).is_some_and(|s| {
                        s.effects.intersects(ob.classes.union(Effects::ANY_TOOL))
                            || s.tools.iter().any(|t| ob.tools.contains(t))
                    })
            }
        }
    }

    /// A site of `ob` that runs tools a model chooses ([`MODEL_CHOSEN`]), if it has one.
    fn model_chosen_site(&self, results: &Results, ms: &[ModuleId], ob: &Ob) -> Option<String> {
        ms.iter()
            .flat_map(|&m| self.sites(results, m, Some(ob)))
            .map(|s| s.what)
            .find(|w| MODEL_CHOSEN.contains(&w.as_str()))
    }

    /// Whether the watched site at `span` of module `m` is one of `ob`'s.
    fn site_of(&self, results: &Results, ob: &Ob, m: ModuleId, span: Span) -> bool {
        match self.table_of(m).res.get(&Key::from(span)) {
            Some(Res::Item(r)) => self.covers(results, ob, m, *r),
            _ => true,
        }
    }

    /// For each call of a declaration in module `m`, by the call's span, the call's plan for
    /// obligation `ob`: which parameters decide what it does ([`DECIDING`], else the parameters
    /// whose types hold text), and the role each must fill. A kind of `ob` that names roles
    /// and matches the callee gives them by name; otherwise the deciding parameters take the
    /// pinned arguments in order (N4).
    fn plans(&self, m: ModuleId, ob: &Ob) -> HashMap<Key, walk::Plan> {
        let mut out = HashMap::new();
        for (k, info) in &self.table_of(m).calls {
            let Some(r) = info.callee else {
                continue;
            };
            let ItemSig::Fn(sig) = self.sig(r) else {
                continue;
            };
            let std = matches!(r.origin, Origin::Std(_));
            let deciding = self.deciding_mask(r);
            let counted = self.counted_mask(r);
            let explicit = ob.roles.iter().find(|(kind, _)| match kind {
                Kind::Builtin(b) => *b == r,
                Kind::Tool(t) => std && sig.traits.tools.contains(t),
                Kind::Class(_) => false,
            });
            let roles: Vec<Option<usize>> = if let Some((_, pairs)) = explicit {
                sig.params
                    .iter()
                    .map(|p| {
                        pairs
                            .iter()
                            .find(|(n, _)| *n == p.name)
                            .map(|(_, pin)| *pin)
                    })
                    .collect()
            } else if counted.iter().filter(|d| **d).count() == ob.args.len() {
                // The default order: only when the counted deciding parameters and the pinned
                // arguments match one to one (N5); otherwise no role is known and the site
                // fails closed. A deciding option word (an enum of unit variants) takes no role:
                // it must be left to its default or be a value the gate read (N7).
                let mut next = 0usize;
                counted
                    .iter()
                    .map(|d| {
                        if *d {
                            next += 1;
                            Some(next - 1)
                        } else {
                            None
                        }
                    })
                    .collect()
            } else {
                vec![None; deciding.len()]
            };
            out.insert(*k, walk::Plan { deciding, roles });
        }
        out
    }

    /// Which parameters of callee `r` decide what it does: all of them, except the
    /// [`NON_DECIDING`] entries of a built-in (N8).
    pub(super) fn deciding_mask(&self, r: ItemRef) -> Vec<bool> {
        let ItemSig::Fn(sig) = self.sig(r) else {
            return Vec::new();
        };
        let std = matches!(r.origin, Origin::Std(_));
        let shown = self.display(r);
        sig.params
            .iter()
            .map(|p| {
                !(std
                    && NON_DECIDING
                        .iter()
                        .any(|(path, param, _)| *path == shown && *param == p.name))
            })
            .collect()
    }

    /// The deciding parameters of callee `r` that count for the default order of roles: every
    /// deciding parameter that can hold text. An option word (an enum of unit variants, N7) and
    /// a value with no text (a number, a flag, a handle) take no role by default; with no role
    /// an option word must be left to its default or be a value the gate read.
    pub(super) fn counted_mask(&self, r: ItemRef) -> Vec<bool> {
        let ItemSig::Fn(sig) = self.sig(r) else {
            return Vec::new();
        };
        sig.params
            .iter()
            .zip(self.deciding_mask(r))
            .map(|(p, d)| {
                d && !walk::unit_enum_type(&self.types, p.ty)
                    && !walk::data_free_type(&self.types, p.ty)
            })
            .collect()
    }

    /// Enforces `ob` over the package; returns how many sites it does not dominate, and how
    /// many sit in items that opt out of its check.
    fn enforce(
        &mut self,
        results: &Results,
        ms: &[ModuleId],
        ob: &Ob,
        exemptions: &[(ModuleId, usize, String)],
    ) -> (usize, usize) {
        let mut failures = 0;
        let mut opted_out = 0;
        for &m in ms {
            let sites = self.sites(results, m, Some(ob));
            let items = &self.module(m).ast.items;
            let mut reports: Vec<(Span, String)> = Vec::new();
            let plans = self.plans(m, ob);
            for (index, item) in items.iter().enumerate() {
                if matches!(item.kind, ItemKind::Test(_) | ItemKind::Obligation(_)) {
                    continue;
                }
                let here: Vec<&Site> = sites
                    .iter()
                    .filter(|s| s.span.start >= item.span.start && s.span.end <= item.span.end)
                    .collect();
                if exemptions
                    .iter()
                    .any(|(em, ei, c)| *em == m && *ei == index && *c == ob.check_name)
                {
                    opted_out += here.len();
                    continue;
                }
                let mut w = walk::Walk::new(self.table_of(m), &self.types, &plans, ob);
                w.item(item);
                let mut handlers = w.in_handler.clone();
                handlers.sort_by_key(|s| (s.start, s.end));
                handlers.dedup_by_key(|s| (s.start, s.end));
                for span in handlers {
                    reports.push((
                        span,
                        format!(
                            "the check `{}` of an obligation is inside a `try` body: a handler \
                             could swallow its failure, so it gates nothing",
                            ob.check_name
                        ),
                    ));
                }
                for site in here {
                    let gate = w.reached.get(&Key::from(site.span)).copied().flatten();
                    let tied = w.tied.get(&Key::from(site.span)).copied().unwrap_or(false);
                    if gate.is_some() && tied {
                        continue;
                    }
                    failures += 1;
                    let mut message = format!(
                        "`{}` is an effect the obligation `{}` covers, and no gate of `{}({})` \
                         dominates it",
                        site.what,
                        ob.text,
                        ob.check_name,
                        ob.args.join(", ")
                    );
                    if gate.is_some() {
                        message.push_str(
                            ": its operands are not the values the check read (each must be a \
                             pinned root or a field of one, a pinned literal, or a value with no \
                             text)",
                        );
                    } else if !w.unpinned.is_empty() {
                        message.push_str(
                            ": a call of the check with other arguments than the pinned ones \
                             counts for nothing",
                        );
                    }
                    reports.push((site.span, message));
                }
            }
            for (span, message) in reports {
                self.report(Origin::Module(m), Code::ObligationUnmet, span, message);
            }
        }
        (failures, opted_out)
    }
}

/// Whether `item` carries `@allow(lint)`.
fn allows(item: &ast::Item, lint: &str) -> bool {
    item.attrs.iter().any(|a| {
        a.name.name == "allow"
            && a.args
                .iter()
                .flatten()
                .any(|x| matches!(&x.value.kind, ExprKind::Name(id) if id.name == lint))
    })
}
