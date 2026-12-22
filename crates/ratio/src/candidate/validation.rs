//! Validate and lower proposed changes before storing them for review.

use std::collections::BTreeSet;

use crate::behavioral_diff::{BehavioralDiff, Version, behavioral_diff};
use crate::checker::{HarnessCheck, tune::Range};
use crate::interp::trusted_patch::{self, Proposal};
use crate::ir::{ItemKind, Program};
use crate::names::Area;
use crate::{Loaded, Loader, MemoryRegistry, PackageId, QualifiedName, Registry, RelPath, Source};

use super::{
    Candidate, CandidateError, CandidateId, CandidateStore, Change, Rationale, source_change,
};

/// An evolvable knob from the checked package, excluding imported packages.
#[derive(Debug)]
pub struct Knob {
    pub name: String,
    pub range: Range,
}

/// List the checked package's evolvable knobs in name order.
///
/// # Errors
///
/// Returns `InvalidTarget` if the base check reports errors or the package or one of
/// its referenced modules is missing.
pub fn harness_knobs(base: Version<'_>) -> Result<Vec<Knob>, CandidateError> {
    let package = base
        .program
        .packages
        .get(base.package)
        .ok_or(CandidateError::InvalidTarget)?;
    if !base.summary.clean {
        return Err(CandidateError::InvalidTarget);
    }
    let mut knobs = Vec::new();
    for &id in &package.modules {
        let module = base
            .program
            .modules
            .get(id as usize)
            .ok_or(CandidateError::InvalidTarget)?;
        for item in module.items.iter().flatten() {
            if let ItemKind::Const {
                tune: Some(tune), ..
            } = &item.kind
                && tune.evolvable
            {
                knobs.push(Knob {
                    name: item.name.clone(),
                    range: tune.range.clone(),
                });
            }
        }
    }
    knobs.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(knobs)
}

impl CandidateStore {
    /// Check a proposed Ratio tool in an isolated authored registry.
    ///
    /// # Errors
    ///
    /// Returns `InvalidTool` if the name or source fails authored validation, the source
    /// exceeds 2 KiB, or the package cannot be checked with a closure hash and a
    /// model-runnable tool. Returns `NameLimit` or `ProposalLimit` if the session or
    /// per-name capacity is exhausted, `InvalidComparison` if the behavioral diff
    /// cannot be computed, and `IdCollision` if a different candidate already has its ID.
    pub fn propose_tool(
        &mut self,
        name: &str,
        source: &str,
        rationale: Rationale,
    ) -> Result<CandidateId, CandidateError> {
        let package_name =
            crate::authored::validate(name, source).map_err(|_| CandidateError::InvalidTool)?;
        if source.len() > 2 * 1024 {
            return Err(CandidateError::InvalidTool);
        }
        let package = PackageId::new(Source::Authored(Area::Session), package_name.clone());
        let target = self.admit(&package.to_string())?;
        let entry = RelPath::parse("main.ratio").map_err(|_| CandidateError::InvalidTool)?;
        let mut registry = MemoryRegistry::new();
        registry.set_entry(&package, entry.clone());
        registry.add_file(&package, entry, source.as_bytes().to_vec());
        let checked = crate::authored::check_authored(
            &registry,
            &crate::StdRegistry::embedded(),
            Area::Session,
            &package_name,
        );
        let hash = checked.closure_hash.ok_or(CandidateError::InvalidTool)?;
        let offered = checked.program.as_ref().is_some_and(|program| {
            program
                .modules
                .iter()
                .filter(|module| module.package == checked.name)
                .any(|module| {
                    module.items.iter().flatten().any(|item| {
                        matches!(&item.kind, ItemKind::Harness { tool: Some(_), .. })
                            && checked.offers.iter().any(|offer| {
                                offer.module == module.path
                                    && offer.name == item.name
                                    && offer.runnable_by_models.is_ok()
                            })
                    })
                })
        });
        if !offered {
            return Err(CandidateError::InvalidTool);
        }
        let diff = new_tool_review(&checked).ok_or(CandidateError::InvalidComparison)?;
        self.insert(
            target,
            Candidate {
                name: checked.name,
                change: Change::Tool {
                    source: source.to_owned(),
                    closure_hash: hash,
                },
                rationale,
                diff,
            },
        )
    }

