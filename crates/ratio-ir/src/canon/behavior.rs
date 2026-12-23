//! Location-independent review fragments from the canonical IR traversal.

use std::collections::{BTreeMap, BTreeSet};

use super::{Names, Writer, quote};
use crate::{Expr, ExprKind, Program};

/// Ordered fragments per item, keyed by module path and item name.
pub type ItemFragments = BTreeMap<(String, String), Vec<String>>;

/// What the groups of a [`BehaviorSnapshot`] do not show of one item.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Residual {
    /// The item's canonical form, with its types, without the covered parts and without the
    /// configuration fields listed in `config`.
    pub definition: String,
    /// Every uncovered configuration field (`spread` for a spread), in order of appearance.
    pub config: BTreeMap<String, Vec<String>>,
}

/// The configuration fields a [`BehaviorSnapshot`] group shows in full. A field that is not
/// here, a new one included, stays in the item's [`Residual`].
#[derive(Clone, Copy)]
enum Covered {
    Instructions,
    Budgets,
}

fn covered(field: &str) -> Option<Covered> {
    match field {
        "system" | "system_append" | ratio_syntax::policy::FIELD => Some(Covered::Instructions),
        "budget" | "thinking" => Some(Covered::Budgets),
        _ => None,
    }
}

/// Behavioural components of one package, before checker summary data is added.
#[derive(Default)]
pub struct BehaviorSnapshot {
    pub instructions: ItemFragments,
    pub prompts: ItemFragments,
    pub budgets: ItemFragments,
    pub effects: BTreeSet<String>,
    pub tools: BTreeSet<String>,
    pub prompt_refs: BTreeSet<crate::ItemId>,
    /// Everything else, per item outside the test overlay, keyed by module path and item name.
    pub residual: BTreeMap<(String, String), Residual>,
}

/// Capture canonical fragments without changing the input IR or its hashes.
/// Returns `None` for an absent package or when the traversal exceeds its stack bound.
#[must_use]
pub fn behavior_snapshot(program: &Program, package: usize) -> Option<BehaviorSnapshot> {
    let package = program.packages.get(package)?;
    crate::stack::run(|max_depth| {
        let names = Names::of(program);
        let mut snapshot = BehaviorSnapshot::default();
        for &module in &package.modules {
            let module = &program.modules[module as usize];
            for item in module
                .items
                .iter()
                .flatten()
                .filter(|item| item.test.is_none())
            {
                let mut rest = Writer::new(&names, &program.enums, &program.types, 0, max_depth);
                rest.residual = Some(ResidualState::default());
                rest.item(&mut item.clone());
                rest.defs();
                if rest.too_deep {
                    return None;
                }
                if let Some(state) = rest.residual {
                    snapshot.residual.insert(
                        (module.path.clone(), item.name.clone()),
                        Residual {
                            definition: rest.out,
                            config: state.config,
                        },
                    );
                }
                let mut writer = Writer::new(&names, &program.enums, &program.types, 0, max_depth);
                writer.behavior = Some(ItemBehavior::default());
                writer.item(&mut item.clone());
                if writer.too_deep {
                    return None;
                }
                if let Some(behavior) = writer.behavior {
                    snapshot.record((&module.path, &item.name), behavior);
                }
            }
        }
        Some(snapshot)
    })
    .flatten()
}

#[derive(Default)]
pub(super) struct ResidualState {
    pub config: BTreeMap<String, Vec<String>>,
    config_depth: Option<usize>,
    /// How many configurations of the item have started, so that a field moved from one to
    /// another differs.
    configs: usize,
}

#[derive(Default)]
pub(super) struct ItemBehavior {
    pub instructions: Vec<String>,
    pub prompts: Vec<String>,
    pub budgets: Vec<String>,
    pub effects: BTreeSet<String>,
    pub tools: BTreeSet<String>,
    pub config_depth: Option<usize>,
    configs: usize,
    pub prompt_depth: usize,
    pub prompt_refs: BTreeSet<crate::ItemId>,
}

