//! Host binding for a package's pinned S5 evaluation lab.

use ratio_eval::prompt::framing::frame_data_into;
use ratio_eval::prompt::{MAX_RENDERED_BYTES, Message, Part, Rendered, Role};

use crate::behavioral_diff::Version;
use crate::{CancelToken, Labels};

use super::replay::replay_recorded;
use super::{
    CanaryEvidence, CanaryRun, Evidence, JudgePrompt, LabConfig, LabError, LabOverlay, LabServices,
    LabSpec, LabVersions, Prediction, ReplayError, ReplayPair, SuiteHashes,
};

/// A candidate for the lab's pinned baseline. Overlay pins are selected by the trusted host.
pub struct LabCandidate<'a> {
    /// The candidate package's checked program.
    pub checked: Version<'a>,
    /// An independently selected pin for the candidate's lab overlay, if any.
    pub overlay: Option<LabOverlay<'a>>,
    /// The proposer's prediction, retained as untrusted review data.
    pub prediction: Option<Prediction>,
}

/// Owns one loaded suite, its baseline, and its operator-supplied services.
///
/// Use [`super::EvaluationBinding`] to expose the bounded proposer projection to a harness.
pub struct EvaluationLab<'base, S> {
    config: LabConfig,
    baseline: Version<'base>,
    services: S,
}

impl<'base, S: LabServices> EvaluationLab<'base, S> {
    /// Load once from trusted user or environment configuration.
    ///
    /// `load_spec` verifies the source suite, split and canary against `pins` before decoding
    /// their inputs or using them to construct `LabSpec`. The host obtains these pins separately
    /// from the candidate. The lab rejects a spec reporting different pins and owns the result
    /// for its lifetime. Subsequent evaluations and replays do not call the loader again.
    ///
    /// # Errors
    ///
    /// Returns the closed loader error or [`LabError::Config`] for mismatched pins or an invalid
    /// suite. An unchecked baseline or one belonging to a different package yields
    /// [`LabError::Version`].
    pub fn load(
        pins: SuiteHashes,
        baseline: Version<'base>,
        load_spec: impl FnOnce(SuiteHashes) -> Result<LabSpec, LabError>,
        services: S,
    ) -> Result<Self, LabError> {
        let spec = load_spec(pins)?;
        if spec.hashes != pins {
            return Err(LabError::Config);
        }
        if !baseline.summary.clean
            || baseline
                .program
                .packages
                .get(baseline.package)
                .is_none_or(|package| package.name != spec.package)
        {
            return Err(LabError::Version);
        }
        Ok(Self {
            config: LabConfig::new(spec)?,
            baseline,
            services,
        })
    }

    /// Evaluate the candidate against the retained baseline and suite.
    ///
    /// # Errors
    ///
    /// Returns a closed setup error if an arm, fixture or tape cannot be used. Grading and
    /// canary outcomes are returned in the evidence.
    pub fn evaluate(&self, candidate: &LabCandidate<'_>) -> Result<Evidence, LabError> {
        self.evaluate_cancellable(candidate, &CancelToken::new())
    }

    /// [`EvaluationLab::evaluate`], stopped by `cancel`.
    ///
    /// # Errors
    ///
    /// As [`EvaluationLab::evaluate`], and [`LabError::Cancelled`] once `cancel` is set.
    pub fn evaluate_cancellable(
        &self,
        candidate: &LabCandidate<'_>,
        cancel: &CancelToken,
    ) -> Result<Evidence, LabError> {
        super::evaluate_cancellable(
            &self.config,
            LabVersions {
                baseline: Version { ..self.baseline },
                candidate: Version {
                    ..candidate.checked
                },
                overlay: candidate.overlay,
                prediction: candidate.prediction.clone(),
            },
            &self.services,
            cancel,
        )
    }

    /// Replay both recorded arms of a retained case in the lab.
    ///
    /// This reviewer-only method uses the recorded evidence and the same checked candidate and
    /// overlay. Replay uses fresh scripted hosts and the lab's own inputs. It does not invoke
    /// the judge or canary adapters.
    ///
    /// # Errors
    ///
    /// Returns an error for mismatched evidence or version pins, a missing case or tape, or
    /// replay divergence.
    pub fn replay_pair(
        &self,
        candidate: &LabCandidate<'_>,
        evidence: &Evidence,
        case_id: &str,
    ) -> Result<ReplayPair, ReplayError> {
        replay_recorded(
            &self.config,
            &LabVersions {
                baseline: Version { ..self.baseline },
                candidate: Version {
                    ..candidate.checked
                },
                overlay: candidate.overlay,
                prediction: None,
            },
            evidence,
            case_id,
        )
    }
}

/// A request for the host's configured judge. Use the pinned model and send `prompt` with its
/// roles and sections intact. The rubric is a system part and the framed reply is user data.
pub struct JudgeRequest<'a> {
    pub model: &'a str,
    pub prompt: Rendered,
}

type CanaryAdapter<'host> =
    dyn for<'run> Fn(CanaryRun<'run>) -> Option<CanaryEvidence> + Send + Sync + 'host;
type JudgeAdapter<'host> =
    dyn for<'run> Fn(JudgeRequest<'run>) -> Option<bool> + Send + Sync + 'host;

/// Concrete [`LabServices`] for a native host. The callbacks belong to trusted host code.
pub struct HostLabServices<'host> {
    canary: Box<CanaryAdapter<'host>>,
    judge: Option<Box<JudgeAdapter<'host>>>,
}

impl<'host> HostLabServices<'host> {
    /// Install the host-owned capability canary. Resolve and run the definition identified by
    /// `pinned_canary` and `required_fixtures` against the checked candidate and overlay, then
    /// return evidence bound to that digest. Use [`super::run_canary_fixture`] for each isolated
    /// fixture and keep fixture interpretation and scoring in trusted host code. Return `None`
    /// when the definition or trustworthy results are absent.
    #[must_use]
    pub fn new(
        canary: impl for<'run> Fn(CanaryRun<'run>) -> Option<CanaryEvidence> + Send + Sync + 'host,
    ) -> Self {
        Self {
            canary: Box::new(canary),
            judge: None,
        }
    }

    /// Install a fallback judge for cases without a deterministic grader. Return `None` when
    /// the pinned model is unavailable or it does not return a valid binary grade.
    #[must_use]
    pub fn with_judge(
        mut self,
        judge: impl for<'run> Fn(JudgeRequest<'run>) -> Option<bool> + Send + Sync + 'host,
    ) -> Self {
        self.judge = Some(Box::new(judge));
        self
    }
}

impl LabServices for HostLabServices<'_> {
    fn canary(&self, run: CanaryRun<'_>) -> Option<CanaryEvidence> {
        (self.canary)(run)
    }

    fn judge(&self, prompt: JudgePrompt<'_>) -> Option<bool> {
        let judge = self.judge.as_ref()?;
        let remaining = MAX_RENDERED_BYTES.checked_sub(prompt.instructions.len())?;
        let mut data = String::new();
        if !frame_data_into("candidate output", prompt.data, &mut data, remaining) {
            return None;
        }
        judge(JudgeRequest {
            model: prompt.model,
            prompt: Rendered {
                system: vec![Part {
                    section: "instruct",
                    text: prompt.instructions.to_owned(),
                    image: None,
                    trusted: true,
                    labels: Labels::NONE,
                }],
                messages: vec![Message {
                    role: Role::User,
                    parts: vec![Part {
                        section: "data",
                        text: data,
                        image: None,
                        trusted: false,
                        labels: Labels::NONE,
                    }],
                }],
            },
        })
    }
}
