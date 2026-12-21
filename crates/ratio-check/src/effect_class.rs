//! Static effect classes (R-RT/EFFECT; chapter 03, "Effect classes").
//!
//! A `fn` or a harness may declare `effects: model` after its return type. Its body, and
//! everything it calls, may then make only model effects: the model calls of `model` and
//! `think` (not `think.clarify`, which asks the person, `think.formalise`, which may run an MCP
//! tool, or `model.loop`, which runs tools), a few engine reads of `control` (`retry`,
//! `cancelled`, `budget_left`, `spent`), and pure computation. The rule is an allow-list, so it
//! fails closed: a built-in added later, or one whose kind the table does not declare, is
//! outside the class until it is reviewed into it. Among what it refuses are the effects a
//! model-only frame's `tools: []` does not stop: `session.stream`, `memory.remember`, writes of
//! `state`, `think.clarify` and `agents.spawn`.
//!
//! Effects are counted where a function value is made or named (as for purity, in
//! [`crate::effects`]), so a closure written in the body counts for the body. A value made
//! elsewhere can reach the body only through a parameter, so a body of the class may not take a
//! parameter that holds a function or a harness, and may not call a harness value.
//!
//! The worklist visits each call edge once. Each body's violations are found from its
//! [`EffectLog`], then "outside the class" spreads backwards along calls. The
//! class is additive: a program without the annotation is checked exactly as before, and no
//! rule here applies to a value a body of the class returns (its output stays model-derived for
//! `C0039` and `C0053`, and every obligation still applies where it flows; R-T5).

use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fmt::Write as _;

use ratio_syntax::Span;
use ratio_syntax::ast::{Ident, ItemKind};

use crate::analysis::Effects;
use crate::builtins::builtin_name;
use crate::check::{Checker, item_name};
use crate::diag::Code;
use crate::effects::EffectLog;
use crate::tables::{ItemRef, Origin};

/// The static effect class of a `fn` or a harness (chapter 03, "Effect classes").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectClass {
    /// No class declared: the body may make any effect its frame allows.
    Any,
    /// `effects: model`, checked: the body and everything it calls make only model effects.
    Model,
}

/// The one class a program may declare.
const MODEL: &str = "model";

/// The engine reads of `control` a body of the class may make.
const CONTROL_READS: [&str; 4] = ["retry", "cancelled", "budget_left", "spent"];

/// Model built-ins that may do more than call a model, outside the class whatever the table
/// declares: `think.formalise` (its `via` runs an MCP tool), `model.loop` (it runs tools).
const MODEL_EXCLUDED: [&str; 2] = ["think.formalise", "model.loop"];

/// Limit the number of intermediate calls in a diagnostic.
const MAX_WITNESS_HOPS: usize = 4;

/// A single link to the reason an item falls outside the class.
#[derive(Clone, Copy)]
enum Cause {
    Own,
    Unchecked(ItemRef),
    Uses(ItemRef),
}

/// One violation of the class in a body: where, the full message, and the short witness a
/// caller's message names.
struct Violation {
    span: Span,
    message: String,
    witness: String,
}

