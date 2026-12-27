//! Declaration dependencies needed to validate changes to prepared slot selections.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use ratio_names::ModuleId;

use crate::analysis::Results;
use crate::check::Checker;
use crate::{ItemRef, Origin};

/// A declaration identified by its loaded module and source item index.
pub type SlotRuleItem = (ModuleId, usize);

/// Checker-derived facts shared by the delegation slots in one checked load.
#[derive(Debug)]
pub struct SlotTuneRules {
    tunes: BTreeSet<SlotRuleItem>,
    protected: BTreeSet<SlotRuleItem>,
    audited: BTreeSet<SlotRuleItem>,
    readers: BTreeMap<SlotRuleItem, Vec<SlotRuleItem>>,
}

impl SlotTuneRules {
    pub(super) fn protect(&mut self, items: impl IntoIterator<Item = SlotRuleItem>) {
        self.protected.extend(items);
    }

    /// Whether the effective slot selections let an evolvable tune reach a protected consumer.
    #[must_use]
    pub fn rejects(&self, selections: &HashMap<SlotRuleItem, SlotRuleItem>) -> bool {
        let mut selected_readers: HashMap<_, Vec<_>> = HashMap::new();
        for (&slot, &target) in selections {
            selected_readers.entry(target).or_default().push(slot);
        }
        let tuned = self.reach_readers(&self.tunes, &selected_readers);
        if self
            .protected
            .iter()
            .any(|&item| tuned.contains(&(item, true)))
        {
            return true;
        }

        // A replacement can also add a trust site to a caller with a separate tune dependency.
        let audited = self.reach_readers(&self.audited, &selected_readers);
        tuned.iter().any(|&(item, via_slot)| {
            audited.contains(&(item, true)) || (via_slot && audited.contains(&(item, false)))
        })
    }

    fn reach_readers(
        &self,
        seeds: &BTreeSet<SlotRuleItem>,
        selected_readers: &HashMap<SlotRuleItem, Vec<SlotRuleItem>>,
    ) -> HashSet<(SlotRuleItem, bool)> {
        let mut pending: Vec<_> = seeds.iter().map(|&item| (item, false)).collect();
        let mut seen = HashSet::new();
        while let Some((item, via_slot)) = pending.pop() {
            if !seen.insert((item, via_slot)) {
                continue;
            }
            if let Some(readers) = self.readers.get(&item) {
                pending.extend(readers.iter().map(|&reader| (reader, via_slot)));
            }
            if let Some(slots) = selected_readers.get(&item) {
                pending.extend(slots.iter().map(|&slot| (slot, true)));
            }
        }
        seen
    }
}

fn source_item(reference: ItemRef) -> Option<SlotRuleItem> {
    match reference.origin {
        Origin::Module(module) => Some((module, reference.index)),
        Origin::Std(_) => None,
    }
}

impl Checker<'_> {
    pub(super) fn slot_tune_rules(
        &self,
        results: &Results,
        modules: &[ModuleId],
        tunes: &HashSet<ItemRef>,
    ) -> Option<SlotTuneRules> {
        if tunes.is_empty()
            || !modules
                .iter()
                .any(|&module| !self.table_of(module).slot_defaults.is_empty())
        {
            return None;
        }
        let mut readers: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for ((module, item), targets) in self.package_refs(modules) {
            // Slot dependencies are rebuilt from the selections being considered.
            if !self.table_of(module).slot_defaults.contains_key(&item) {
                for target in targets {
                    readers.entry(target).or_default().push((module, item));
                }
            }
        }
        for refs in readers.values_mut() {
            refs.sort_unstable();
            refs.dedup();
        }
        let mut rules = SlotTuneRules {
            tunes: tunes.iter().copied().filter_map(source_item).collect(),
            protected: BTreeSet::new(),
            audited: results
                .trust_sites
                .iter()
                .map(|site| (site.module, site.item))
                .collect(),
            readers,
        };
        for &module in modules {
            let deciders = self.deciders(module);
            let refusals = self.refusal_references(module);
            for (index, item) in self.module(module).ast.items.iter().enumerate() {
                if self.protected_tune_item(results, module, index, &refusals) {
                    rules.protect([(module, index)]);
                }
                let guard = self.guard_lint(results, module, item, &[], &deciders, None);
                rules.protect(guard.protected_refs.into_iter().filter_map(source_item));
            }
        }
        Some(rules)
    }
}