    /// Validate a source patch using R2 against a stable, host-provided registry snapshot.
    ///
    /// # Errors
    ///
    /// Returns `NameLimit` or `ProposalLimit` if the session or per-name capacity is
    /// exhausted. Returns `Patch` if the target name is invalid or patch validation,
    /// including the canary, refuses the proposal. Returns `InvalidComparison` if a
    /// checked comparison cannot be made or the diff touches protected regions, and
    /// `IdCollision` if a different candidate already has its ID.
    pub fn propose_patch(
        &mut self,
        registry: &dyn Registry,
        builtin: &dyn Registry,
        proposal: &Proposal<'_>,
        allowed_models: &BTreeSet<String>,
        canary: impl FnOnce(&Loaded) -> bool,
        rationale: Rationale,
    ) -> Result<CandidateId, CandidateError> {
        let target = self.admit(proposal.name)?;
        let qualified = QualifiedName::parse(proposal.name)
            .map_err(|_| CandidateError::Patch(trusted_patch::Refusal::WrongBase))?;
        let mut inspected_candidate = None;
        let patch =
            trusted_patch::propose_patch(registry, builtin, proposal, allowed_models, |loaded| {
                inspected_candidate = ReviewVersion::check(loaded);
                inspected_candidate.is_some() && canary(loaded)
            })
            .map_err(CandidateError::Patch)?;
        let loaded_base = Loader::new(registry, builtin).load(&qualified);
        let changes = loaded_base
            .entry
            .and_then(|entry| loaded_base.module(entry))
            .and_then(|entry| source_change::between(&entry.ast.to_source(), &patch.source))
            .ok_or(CandidateError::InvalidComparison)?;
        let base = ReviewVersion::check(&loaded_base).ok_or(CandidateError::InvalidComparison)?;
        let candidate = inspected_candidate.ok_or(CandidateError::InvalidComparison)?;
        let package = base
            .program
            .packages
            .get(base.package)
            .ok_or(CandidateError::InvalidComparison)?;
        let diff = behavioral_diff(base.version(), candidate.version())
            .filter(|diff| !diff.protected_regions_touched())
            .ok_or(CandidateError::InvalidComparison)?;
        self.insert(
            target,
            Candidate {
                name: package.name.clone(),
                change: Change::Patch {
                    instruction_warning: patch.instruction_warning(),
                    source: patch.source,
                    base_closure_hash: package.closure_hash,
                    changes,
                },
                rationale,
                diff,
            },
        )
    }
}

/// Compare the new authored package against an empty package bearing its name.
fn new_tool_review(checked: &crate::authored::AuthoredCheck) -> Option<BehavioralDiff> {
    let program = checked.program.as_ref()?;
    let package = program
        .packages
        .iter()
        .position(|package| package.name == checked.name)?;
    let mut empty_package = program.packages.get(package)?.clone();
    empty_package.modules.clear();
    empty_package.guarantees.clear();
    let baseline = Program {
        packages: vec![empty_package],
        ..Program::default()
    };
    let no_effects = HarnessCheck {
        clean: true,
        ..HarnessCheck::default()
    };
    behavioral_diff(
        Version {
            program: &baseline,
            package: 0,
            summary: &no_effects,
        },
        Version {
            program,
            package,
            summary: &checked.summary,
        },
    )
}

struct ReviewVersion {
    program: Program,
    package: usize,
    summary: HarnessCheck,
}

impl ReviewVersion {
    fn check(loaded: &Loaded) -> Option<Self> {
        let name = loaded.module(loaded.entry?)?.package.to_string();
        let mut checked = crate::check(loaded);
        let summary = checked.harness_check(loaded);
        let program = crate::lower(loaded, &checked).ok()?;
        let package = program
            .packages
            .iter()
            .position(|package| package.name == name)?;
        Some(Self {
            program,
            package,
            summary,
        })
    }

    fn version(&self) -> Version<'_> {
        Version {
            program: &self.program,
            package: self.package,
            summary: &self.summary,
        }
    }
}