impl Checker<'_> {
    /// Checks every `effects:` annotation (`C0066`) and records each `fn`'s and harness's
    /// class.
    pub(crate) fn effect_classes(&mut self) {
        let mut has_annotations = false;
        for r in self.logs.keys().copied() {
            let kind = &self.item(r).kind;
            if matches!(kind, ItemKind::Fn(_) | ItemKind::Harness(_)) {
                has_annotations |= declared_class(kind).is_some();
                if let Origin::Module(module) = r.origin {
                    self.effect_classes
                        .insert((module, r.index), EffectClass::Any);
                }
            }
        }
        if !has_annotations {
            return;
        }

        let mut nodes: Vec<ItemRef> = self
            .logs
            .keys()
            .copied()
            .filter(|r| {
                matches!(
                    self.item(*r).kind,
                    ItemKind::Fn(_) | ItemKind::Prompt(_) | ItemKind::Harness(_)
                )
            })
            .collect();
        nodes.sort();
        let own: HashMap<ItemRef, Vec<Violation>> = nodes
            .iter()
            .map(|r| (*r, self.own_violations(&self.logs[r])))
            .collect();
        let outside = self.outside_class(&nodes, &own);
        for r in nodes {
            if let Some(written) = declared_class(&self.item(r).kind)
                && self.model_class_holds(r, written, &own, &outside)
                && let Origin::Module(module) = r.origin
            {
                self.effect_classes
                    .insert((module, r.index), EffectClass::Model);
            }
        }
    }

    /// Reports every violation of an annotated body; whether there was none.
    fn model_class_holds(
        &mut self,
        r: ItemRef,
        written: &Ident,
        own: &HashMap<ItemRef, Vec<Violation>>,
        outside: &HashMap<ItemRef, Cause>,
    ) -> bool {
        let before = self.diags.len();
        if written.name != MODEL {
            self.report(
                r.origin,
                Code::EffectClass,
                written.span,
                format!(
                    "unknown effect class `{}`: the only effect class is `model`",
                    written.name
                ),
            );
        }
        self.callable_params(r);
        for v in &own[&r] {
            self.report(r.origin, Code::EffectClass, v.span, v.message.clone());
        }
        let mut calls: Vec<(ItemRef, Span)> = self.logs[&r]
            .calls
            .iter()
            .chain(&self.logs[&r].harness_sites)
            .copied()
            .collect();
        calls.sort_by_key(|(_, s)| (s.start, s.end));
        calls.dedup_by_key(|(_, s)| (s.start, s.end));
        for (callee, span) in calls {
            if outside.contains_key(&callee) {
                let witness = self.render_witness(callee, own, outside);
                let name = self.declared_name(callee);
                self.report(
                    r.origin,
                    Code::EffectClass,
                    span,
                    format!(
                        "`{name}` makes an effect outside the effect class `model` ({witness}), \
                         so a body declared `effects: model` may not use it"
                    ),
                );
            }
        }
        self.diags.len() == before
    }

    /// Reports each parameter of an annotated body whose type holds a function or a harness.
    fn callable_params(&mut self, r: ItemRef) {
        let Some(sig) = self.fn_sig(r) else {
            return;
        };
        let params = match &self.item(r).kind {
            ItemKind::Fn(d) => &d.params,
            ItemKind::Harness(d) => &d.params,
            _ => return,
        };
        for (param, ps) in params.iter().zip(sig.params.iter()) {
            if self.types.holds_callable(ps.ty) {
                self.report(
                    r.origin,
                    Code::EffectClass,
                    param.ty.span,
                    format!(
                        "the parameter `{}` holds a function or a harness, which a body declared \
                         `effects: model` may not take (calling it could make any effect)",
                        param.name.name
                    ),
                );
            }
        }
    }

    /// The violations a body makes itself: built-ins outside the class and calls of harness
    /// values.
    fn own_violations(&self, log: &EffectLog) -> Vec<Violation> {
        let mut found: Vec<Violation> = Vec::new();
        for (builtin, span) in &log.builtins {
            if let Err(why) = self.model_builtin(*builtin) {
                let shown = self.builtin_shown(*builtin);
                found.push(Violation {
                    span: *span,
                    message: format!(
                        "`{shown}` {why}, outside the effect class `model` declared by \
                         `effects: model`"
                    ),
                    witness: format!("it reaches `{shown}`"),
                });
            }
        }
        for span in &log.harness_values {
            found.push(Violation {
                span: *span,
                message: "calling a harness value, whose effects are not known, in a body \
                          declared `effects: model`"
                    .to_owned(),
                witness: "it calls a harness value".to_owned(),
            });
        }
        found.sort_by_key(|v| (v.span.start, v.span.end));
        found.dedup_by_key(|v| (v.span.start, v.span.end));
        found
    }

    /// The items whose bodies, or whose callees', make an effect outside the class, each with
    /// a witness: a worklist backwards along calls, linear in the call graph. A callee without
    /// an effect log (one the checker did not reach) is outside, failing closed.
    fn outside_class(
        &self,
        nodes: &[ItemRef],
        own: &HashMap<ItemRef, Vec<Violation>>,
    ) -> HashMap<ItemRef, Cause> {
        let mut callers: HashMap<ItemRef, Vec<ItemRef>> = HashMap::new();
        let mut outside = HashMap::new();
        let mut work: Vec<ItemRef> = Vec::new();
        let known: HashSet<ItemRef> = nodes.iter().copied().collect();
        for r in nodes {
            let log = &self.logs[r];
            for (callee, _) in log.calls.iter().chain(&log.harness_sites) {
                callers.entry(*callee).or_default().push(*r);
                if !known.contains(callee)
                    && let Entry::Vacant(entry) = outside.entry(*r)
                {
                    entry.insert(Cause::Unchecked(*callee));
                    work.push(*r);
                }
            }
            if !own[r].is_empty()
                && let Entry::Vacant(entry) = outside.entry(*r)
            {
                entry.insert(Cause::Own);
                work.push(*r);
            }
        }
        while let Some(r) = work.pop() {
            for caller in callers.get(&r).into_iter().flatten() {
                if let Entry::Vacant(entry) = outside.entry(*caller) {
                    entry.insert(Cause::Uses(r));
                    work.push(*caller);
                }
            }
        }
        outside
    }

    /// Preserve short traces and bound work and output for deep call chains.
    fn render_witness(
        &self,
        mut current: ItemRef,
        own: &HashMap<ItemRef, Vec<Violation>>,
        outside: &HashMap<ItemRef, Cause>,
    ) -> String {
        let mut witness = String::from("it ");
        for depth in 0..=MAX_WITNESS_HOPS {
            match outside[&current] {
                Cause::Own => {
                    let reason = &own[&current][0].witness;
                    witness.push_str(reason.strip_prefix("it ").unwrap_or(reason));
                    return witness;
                }
                Cause::Unchecked(callee) => {
                    let name = self.declared_name(callee);
                    let _ = write!(witness, "uses `{name}`, which cannot be checked");
                    return witness;
                }
                Cause::Uses(callee) if depth < MAX_WITNESS_HOPS => {
                    let name = self.declared_name(callee);
                    let _ = write!(witness, "uses `{name}`, which ");
                    current = callee;
                }
                Cause::Uses(_) => break,
            }
        }
        witness.push_str("reaches an incompatible effect through more calls");
        witness
    }

    /// Whether an effectful built-in is in the class `model`: `Ok`, or why not.
    fn model_builtin(&self, r: ItemRef) -> Result<(), String> {
        let Origin::Std(s) = r.origin else {
            return Err("is not a built-in".to_owned());
        };
        let module = self.std[s].name;
        let name = self.builtin_bare(r);
        let shown = format!("{module}.{name}");
        let Some(sig) = self.fn_sig(r) else {
            return Err("has no signature".to_owned());
        };
        let t = &sig.traits;
        if module == "control" {
            return if CONTROL_READS.contains(&name.as_str()) {
                Ok(())
            } else {
                Err("makes an engine or trust effect".to_owned())
            };
        }
        if module != "model" && module != "think" {
            return Err(kinds(t.effects));
        }
        if t.user {
            return Err("asks the person".to_owned());
        }
        if MODEL_EXCLUDED.contains(&shown.as_str()) || !t.tools.is_empty() {
            return Err("may run tools".to_owned());
        }
        let only_model = Effects::MODEL.union(Effects::SINK).contains(t.effects)
            && t.effects.contains(Effects::MODEL);
        if !only_model || t.state || t.loads {
            return Err(kinds(t.effects));
        }
        Ok(())
    }

    /// A built-in's name as a program writes it (`session.stream`; `retry` for `control`).
    fn builtin_shown(&self, r: ItemRef) -> String {
        let name = self.builtin_bare(r);
        match r.origin {
            Origin::Std(s) if self.std[s].name != "control" => {
                format!("{}.{name}", self.std[s].name)
            }
            _ => name,
        }
    }

    /// A built-in's own name, without its module or a keyword's trailing `_`.
    fn builtin_bare(&self, r: ItemRef) -> String {
        item_name(&self.item(r).kind).map_or_else(String::new, |i| builtin_name(&i.name).to_owned())
    }

    /// A declaration's name, for messages.
    fn declared_name(&self, r: ItemRef) -> String {
        item_name(&self.item(r).kind).map_or_else(String::new, |i| i.name.clone())
    }
}

/// The class a `fn` or a harness declares, as written.
fn declared_class(kind: &ItemKind) -> Option<&Ident> {
    match kind {
        ItemKind::Fn(d) => d.effects.as_ref(),
        ItemKind::Harness(d) => d.effects.as_ref(),
        _ => None,
    }
}

/// "makes … effects" for a built-in's declared kinds.
fn kinds(effects: Effects) -> String {
    let names: Vec<&str> = effects
        .names()
        .into_iter()
        .filter(|n| *n != "secrecy_sink")
        .collect();
    if names.is_empty() || names.contains(&"other") {
        "makes an effect that is not a model call".to_owned()
    } else {
        format!("makes {} effects", names.join(" and "))
    }
}
