//! In-memory candidates scoped to one host-managed session.
//!
//! Proposals never update a source registry or change an active pin. The host
//! owns session isolation and supplies held-out aggregate evidence separately.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use crate::behavioral_diff::{BehavioralDiff, UntrustedText, Version, overlay_diff};
use crate::overlay::{Overlay, OverlayError};

mod identity;
pub mod ops;
pub mod render;
pub mod session;
mod source_change;
mod validation;
pub use identity::SessionKey;
pub use source_change::SourceChange;
pub use validation::{Knob, harness_knobs};

const MAX_NAMES: usize = 16;
const MAX_PER_NAME: usize = 32;
const MAX_RATIONALE_BYTES: usize = 1024;

/// A lookup key derived from the session key and the candidate's content, exposed to
/// Ratio as an ordinary positive `Int` below 2^53.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CandidateId(pub u64);

/// Numeric evidence from the host's held-out suite. No individual cases are stored.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeldOutAggregates {
    pub cases: u64,
    pub passing: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateStatus {
    Pending,
    Evaluated(HeldOutAggregates),
}

#[derive(Debug)]
pub enum CandidateError {
    InvalidRationale,
    InvalidTarget,
    InvalidTool,
    InvalidComparison,
    Overlay(OverlayError),
    Patch(crate::interp::trusted_patch::Refusal),
    NameLimit,
    ProposalLimit,
    UnknownCandidate,
    /// Another candidate in this session already has the ID this content would get.
    IdCollision,
    InvalidEvidence,
    AlreadyEvaluated,
}

/// A hypothesis and a predicted observation that the evaluator can disconfirm.
#[derive(Clone, Debug)]
pub struct Rationale {
    hypothesis: UntrustedText,
    predicted_effect: UntrustedText,
}

impl Rationale {
    /// Create a rationale from a hypothesis and predicted observation.
    ///
    /// # Errors
    ///
    /// Returns `InvalidRationale` if either string is blank after trimming or exceeds
    /// 1024 UTF-8 bytes before trimming.
    pub fn new(hypothesis: &str, predicted_effect: &str) -> Result<Self, CandidateError> {
        fn text(value: &str) -> Result<UntrustedText, CandidateError> {
            if value.trim().is_empty() || value.len() > MAX_RATIONALE_BYTES {
                return Err(CandidateError::InvalidRationale);
            }
            Ok(UntrustedText {
                untrusted: true,
                text: value.to_owned(),
            })
        }
        Ok(Self {
            hypothesis: text(hypothesis)?,
            predicted_effect: text(predicted_effect)?,
        })
    }

    #[must_use]
    pub fn hypothesis(&self) -> &UntrustedText {
        &self.hypothesis
    }

    #[must_use]
    pub fn predicted_effect(&self) -> &UntrustedText {
        &self.predicted_effect
    }
}

/// Immutable artifacts, accessible to the owning host for review and evaluation.
#[derive(Clone, Debug)]
pub enum Change {
    Overlay(Overlay),
    Tool {
        source: String,
        closure_hash: [u8; 32],
    },
    Patch {
        source: String,
        base_closure_hash: [u8; 32],
        /// The items whose canonical source differs, base against candidate.
        changes: Vec<SourceChange>,
        /// The patch check's warning that the replacement may change instructions.
        instruction_warning: Option<&'static str>,
    },
}

#[derive(Clone, Debug)]
pub struct Candidate {
    name: String,
    change: Change,
    rationale: Rationale,
    diff: BehavioralDiff,
}

impl Candidate {
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn change(&self) -> &Change {
        &self.change
    }

    #[must_use]
    pub fn rationale(&self) -> &Rationale {
        &self.rationale
    }

    #[must_use]
    pub fn diff(&self) -> &BehavioralDiff {
        &self.diff
    }
}

struct Stored {
    candidate: Candidate,
    content: [u8; 32],
    status: CandidateStatus,
}

pub struct CandidateStore {
    key: SessionKey,
    candidates: BTreeMap<CandidateId, Stored>,
    counts: BTreeMap<String, usize>,
}

