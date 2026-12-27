//! In-memory candidates scoped to one host-managed session.
//!
//! Proposals never update a source registry or change an active pin. The host
//! owns session isolation and supplies held-out aggregate evidence separately.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use crate::behavioral_diff::{BehavioralDiff, UntrustedText, Version, overlay_diff};
use crate::overlay::{Overlay, OverlayError};

mod build;
mod identity;
pub mod ops;
pub mod render;
pub mod session;
mod source_change;
mod validation;
pub use build::CheckedPackage;
pub use identity::SessionKey;
pub use source_change::SourceChange;
pub use validation::{Knob, harness_knobs};

const MAX_NAMES: usize = 16;
/// Tool proposals choose their own names, so they leave the other names to overlays and patches.
const MAX_TOOL_NAMES: usize = 12;
const MAX_PER_NAME: usize = 32;
const MAX_REFUSED: usize = 64;
const MAX_RATIONALE_BYTES: usize = 1024;

/// How many held-out verdicts a session may read unless its host sets another number.
pub const DEFAULT_VERDICT_READS: usize = 8;

/// A lookup key derived from the session key and the candidate's content, exposed to
/// Ratio as an ordinary positive `Int` below 2^53.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CandidateId(pub u64);

/// Numeric evidence from the host's held-out suite, for the host and its reviewers. No
/// individual cases are stored, and a program reads only a [`Verdict`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HeldOutAggregates {
    pub cases: u64,
    pub passing: u64,
    /// How many of the same cases the base passes.
    pub baseline_passing: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateStatus {
    Pending,
    Evaluated(HeldOutAggregates),
}

/// What the session tells a program about a candidate: one bit of held-out evidence.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Pending,
    /// Evaluated. `improved` is whether it passes more held-out cases than the base.
    Evaluated {
        improved: bool,
    },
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
    /// The session has refused as many proposals as it may.
    RefusalLimit,
    /// The session has read as many held-out verdicts as its host allows.
    VerdictLimit,
    /// The registry no longer holds the base that the patch was checked against.
    StaleBase,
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
    source_hash: Option<[u8; 32]>,
    base_source_hash: Option<[u8; 32]>,
}

impl Candidate {
    /// The same hash of the base; `None` for a new tool, which has no base.
    #[must_use]
    pub fn base_source_hash(&self) -> Option<[u8; 32]> {
        self.base_source_hash
    }

