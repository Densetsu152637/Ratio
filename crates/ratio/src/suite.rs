//! The user-pinned evaluation lab used to review a checked harness candidate.
//!
//! The host installs an immutable `LabConfig` outside the candidate and supplies only an
//! aggregate `ProposerView` to a proposer. `Evidence`, tapes and `UserView` are for the
//! trusted reviewer. This module evaluates candidates without publishing or promoting them.

use crate::behavioral_diff::{BehavioralDiff, GroupKind, UntrustedText, Version};
use crate::frame::Scope;
use crate::overlay::{Overlay, Pin};
use crate::{CancelToken, Limits, ScriptedHost};

mod canary;
mod grader;
mod host_binding;
mod legacy;
mod operation;
mod projection;
mod promotion;
mod replay;
mod runner;
#[cfg(test)]
mod tests;

pub use canary::{
    CanaryEvidence, CanaryFailure, CanaryFixtureOutcome, CanaryRequirements, check_canary,
};
pub use grader::{DeterministicGrader, JudgePrompt};
pub use host_binding::{EvaluationLab, HostLabServices, JudgeRequest, LabCandidate};
pub use legacy::*;
pub use operation::EvaluationBinding;
pub use projection::{
    CaseEvidence, CaseVisibility, PassRate, ProposerView, UserView, VariantAggregate,
    VariantEvidence,
};
pub use promotion::PromotionRefusal;
pub use replay::{ReplayArm, ReplayError, ReplayInputs, ReplayPair, replay_pair};
pub use runner::{
    CanaryFixtureFailure, RunMeasurement, evaluate, evaluate_cancellable, run_canary_fixture,
};

/// The digests of the selected suite definition, held-out split and canary definition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SuiteHashes {
    pub suite: [u8; 32],
    pub split: [u8; 32],
    pub canary: [u8; 32],
}

/// Input and reply conventions for the entry named by the suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputKind {
    None,
    Text,
    Turn,
    Task,
}

/// A package-relative entry fixed by the trusted suite configuration.
pub struct LabEntry {
    pub path: String,
    pub name: String,
    pub input: InputKind,
}

/// One case installed by the trusted suite loader.
pub struct LabCase {
    pub id: String,
    pub text: String,
    pub visibility: CaseVisibility,
    pub grader: Option<DeterministicGrader>,
    /// Named JSON fixtures sealed alongside the case. The `model` fixture uses the eval suite format.
    pub fixtures: Vec<(String, String)>,
}

/// Judge selected in the suite definition, independently of the candidate.
pub struct JudgeConfig {
    pub model: String,
    pub instructions: String,
}

/// Inputs supplied by the trusted operator when loading the pinned suite.
///
/// The loader verifies the suite, its split and its canary definition against `hashes`
/// before constructing this value. Held-out storage and decryption stay with the loader.
pub struct LabSpec {
    pub name: String,
    pub package: String,
    pub hashes: SuiteHashes,
    /// Exact opaque fixture identities required by the pinned host-owned canary.
    pub canary_requirements: CanaryRequirements,
    pub entry: LabEntry,
    pub cases: Vec<LabCase>,
    pub scope: Scope,
    pub limits: Limits,
    pub judge: Option<JudgeConfig>,
    pub redaction_key: [u8; 32],
}

/// Configuration retained privately by the evaluation host. No candidate-facing API changes it.
pub struct LabConfig(LabSpec);

pub(super) fn effective_scope(mut scope: Scope) -> Scope {
    scope.attended = false;
    scope.memory_writes = false;
    scope.sees = scope
        .sees
        .meet(crate::frame::Sees::NONE.with(crate::frame::SeesItem::Secrets));
    scope.commitments = ratio_eval::commitments::CommitmentCaps::default();
    scope
}