impl CandidateStore {
    /// An empty store whose candidate IDs are derived under `key`.
    #[must_use]
    pub fn new(key: SessionKey) -> Self {
        Self {
            key,
            candidates: BTreeMap::new(),
            counts: BTreeMap::new(),
        }
    }

    /// How many distinct candidates the session holds.
    #[must_use]
    pub fn stored(&self) -> usize {
        self.candidates.len()
    }

    /// Store a validated overlay and its behavioral diff as a candidate.
    ///
    /// # Errors
    ///
    /// Returns `InvalidTarget` if the base package is missing, `NameLimit` or
    /// `ProposalLimit` if the session or per-name capacity is exhausted, `Overlay` if
    /// the overlay loader rejects the document, `InvalidComparison` if the overlay
    /// cannot be compared against the checked base, or `IdCollision` if a different
    /// candidate already has its ID.
    pub fn propose_overlay(
        &mut self,
        base: Version<'_>,
        document: &str,
        rationale: Rationale,
    ) -> Result<CandidateId, CandidateError> {
        let package = base
            .program
            .packages
            .get(base.package)
            .ok_or(CandidateError::InvalidTarget)?;
        let target = self.admit(&package.name)?;
        let overlay = Overlay::load(base.program, document).map_err(CandidateError::Overlay)?;
        let diff = overlay_diff(base, &overlay).ok_or(CandidateError::InvalidComparison)?;
        self.insert(
            target,
            Candidate {
                name: package.name.clone(),
                change: Change::Overlay(overlay),
                rationale,
                diff,
            },
        )
    }

    #[must_use]
    pub fn candidate_status(&self, id: CandidateId) -> Option<CandidateStatus> {
        self.candidates.get(&id).map(|stored| stored.status)
    }

    #[must_use]
    pub fn review(&self, id: CandidateId) -> Option<&Candidate> {
        self.candidates.get(&id).map(|stored| &stored.candidate)
    }

    /// Host-only result publication. A result can be attached only once.
    ///
    /// # Errors
    ///
    /// Returns `InvalidEvidence` if the total is zero or exceeds `i64::MAX`, or if
    /// passing exceeds the total. Returns `UnknownCandidate` for an unknown ID and
    /// `AlreadyEvaluated` if the candidate already has evidence.
    pub fn record_held_out(
        &mut self,
        id: CandidateId,
        aggregates: HeldOutAggregates,
    ) -> Result<(), CandidateError> {
        if aggregates.cases == 0
            || aggregates.passing > aggregates.cases
            || i64::try_from(aggregates.cases).is_err()
        {
            return Err(CandidateError::InvalidEvidence);
        }
        let stored = self
            .candidates
            .get_mut(&id)
            .ok_or(CandidateError::UnknownCandidate)?;
        if stored.status != CandidateStatus::Pending {
            return Err(CandidateError::AlreadyEvaluated);
        }
        stored.status = CandidateStatus::Evaluated(aggregates);
        Ok(())
    }

    fn admit(&self, name: &str) -> Result<String, CandidateError> {
        match self.counts.get(name) {
            Some(&count) if count >= MAX_PER_NAME => Err(CandidateError::ProposalLimit),
            None if self.counts.len() >= MAX_NAMES => Err(CandidateError::NameLimit),
            _ => Ok(name.to_owned()),
        }
    }

    /// Store a candidate under the ID its content determines. An identical proposal
    /// keeps the stored candidate and its evidence, and still counts against the limit.
    fn insert(
        &mut self,
        target: String,
        candidate: Candidate,
    ) -> Result<CandidateId, CandidateError> {
        let content = identity::content(&candidate);
        let id = self.key.candidate_id(&content);
        match self.candidates.entry(id) {
            Entry::Occupied(stored) if stored.get().content != content => {
                return Err(CandidateError::IdCollision);
            }
            Entry::Occupied(_) => {}
            Entry::Vacant(slot) => {
                slot.insert(Stored {
                    candidate,
                    content,
                    status: CandidateStatus::Pending,
                });
            }
        }
        *self.counts.entry(target).or_default() += 1;
        Ok(id)
    }
}
