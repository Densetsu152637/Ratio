//! Validates the user's slot selections against signatures in the prepared closure.

use std::collections::HashMap;
use std::sync::Arc;

use ratio_check::obligation::{SlotRuleItem, SlotTuneRules};
use ratio_ir as ir;
use ratio_names::ModuleId;

use super::items::{PItem, PItemKind};
use super::program::Prepared;

/// Why a requested delegation slot selection was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotSelectionError {
    UnknownSlot,
    UnknownHarness,
    /// The replacement's signature, visibility or use by a protected check is incompatible.
    IncompatibleHarness,
}

impl Prepared {
    /// Select a harness for a slot before sharing this program with an evaluator. Both
    /// names are (source-qualified package, module path, item name).
    ///
    /// # Errors
    ///
    /// The slot and the public replacement harness must belong to the checked closure.
    /// The replacement must exactly match the default harness's checked signature.
    /// A replacement that would let an evolvable tune influence a protected check is refused.
    pub fn select_slot(
        &mut self,
        slot: (&str, &str, &str),
        candidate: (&str, &str, &str),
    ) -> Result<(), SlotSelectionError> {
        let slot = self
            .slot_item_index(slot)
            .ok_or(SlotSelectionError::UnknownSlot)?;
        let PItemKind::Slot { default, .. } = self.items[slot as usize].kind else {
            return Err(SlotSelectionError::UnknownSlot);
        };
        let candidate = self
            .slot_item_index(candidate)
            .ok_or(SlotSelectionError::UnknownHarness)?;
        let incumbent = self.signatures.get(&default);
        let replacement = self.signatures.get(&candidate);
        if incumbent.zip(replacement).is_none_or(|(a, b)| {
            (!b.public && candidate != default) || a.params != b.params || a.returns != b.returns
        }) {
            return Err(SlotSelectionError::IncompatibleHarness);
        }
        if let Some(selection) = &self.slot_tune_selection
            && !selection.allows(&self.items, slot, candidate)
        {
            return Err(SlotSelectionError::IncompatibleHarness);
        }
        self.items[slot as usize].kind = PItemKind::Slot {
            default,
            selected: candidate,
        };
        Ok(())
    }

    fn slot_item_index(&self, (package, path, name): (&str, &str, &str)) -> Option<u32> {
        self.by_package
            .get(&(package.to_owned(), path.to_owned(), name.to_owned()))
            .copied()
    }
}

#[derive(Debug)]
pub(super) struct SlotTuneSelection {
    rules: Arc<SlotTuneRules>,
    source_items: HashMap<u32, SlotRuleItem>,
}

impl SlotTuneSelection {
    pub(super) fn new(
        program: &ir::Program,
        item_index: &HashMap<ir::ItemId, u32>,
    ) -> Option<Self> {
        let rules = program
            .modules
            .iter()
            .flat_map(|module| module.items.iter().flatten())
            .find_map(|item| match &item.kind {
                ir::ItemKind::Slot { tune_rules, .. } => tune_rules.as_ref(),
                _ => None,
            })?;
        let source_items = item_index
            .iter()
            .map(|(id, &index)| (index, (ModuleId(id.module as usize), id.item as usize)))
            .collect();
        Some(Self {
            rules: Arc::clone(rules),
            source_items,
        })
    }

    fn allows(&self, items: &[PItem], slot: u32, candidate: u32) -> bool {
        let effective = items
            .iter()
            .enumerate()
            .filter_map(|(index, item)| match item.kind {
                PItemKind::Slot { selected, .. } => Some((index, selected)),
                _ => None,
            })
            .map(|(index, selected)| {
                let index = u32::try_from(index).ok()?;
                let target = if index == slot { candidate } else { selected };
                Some((
                    *self.source_items.get(&index)?,
                    *self.source_items.get(&target)?,
                ))
            })
            .collect::<Option<HashMap<_, _>>>();
        effective.is_some_and(|selections| !self.rules.rejects(&selections))
    }
}
