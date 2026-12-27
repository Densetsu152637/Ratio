//! Checked packages, and the build of an approved patch from what its reviewer saw.

use crate::behavioral_diff::Version;
use crate::checker::HarnessCheck;
use crate::interp::trusted_patch;
use crate::ir::Program;
use crate::{Loaded, Loader, QualifiedName, Registry};

use super::{Candidate, CandidateError, Change};

/// A checked and lowered package with its check summary.
pub struct CheckedPackage {
    program: Program,
    package: usize,
    summary: HarnessCheck,
    name: String,
    closure_hash: [u8; 32],
}

impl CheckedPackage {
    pub(super) fn check(loaded: &Loaded) -> Option<Self> {
        let name = loaded.module(loaded.entry?)?.package.to_string();
        let mut checked = crate::check(loaded);
        let summary = checked.harness_check(loaded);
        let program = crate::lower(loaded, &checked).ok()?;
        let package = program
            .packages
            .iter()
            .position(|package| package.name == name)?;
        let closure_hash = program.packages.get(package)?.closure_hash;
        Some(Self {
            program,
            package,
            summary,
            name,
            closure_hash,
        })
    }

    pub(super) fn source_hash(&self) -> Option<[u8; 32]> {
        self.program.source_hash()
    }

    /// The package's qualified name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The hash that pins this package and everything it imports.
    #[must_use]
    pub fn closure_hash(&self) -> [u8; 32] {
        self.closure_hash
    }

    /// The package as evaluation and comparison take it.
    #[must_use]
    pub fn version(&self) -> Version<'_> {
        Version {
            program: &self.program,
            package: self.package,
            summary: &self.summary,
        }
    }
}

impl Candidate {
    /// Build the package a patch proposes, from its stored source on the base it pins.
    ///
    /// Evaluate and promote only this build. Applying the proposal's operations again, or
    /// using a newer base, could give a package that nobody reviewed. The registries must be
    /// snapshots that do not change during the call.
    ///
    /// # Errors
    ///
    /// Returns `InvalidTarget` if the candidate is not a patch, `StaleBase` if the registry
    /// does not hold the exact base the patch was checked against, and `InvalidComparison`
    /// if the package no longer passes its checks.
    pub fn build_patch(
        &self,
        registry: &dyn Registry,
        builtin: &dyn Registry,
    ) -> Result<CheckedPackage, CandidateError> {
        let Change::Patch {
            source,
            base_closure_hash,
            ..
        } = &self.change
        else {
            return Err(CandidateError::InvalidTarget);
        };
        let name = QualifiedName::parse(&self.name).map_err(|_| CandidateError::InvalidTarget)?;
        let base = Loader::new(registry, builtin).load(&name);
        let pinned = CheckedPackage::check(&base)
            .is_some_and(|package| package.closure_hash == *base_closure_hash);
        let entry = base
            .entry
            .and_then(|entry| base.module(entry))
            .filter(|_| pinned)
            .ok_or(CandidateError::StaleBase)?;
        let patched = trusted_patch::load_patched(registry, builtin, &name, entry, source);
        CheckedPackage::check(&patched)
            .filter(|package| package.summary.clean)
            .ok_or(CandidateError::InvalidComparison)
    }
}
