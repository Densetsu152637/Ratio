//! Review data for a checked harness change.
//!
//! The six groups always appear in display order. The report describes static IR and
//! check-summary changes. Clients should render every `UntrustedText` literally.
//! The groups do not show every change; [`BehavioralDiff::uncovered`] lists the parts that
//! changed and that no group shows.
//! The protected-regions group is diagnostic data. Promotion still applies its own
//! policy checks before storing or running an approved version.

use std::collections::{BTreeMap, BTreeSet};

use ratio_check::HarnessCheck;
use ratio_ir::Program;
use ratio_ir::canon::{ItemFragments, behavior_snapshot};

mod overlay;
mod uncovered;
pub use overlay::{TuningChange, overlay_diff};
pub use uncovered::{Uncovered, UncoveredPart};

/// The checked IR and report for the same package version.
#[derive(Clone, Copy)]
pub struct Version<'a> {
    pub program: &'a Program,
    pub package: usize,
    pub summary: &'a HarnessCheck,
}

/// Fixed display order for a harness review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupKind {
    InstructionText,
    Effects,
    Tools,
    Prompts,
    Budgets,
    ProtectedRegions,
}

impl GroupKind {
    /// Whether clients should draw immediate attention to changes in this group.
    #[must_use]
    pub const fn flagged(self) -> bool {
        matches!(self, Self::InstructionText | Self::ProtectedRegions)
    }
}

/// Candidate-controlled text. Clients display it as literal text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UntrustedText {
    pub untrusted: bool,
    pub text: String,
}

impl UntrustedText {
    fn new(text: String) -> Self {
        Self {
            untrusted: true,
            text,
        }
    }
}

/// Values removed and added in one review group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub kind: GroupKind,
    pub removed: Vec<UntrustedText>,
    pub added: Vec<UntrustedText>,
}

/// Display groups, including empty groups, in review order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BehavioralDiff {
    pub groups: [Group; 6],
    pub tuning: Vec<TuningChange>,
    /// The changed parts that neither the groups nor `tuning` show. A change is safe to judge
    /// from this diff only when this is empty.
    pub uncovered: Vec<Uncovered>,
    /// The modules that lose `dialect: lite`. No acceptance lifts this.
    pub lite_removed: Vec<UntrustedText>,
}

impl BehavioralDiff {
    /// Whether there are any detected changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tuning.is_empty()
            && self.uncovered.is_empty()
            && self.lite_removed.is_empty()
            && self
                .groups
                .iter()
                .all(|group| group.removed.is_empty() && group.added.is_empty())
    }

    /// Whether instruction text differs between versions, so that a client warns about it.
    #[must_use]
    pub fn instruction_text_changed(&self) -> bool {
        let instructions = &self.groups[0];
        !instructions.removed.is_empty() || !instructions.added.is_empty()
    }

    /// Whether an invariant or obligation guarantee differs between versions.
    #[must_use]
    pub fn protected_regions_touched(&self) -> bool {
        let regions = &self.groups[5];
        !regions.removed.is_empty() || !regions.added.is_empty()
    }
}

/// Compare two checked versions. Returns `None` when either version is unchecked, its
/// package is absent, or its IR cannot be inspected within the traversal bound.
#[must_use]
pub fn behavioral_diff(before: Version<'_>, after: Version<'_>) -> Option<BehavioralDiff> {
    if !before.summary.clean || !after.summary.clean {
        return None;
    }
    let old_package = before.program.packages.get(before.package)?;
    let new_package = after.program.packages.get(after.package)?;
    if old_package.name != new_package.name {
        return None;
    }
    let old = behavior_snapshot(before.program, before.package)?;
    let new = behavior_snapshot(after.program, after.package)?;
    let uncovered = uncovered::compare(before, after, &old, &new)?;
    Some(BehavioralDiff {
        groups: [
            fragments(
                GroupKind::InstructionText,
                &old.instructions,
                &new.instructions,
            ),
            difference(
                GroupKind::Effects,
                &effects(&old.effects, before.summary),
                &effects(&new.effects, after.summary),
            ),
            difference(
                GroupKind::Tools,
                &tools(&old.tools, before.summary),
                &tools(&new.tools, after.summary),
            ),
            fragments(GroupKind::Prompts, &old.prompts, &new.prompts),
            fragments(GroupKind::Budgets, &old.budgets, &new.budgets),
            difference(
                GroupKind::ProtectedRegions,
                &protected(&old_package.guarantees),
                &protected(&new_package.guarantees),
            ),
        ],
        tuning: Vec::new(),
        uncovered,
        lite_removed: uncovered::lite_removed(before, after),
    })
}

fn empty(kind: GroupKind) -> Group {
    Group {
        kind,
        removed: Vec::new(),
        added: Vec::new(),
    }
}

fn difference(kind: GroupKind, old: &BTreeSet<String>, new: &BTreeSet<String>) -> Group {
    Group {
        kind,
        removed: old
            .difference(new)
            .cloned()
            .map(UntrustedText::new)
            .collect(),
        added: new
            .difference(old)
            .cloned()
            .map(UntrustedText::new)
            .collect(),
    }
}

fn fragments(kind: GroupKind, old: &ItemFragments, new: &ItemFragments) -> Group {
    Group {
        kind,
        removed: changed_fragments(old, new),
        added: changed_fragments(new, old),
    }
}

fn changed_fragments(from: &ItemFragments, to: &ItemFragments) -> Vec<UntrustedText> {
    from.iter()
        .filter(|(key, values)| to.get(*key) != Some(*values))
        .map(|((path, name), values)| {
            UntrustedText::new(format!("{path}::{name}: {}", values.join("\n")))
        })
        .collect()
}

fn effects(ir: &BTreeSet<String>, summary: &HarnessCheck) -> BTreeSet<String> {
    ir.iter()
        .cloned()
        .chain(summary.effects.names().into_iter().map(str::to_owned))
        .collect()
}

fn tools(ir: &BTreeSet<String>, summary: &HarnessCheck) -> BTreeSet<String> {
    ir.iter()
        .chain(&summary.tools)
        .cloned()
        .chain(
            summary
                .harnesses
                .iter()
                .filter_map(|harness| harness.tool.clone()),
        )
        .collect()
}

fn protected(guarantees: &[String]) -> BTreeSet<String> {
    guarantees
        .iter()
        .filter(|text| text.starts_with("invariant ") || text.starts_with("obligation "))
        .cloned()
        .collect()
}
