//! Review data for a checked harness change.
//!
//! The six groups always appear in display order. The report describes static IR and
//! check-summary changes. Clients should render every `UntrustedText` literally.
//! The protected-regions group is diagnostic data. Promotion still applies its own
//! policy checks before storing or running an approved version.

use std::collections::BTreeSet;

use ratio_check::HarnessCheck;
use ratio_ir::Program;
use ratio_ir::canon::{ItemFragments, behavior_snapshot};

/// The checked IR and report for the same package version.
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
        Self { untrusted: true, text }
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
pub struct BehavioralDiff(pub [Group; 6]);

impl BehavioralDiff {
    /// Whether there are any detected changes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|group| group.removed.is_empty() && group.added.is_empty())
    }

    /// Whether an invariant or obligation guarantee differs between versions.
    #[must_use]
    pub fn protected_regions_touched(&self) -> bool {
        let regions = &self.0[5];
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
    Some(BehavioralDiff([
        fragments(GroupKind::InstructionText, &old.instructions, &new.instructions),
        difference(GroupKind::Effects, &effects(&old.effects, before.summary), &effects(&new.effects, after.summary)),
        difference(GroupKind::Tools, &tools(&old.tools, before.summary), &tools(&new.tools, after.summary)),
        fragments(GroupKind::Prompts, &old.prompts, &new.prompts),
        fragments(GroupKind::Budgets, &old.budgets, &new.budgets),
        difference(GroupKind::ProtectedRegions, &protected(&old_package.guarantees), &protected(&new_package.guarantees)),
    ]))
}

/// Where a validated overlay value is visible in a harness review.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayTarget {
    Instruction,
    Prompt,
    Budget,
}

/// A validated overlay's effective change, with values rendered as canonical data.
/// The caller supplies the pinned default or prior effective value as `before`.
pub struct OverlayChange<'a> {
    pub name: &'a str,
    pub target: OverlayTarget,
    pub before: &'a str,
    pub after: &'a str,
}

/// Compare a checked version with its validated overlay. This leaves the IR and checker
/// summary intact. An explicitly admitted instruction-position change also appears in prompts.
#[must_use]
pub fn overlay_diff(base: Version<'_>, changes: &[OverlayChange<'_>]) -> Option<BehavioralDiff> {
    if !base.summary.clean || base.program.packages.get(base.package).is_none() {
        return None;
    }
    let mut diff = BehavioralDiff([
        empty(GroupKind::InstructionText), empty(GroupKind::Effects), empty(GroupKind::Tools),
        empty(GroupKind::Prompts), empty(GroupKind::Budgets), empty(GroupKind::ProtectedRegions),
    ]);
    let mut changes: Vec<_> = changes
        .iter()
        .filter(|change| change.before != change.after)
        .collect();
    changes.sort_by_key(|change| change.name);
    for change in changes {
        let groups: &[usize] = match change.target {
            OverlayTarget::Instruction => &[0, 3],
            OverlayTarget::Prompt => &[3],
            OverlayTarget::Budget => &[4],
        };
        for &index in groups {
            diff.0[index].removed.push(UntrustedText::new(format!("{} = {}", change.name, change.before)));
            diff.0[index].added.push(UntrustedText::new(format!("{} = {}", change.name, change.after)));
        }
    }
    Some(diff)
}

fn empty(kind: GroupKind) -> Group {
    Group { kind, removed: Vec::new(), added: Vec::new() }
}

fn difference(kind: GroupKind, old: &BTreeSet<String>, new: &BTreeSet<String>) -> Group {
    Group {
        kind,
        removed: old.difference(new).cloned().map(UntrustedText::new).collect(),
        added: new.difference(old).cloned().map(UntrustedText::new).collect(),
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
        .map(|((path, name), values)| UntrustedText::new(format!("{path}::{name}: {}", values.join("\n"))))
        .collect()
}

fn effects(ir: &BTreeSet<String>, summary: &HarnessCheck) -> BTreeSet<String> {
    ir.iter().cloned().chain(summary.effects.names().into_iter().map(str::to_owned)).collect()
}

fn tools(ir: &BTreeSet<String>, summary: &HarnessCheck) -> BTreeSet<String> {
    ir.iter().chain(&summary.tools).cloned()
        .chain(summary.harnesses.iter().filter_map(|harness| harness.tool.clone()))
        .collect()
}

fn protected(guarantees: &[String]) -> BTreeSet<String> {
    guarantees.iter()
        .filter(|text| text.starts_with("invariant ") || text.starts_with("obligation "))
        .cloned()
        .collect()
}