impl BehaviorSnapshot {
    fn record(&mut self, key: (&str, &str), item: ItemBehavior) {
        for (group, values) in [
            (&mut self.instructions, item.instructions),
            (&mut self.prompts, item.prompts),
            (&mut self.budgets, item.budgets),
        ] {
            if !values.is_empty() {
                group.insert((key.0.to_owned(), key.1.to_owned()), values);
            }
        }
        self.effects.extend(item.effects);
        self.tools.extend(item.tools);
        self.prompt_refs.extend(item.prompt_refs);
    }
}

impl Writer<'_> {
    pub(super) fn behavior_config(&mut self, config: &mut Expr) {
        let start = self.out.len();
        let depth = self.depth + 1;
        let previous = self
            .behavior
            .as_mut()
            .and_then(|behavior| behavior.config_depth.replace(depth));
        let outer = self.residual.as_mut().and_then(|residual| {
            residual.configs += 1;
            residual.config_depth.replace(depth)
        });
        if let Some(behavior) = &mut self.behavior {
            behavior.configs += 1;
        }
        self.expr(config);
        if let Some(residual) = &mut self.residual {
            residual.config_depth = outer;
        }
        if let Some(behavior) = &mut self.behavior {
            behavior.config_depth = previous;
            if !matches!(config.kind, ExprKind::Record { .. }) {
                let fragment = self.out[start..].to_owned();
                behavior.instructions.push(fragment.clone());
                behavior.budgets.push(fragment);
            }
        }
    }

    pub(super) fn config_field(&mut self, name: &str, start: usize) {
        if let Some(behavior) = &mut self.behavior
            && behavior.config_depth == Some(self.depth)
            && let Some(group) = covered(name)
        {
            let mut fragment = self.out[start..].trim_start().to_owned();
            if behavior.configs > 1 {
                fragment = format!("configuration {}: {fragment}", behavior.configs);
            }
            match group {
                Covered::Instructions => behavior.instructions.push(fragment),
                Covered::Budgets => behavior.budgets.push(fragment),
            }
        }
    }

    /// In the residual pass, takes the record part written from `start` out of the form when it
    /// belongs to a configuration: an uncovered one is kept under its name, and a covered one
    /// is dropped. Beside a spread its place matters, so `mixed` leaves a mark there.
    pub(super) fn residual_part(
        &mut self,
        name: Option<&str>,
        start: usize,
        named: (usize, usize),
        mixed: bool,
    ) {
        let Some(residual) = &mut self.residual else {
            return;
        };
        if residual.config_depth != Some(self.depth) {
            return;
        }
        let field = name.unwrap_or("spread");
        if name.and_then(covered).is_some() {
            self.out.truncate(start);
            self.forget(named);
        } else {
            let text = self.out.split_off(start);
            residual
                .config
                .entry(field.to_owned())
                .or_default()
                .push(format!("{}{text}", residual.configs));
        }
        if mixed {
            self.out.push_str(" (part ");
            self.out.push_str(&quote(field));
            self.out.push(')');
        }
    }

    /// Whether the residual pass leaves out prompt text, which the groups show in full.
    pub(super) fn strips_prompts(&self) -> bool {
        self.residual.is_some()
    }

    /// Whether the record being written is a configuration in the residual pass. Its inferred
    /// type only repeats the names of its fields, which are compared one by one.
    pub(super) fn residual_config(&self) -> bool {
        self.residual
            .as_ref()
            .is_some_and(|residual| residual.config_depth == Some(self.depth))
    }

    pub(super) fn with_config(&mut self, config: &mut Expr, body: &mut Expr) {
        self.out.push_str("(with ");
        self.behavior_config(config);
        self.out.push(' ');
        self.expr(body);
        self.out.push(')');
    }

    pub(super) fn override_config(&mut self, call: &mut Expr, config: &mut Expr) {
        self.out.push_str("(override ");
        self.expr(call);
        self.out.push(' ');
        self.behavior_config(config);
        self.out.push(')');
    }
}