    /// `sha256` over the whole parsed source of the proposed version, dependencies included
    /// ([`crate::ir::Program::source_hash`]). An acceptance at the capability gate binds it.
    #[must_use]
    pub fn source_hash(&self) -> Option<[u8; 32]> {
        self.source_hash
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub fn change(&self) -> &Change {
        &self.change
    }

    /// The closure hash of the package the change applies to. A new tool has none.
    #[must_use]
    pub fn base_closure_hash(&self) -> Option<[u8; 32]> {
        match &self.change {
            Change::Overlay(overlay) => Some(overlay.pin().closure_hash),
            Change::Patch {
                base_closure_hash, ..
            } => Some(*base_closure_hash),
            Change::Tool { .. } => None,
        }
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
    /// Whether the program has read the verdict. Reading it again tells it nothing new.
    verdict_read: bool,
}

/// A target name in use.
struct Target {
    proposals: usize,
    /// Whether a tool proposal introduced the name.
    tool: bool,
}

pub struct CandidateStore {
    key: SessionKey,
    candidates: BTreeMap<CandidateId, Stored>,
    targets: BTreeMap<String, Target>,
    /// Refused proposals, and those still being checked.
    refused: usize,
    verdict_limit: usize,
    verdicts_read: usize,
}

impl CandidateStore {
    /// An empty store whose candidate IDs are derived under `key`. It allows
    /// [`DEFAULT_VERDICT_READS`] held-out verdicts to be read.
    #[must_use]
    pub fn new(key: SessionKey) -> Self {
        Self {
            key,
            candidates: BTreeMap::new(),
            targets: BTreeMap::new(),
            refused: 0,
            verdict_limit: DEFAULT_VERDICT_READS,
            verdicts_read: 0,
        }
    }

    /// Set how many held-out verdicts the program may read. Zero allows none.
    ///
    /// A resumed session starts with a new store, so pass what the interrupted one had left:
    /// its limit less [`CandidateStore::verdicts_read`].
    #[must_use]
    pub fn with_verdict_reads(mut self, limit: usize) -> Self {
        self.verdict_limit = limit;
        self
    }

    /// How many candidates' held-out verdicts the program has read.
    #[must_use]
    pub fn verdicts_read(&self) -> usize {
        self.verdicts_read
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
    /// Returns `RefusalLimit` if the session has refused too many proposals,
    /// `InvalidTarget` if the base package is missing, `NameLimit` or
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
        self.begin()?;
        self.admit(overlay_target(base)?, false)?;
        self.accept(check_overlay(base, document, rationale)?)
    }

    /// The host's record of a candidate, with its exact counts. Do not pass it to the
    /// program, which reads verdicts with [`CandidateStore::read_verdict`].
    #[must_use]
    pub fn candidate_status(&self, id: CandidateId) -> Option<CandidateStatus> {
        self.candidates.get(&id).map(|stored| stored.status)
    }

    #[must_use]
    pub fn review(&self, id: CandidateId) -> Option<&Candidate> {
        self.candidates.get(&id).map(|stored| &stored.candidate)
    }

    /// The verdict a program may see. The first read of each candidate's verdict counts
    /// against the session's limit; a pending answer and a repeated read do not.
    ///
    /// # Errors
    ///
    /// Returns `UnknownCandidate` for an unknown ID and `VerdictLimit` if the limit is
    /// reached.
    pub fn read_verdict(&mut self, id: CandidateId) -> Result<Verdict, CandidateError> {
        let stored = self
            .candidates
            .get_mut(&id)
            .ok_or(CandidateError::UnknownCandidate)?;
        let CandidateStatus::Evaluated(totals) = stored.status else {
            return Ok(Verdict::Pending);
        };
        if !stored.verdict_read {
            if self.verdicts_read >= self.verdict_limit {
                return Err(CandidateError::VerdictLimit);
            }
            stored.verdict_read = true;
            self.verdicts_read += 1;
        }
        Ok(Verdict::Evaluated {
            improved: totals.passing > totals.baseline_passing,
        })
    }

    /// Host-only result publication. A result can be attached only once.
    ///
    /// # Errors
    ///
    /// Returns `InvalidEvidence` if the total is zero or exceeds `i64::MAX`, or if
    /// either passing count exceeds the total. Returns `UnknownCandidate` for an unknown ID and
    /// `AlreadyEvaluated` if the candidate already has evidence.
    pub fn record_held_out(
        &mut self,
        id: CandidateId,
        aggregates: HeldOutAggregates,
    ) -> Result<(), CandidateError> {
        if aggregates.cases == 0
            || aggregates.passing > aggregates.cases
            || aggregates.baseline_passing > aggregates.cases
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

    /// Start a proposal. It counts as refused until [`CandidateStore::accept`] stores it, so
    /// the limit also bounds checks that run at the same time and checks that never finish.
    fn begin(&mut self) -> Result<(), CandidateError> {
        if self.refused >= MAX_REFUSED {
            return Err(CandidateError::RefusalLimit);
        }
        self.refused += 1;
        Ok(())
    }

    /// Whether the session has room for another proposal for `name`.
    fn admit(&self, name: &str, tool: bool) -> Result<(), CandidateError> {
        if let Some(target) = self.targets.get(name) {
            return if target.proposals < MAX_PER_NAME {
                Ok(())
            } else {
                Err(CandidateError::ProposalLimit)
            };
        }
        let tools = self.targets.values().filter(|target| target.tool).count();
        if self.targets.len() >= MAX_NAMES || (tool && tools >= MAX_TOOL_NAMES) {
            return Err(CandidateError::NameLimit);
        }
        Ok(())
    }

    /// Finish a proposal that [`CandidateStore::begin`] started: store the checked candidate
    /// under the ID its content determines. Admission is decided again, because other
    /// proposals may have been stored during the check. An identical proposal keeps the
    /// stored candidate and its evidence, and still counts against the limit.
    fn accept(&mut self, candidate: Candidate) -> Result<CandidateId, CandidateError> {
        let tool = matches!(candidate.change, Change::Tool { .. });
        self.admit(&candidate.name, tool)?;
        let target = candidate.name.clone();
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
                    verdict_read: false,
                });
            }
        }
        self.targets
            .entry(target)
            .or_insert(Target { proposals: 0, tool })
            .proposals += 1;
        self.refused = self.refused.saturating_sub(1);
        Ok(id)
    }
}

/// The package name an overlay on `base` counts towards.
fn overlay_target(base: Version<'_>) -> Result<&str, CandidateError> {
    base.program
        .packages
        .get(base.package)
        .map(|package| package.name.as_str())
        .ok_or(CandidateError::InvalidTarget)
}

fn check_overlay(
    base: Version<'_>,
    document: &str,
    rationale: Rationale,
) -> Result<Candidate, CandidateError> {
    let name = overlay_target(base)?.to_owned();
    let overlay = Overlay::load(base.program, document).map_err(CandidateError::Overlay)?;
    let diff = overlay_diff(base, &overlay).ok_or(CandidateError::InvalidComparison)?;
    Ok(Candidate {
        name,
        change: Change::Overlay(overlay),
        rationale,
        diff,
        source_hash: base.program.source_hash(),
        base_source_hash: base.program.source_hash(),
    })
}
