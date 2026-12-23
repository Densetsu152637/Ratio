//! Location-independent review fragments from the canonical IR traversal.

use std::collections::{BTreeMap, BTreeSet};

use super::{Names, Writer};
use crate::{Expr, ExprKind, Program};

/// Ordered fragments per item, keyed by module path and item name.
pub type ItemFragments = BTreeMap<(String, String), Vec<String>>;

/// Behavioural components of one package, before checker summary data is added.
#[derive(Default)]
pub struct BehaviorSnapshot {
    pub instructions: ItemFragments,
    pub prompts: ItemFragments,
    pub budgets: ItemFragments,
    pub effects: BTreeSet<String>,
    pub tools: BTreeSet<String>,
    pub prompt_refs: BTreeSet<crate::ItemId>,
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
pub(super) struct ItemBehavior {
    pub instructions: Vec<String>,
    pub prompts: Vec<String>,
    pub budgets: Vec<String>,
    pub effects: BTreeSet<String>,
    pub tools: BTreeSet<String>,
    pub config_depth: Option<usize>,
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
        let previous = self
            .behavior
            .as_mut()
            .and_then(|behavior| behavior.config_depth.replace(self.depth + 1));
        self.expr(config);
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
        {
            match name {
                "system" | "system_append" => behavior
                    .instructions
                    .push(self.out[start..].trim_start().to_owned()),
                "budget" | "thinking" => behavior
                    .budgets
                    .push(self.out[start..].trim_start().to_owned()),
                _ => {}
            }
        }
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