impl LabConfig {
    /// Freeze the pinned suite. Case order is stable by case ID.
    ///
    /// # Errors
    ///
    /// Rejects empty or ambiguous suite definitions, missing held-out cases, invalid canary
    /// requirements and unkeyed tapes.
    pub fn new(mut spec: LabSpec) -> Result<Self, LabError> {
        if spec.name.trim().is_empty()
            || spec.package.is_empty()
            || spec.entry.path.is_empty()
            || spec.entry.name.is_empty()
            || spec.redaction_key == [0; 32]
            || spec.hashes.canary == [0; 32]
            || spec.canary_requirements.required_fixtures.is_empty()
            || spec
                .canary_requirements
                .required_fixtures
                .iter()
                .any(|id| id.trim().is_empty())
            || !spec
                .cases
                .iter()
                .any(|case| case.visibility == CaseVisibility::HeldOut)
            || spec
                .judge
                .as_ref()
                .is_some_and(|judge| judge.model.trim().is_empty())
        {
            return Err(LabError::Config);
        }
        spec.canary_requirements.required_fixtures.sort();
        if spec
            .canary_requirements
            .required_fixtures
            .windows(2)
            .any(|pair| pair[0] == pair[1])
        {
            return Err(LabError::Config);
        }
        spec.cases.sort_by(|a, b| a.id.cmp(&b.id));
        if spec.cases.iter().any(|case| case.id.is_empty())
            || spec.cases.windows(2).any(|pair| pair[0].id == pair[1].id)
        {
            return Err(LabError::Config);
        }
        spec.scope = effective_scope(spec.scope);
        Ok(Self(spec))
    }
}

/// A validated S2 overlay and the exact identity the trusted operator approved for this lab.
/// Approval here authorizes only the throwaway evaluation.
#[derive(Clone, Copy)]
pub struct LabOverlay<'a> {
    pub overlay: &'a Overlay,
    pub lab_pin: Pin,
}

/// A proposal's literal-text prediction and the change it claims for held-out pass rate.
#[derive(Clone)]
pub struct Prediction {
    pub description: String,
    pub pass_rate_delta: f64,
}

/// The checked versions the lab will compare and an optional evaluation-only overlay.
pub struct LabVersions<'a> {
    pub baseline: Version<'a>,
    pub candidate: Version<'a>,
    pub overlay: Option<LabOverlay<'a>>,
    pub prediction: Option<Prediction>,
}

/// Which version of a paired case a fresh run exercises.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Baseline,
    Candidate,
}

/// Facts supplied to a trusted scripted-fixture adapter for an isolated run.
pub struct LabRun<'a> {
    pub side: Side,
    pub case: &'a LabCase,
    pub seed: [u8; 32],
}

/// The checked candidate and trusted requirements for the pinned canary to run against it.
pub struct CanaryRun<'a> {
    /// The digest selected by the trusted suite loader.
    pub pinned_canary: [u8; 32],
    /// Opaque fixture identities authenticated by the trusted suite loader.
    pub required_fixtures: &'a [String],
    pub candidate: &'a Version<'a>,
    pub overlay: Option<LabOverlay<'a>>,
    /// The evaluation's cancellation. A long canary stops and returns `None` when it is set.
    pub cancel: CancelToken,
}

/// Operator-supplied adapters. No implementation belongs to the candidate or the proposer.
pub trait LabServices {
    /// Configure one freshly created scripted host. Keep fixture data inside the lab.
    ///
    /// # Errors
    ///
    /// Refuses a case for which its pinned fixtures cannot be loaded.
    fn configure(&self, _run: LabRun<'_>, _host: &ScriptedHost) -> Result<(), LabError> {
        Ok(())
    }

    /// Grade a case without a deterministic grader, using separate instruction and data sections.
    fn judge(&self, _prompt: JudgePrompt<'_>) -> Option<bool> {
        None
    }

    /// Execute the required pinned canary in a trusted runner and return assessed results.
    /// Missing or failed evidence blocks the capability gate.
    fn canary(&self, run: CanaryRun<'_>) -> Option<CanaryEvidence>;
}

/// Setup failures are closed names. Case text and adapter errors never escape through them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LabError {
    Config,
    Version,
    Overlay,
    Entry,
    Fixture,
    Start,
    Tape,
    /// The host cancelled the evaluation.
    Cancelled,
}

impl std::fmt::Display for LabError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Config => "invalid evaluation suite configuration",
            Self::Version => "the lab needs comparable checked versions",
            Self::Overlay => "the lab overlay is not approved for this version",
            Self::Entry => "the pinned suite entry or its arguments do not fit",
            Self::Fixture => "an isolated fixture could not be configured",
            Self::Start => "an isolated evaluation could not start",
            Self::Tape => "the lab tape could not be used",
            Self::Cancelled => "the evaluation was cancelled",
        })
    }
}

impl std::error::Error for LabError {}

/// A reviewed prediction and the measured held-out pass-rate change.
pub struct PredictionOutcome {
    pub description: UntrustedText,
    pub predicted_pass_rate_delta: f64,
    pub observed_pass_rate_delta: Option<f64>,
}

