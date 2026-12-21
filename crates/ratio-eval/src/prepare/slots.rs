//! Validates the user's slot selections against signatures in the prepared closure.

use super::items::PItemKind;
use super::program::Prepared;

/// Why a requested delegation slot selection was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotSelectionError {
    UnknownSlot,
    UnknownHarness,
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
        if !incumbent.zip(replacement).is_some_and(|(a, b)| {
            (b.public || candidate == default) && a.params == b.params && a.returns == b.returns
        }) {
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