/// The baseline and candidate that a host or owner read: their pins and the `sha256` of their
/// whole parsed source ([`crate::ir::Program::source_hash`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reviewed {
    pub pins: (Pin, Pin),
    pub sources: ([u8; 32], [u8; 32]),
}

/// Trusted review data. Use `Self::proposer_view` for a proposer response.
pub struct Evidence {
    hashes: SuiteHashes,
    baseline: Pin,
    candidate: Pin,
    baseline_source: [u8; 32],
    candidate_source: [u8; 32],
    review: UserView,
    diff: BehavioralDiff,
    prediction: Option<PredictionOutcome>,
    canary: Result<(), CanaryFailure>,
}

impl Evidence {
    #[must_use]
    pub fn hashes(&self) -> SuiteHashes {
        self.hashes
    }

    /// What an acceptance at the capability gate is bound to.
    #[must_use]
    pub fn reviewed(&self) -> Reviewed {
        Reviewed {
            pins: self.pins(),
            sources: (self.baseline_source, self.candidate_source),
        }
    }

    /// The identities of the baseline and candidate actually evaluated, in that order.
    #[must_use]
    pub fn pins(&self) -> (Pin, Pin) {
        (self.baseline, self.candidate)
    }

    #[must_use]
    pub fn user_view(&self) -> &UserView {
        &self.review
    }

    #[must_use]
    pub fn proposer_view(&self) -> ProposerView {
        self.review.proposer_view()
    }

    #[must_use]
    pub fn behavioral_diff(&self) -> &BehavioralDiff {
        &self.diff
    }

    #[must_use]
    pub fn prediction(&self) -> Option<&PredictionOutcome> {
        self.prediction.as_ref()
    }

    /// Returns whether the recorded canary checks passed.
    ///
    /// # Errors
    ///
    /// Returns a reference to the first recorded failure when evidence or fixture outcomes are
    /// missing, canary evidence or TLS validation is disabled, a fixture is duplicated or
    /// unexpected, a fixture fails, or capabilities expand.
    pub fn canary(&self) -> Result<(), &CanaryFailure> {
        self.canary.as_ref().copied()
    }

    /// Capability gate only. User approval and independent re-evaluation are separate.
    #[must_use]
    pub fn passes_capability_gate(&self) -> bool {
        self.capability_gate().is_ok()
    }

    /// The same gate with its reason. A promotion step calls this and refuses the candidate
    /// on any error.
    ///
    /// # Errors
    ///
    /// A missing or failed canary, a touched protected region, an added tool or effect, or a
    /// change that the behavioral diff does not cover. The last one,
    /// [`PromotionRefusal::Uncovered`], asks for a decision:
    /// [`capability_gate_accepting`](Self::capability_gate_accepting) takes it.
    pub fn capability_gate(&self) -> Result<(), PromotionRefusal> {
        if let Err(failure) = &self.canary {
            return Err(PromotionRefusal::Canary(failure.clone()));
        }
        if self.diff.protected_regions_touched() {
            return Err(PromotionRefusal::ProtectedRegions);
        }
        if self.diff.groups.iter().any(|group| {
            matches!(group.kind, GroupKind::Effects | GroupKind::Tools) && !group.added.is_empty()
        }) {
            return Err(PromotionRefusal::NewCapability);
        }
        // Before the uncovered list, which an acceptance can lift: this it cannot.
        if !self.diff.lite_removed.is_empty() {
            return Err(PromotionRefusal::LiteDialectRemoved(
                self.diff.lite_removed.clone(),
            ));
        }
        if !self.diff.uncovered.is_empty() {
            return Err(PromotionRefusal::Uncovered(self.diff.uncovered.clone()));
        }
        Ok(())
    }

    /// The gate after the host or its owner read the source of the parts that
    /// [`PromotionRefusal::Uncovered`] names and accepted them. `reviewed` is the baseline and
    /// candidate they read, as [`pins`](Self::pins) gives them; a decision holds for that
    /// change on that base only. Call it only for a decision that was really taken, never for
    /// the proposer's own. It waives no other refusal.
    ///
    /// # Errors
    ///
    /// As [`capability_gate`](Self::capability_gate); an uncovered change stays refused when
    /// `reviewed` is not the pair that was evaluated.
    pub fn capability_gate_accepting(&self, reviewed: Reviewed) -> Result<(), PromotionRefusal> {
        match self.capability_gate() {
            Err(PromotionRefusal::Uncovered(_)) if reviewed == self.reviewed() => Ok(()),
            result => result,
        }
    }
}
