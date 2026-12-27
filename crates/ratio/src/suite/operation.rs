//! Native operation adapter for a host-authorized candidate and pinned suite.

use std::collections::{HashMap, hash_map::Entry};
use std::sync::{Arc, Mutex};

use ratio_eval::host::{CancelOutcome, DeniedBy, EffectKey, Guard, HostError, Operation};
use ratio_eval::tape::Resolution;

use crate::{CancelToken, Value};

use super::{
    EvaluationLab, Evidence, LabCandidate, LabError, LabServices, PassRate, VariantAggregate,
};

type EvaluationResult = Result<Value, HostError>;

enum Attempt {
    Issued,
    Finished {
        result: EvaluationResult,
        evidence: Option<Arc<Evidence>>,
    },
}

/// Opt-in native `meta.evaluate` binding for one session and one authorized candidate.
///
/// The host supplies its own authenticated session identity after checking the calling
/// frame and its scope. Keep this binding for that session and use it for dispatch and recovery.
/// Its attempt records live in memory. During resume, dispatch only calls the durable tape
/// prefix shows as unissued. If the prefix records an issue without an answer and the original
/// binding is gone, recovery requires the original answer from an independently verified
/// durable host journal. Otherwise resume fails the call.
pub struct EvaluationBinding<'base, 'candidate, S> {
    session: String,
    candidate_id: i64,
    candidate: LabCandidate<'candidate>,
    lab: EvaluationLab<'base, S>,
    attempts: Mutex<HashMap<EffectKey, Attempt>>,
}

impl<'base, 'candidate, S: LabServices> EvaluationBinding<'base, 'candidate, S> {
    /// Bind a positive, already authorized handle to its checked candidate and loaded lab.
    ///
    /// # Errors
    ///
    /// `Invalid` for an empty host session identifier or a nonpositive handle.
    pub fn new(
        session: String,
        candidate_id: i64,
        candidate: LabCandidate<'candidate>,
        lab: EvaluationLab<'base, S>,
    ) -> Result<Self, HostError> {
        if session.is_empty() || candidate_id <= 0 {
            return Err(HostError::Invalid {
                message: "an evaluation binding requires a session and a positive candidate handle"
                    .to_owned(),
            });
        }
        Ok(Self {
            session,
            candidate_id,
            candidate,
            lab,
            attempts: Mutex::default(),
        })
    }

    /// Dispatch a validated operation using the retained lab.
    ///
    /// The first call for this effect key runs synchronously. A duplicate gets the stored
    /// result or fails closed while a call is still in progress. A host is responsible
    /// for scheduling the job and enforcing the effect's deadline and cancellation.
    /// On resume, call this only when the durable tape prefix shows that the operation
    /// was unissued.
    ///
    /// # Errors
    ///
    /// Refuses malformed or unauthorized requests and returns a fixed error if the lab
    /// cannot complete the evaluation.
    pub fn operate(&self, session: &str, key: &EffectKey, op: &Operation) -> EvaluationResult {
        self.operate_cancellable(session, key, op, &CancelToken::new())
    }

    /// [`EvaluationBinding::operate`], stopped by the host's `cancel` token.
    ///
    /// Pass the call's `EffectCtx::cancel`, which the interpreter fires when the operation
    /// or its session is cancelled, and run this off the interpreter's thread so that it can
    /// fire. The canary receives the same token, the running arm stops and no further arm
    /// starts. The attempt is retained as cancelled: a duplicate and
    /// [`EvaluationBinding::resolve`] give that same answer and nothing runs again.
    ///
    /// # Errors
    ///
    /// As [`EvaluationBinding::operate`], and `Cancelled` when `cancel` stopped the
    /// evaluation.
    pub fn operate_cancellable(
        &self,
        session: &str,
        key: &EffectKey,
        op: &Operation,
        cancel: &CancelToken,
    ) -> EvaluationResult {
        self.authorize(session, op)?;
        {
            let mut attempts = self.attempts.lock().map_err(|_| unavailable())?;
            match attempts.entry(key.clone()) {
                Entry::Occupied(entry) => {
                    return match entry.get() {
                        Attempt::Issued => Err(unavailable()),
                        Attempt::Finished { result, .. } => result.clone(),
                    };
                }
                Entry::Vacant(entry) => {
                    entry.insert(Attempt::Issued);
                }
            }
        }

        let (result, evidence) = match self.lab.evaluate_cancellable(&self.candidate, cancel) {
            Ok(evidence) => (
                aggregate_text(&evidence).ok_or_else(unavailable),
                Some(Arc::new(evidence)),
            ),
            Err(LabError::Cancelled) => (Err(HostError::Cancelled(CancelOutcome::Aborted)), None),
            Err(_) => (Err(unavailable()), None),
        };
        self.attempts.lock().map_err(|_| unavailable())?.insert(
            key.clone(),
            Attempt::Finished {
                result: result.clone(),
                evidence,
            },
        );
        result
    }

    /// The host's record of a completed evaluation, found by candidate handle and issue.
    /// `None` for another session or candidate, an unknown or unfinished issue, and an
    /// evaluation that produced no evidence. It is never part of the proposer's answer.
    #[must_use]
    pub fn evidence(
        &self,
        session: &str,
        candidate_id: i64,
        key: &EffectKey,
    ) -> Option<Arc<Evidence>> {
        if self.session != session || self.candidate_id != candidate_id {
            return None;
        }
        match self.attempts.lock().ok()?.get(key)? {
            Attempt::Finished { evidence, .. } => evidence.clone(),
            Attempt::Issued => None,
        }
    }

    /// Return the original result for this exact authorized operation, if retained.
    ///
    /// Use from `Resolver::operation`. This returns `Resolution::Unknown` for unfinished or
    /// missing attempts, including any previous attempts after a fresh binding is installed.
    #[must_use]
    pub fn resolve(&self, session: &str, key: &EffectKey, op: &Operation) -> Resolution<Value> {
        if self.authorize(session, op).is_err() {
            return Resolution::Unknown;
        }
        let Ok(attempts) = self.attempts.lock() else {
            return Resolution::Unknown;
        };
        match attempts.get(key) {
            Some(Attempt::Finished { result, .. }) => Resolution::Answer(result.clone()),
            Some(Attempt::Issued) | None => Resolution::Unknown,
        }
    }

    fn authorize(&self, session: &str, op: &Operation) -> Result<(), HostError> {
        let candidate = Guard::evaluation_candidate(op)?;
        if self.session == session && self.candidate_id == candidate {
            Ok(())
        } else {
            Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: "the candidate handle is not authorized for this session".to_owned(),
            })
        }
    }
}

fn unavailable() -> HostError {
    HostError::Invalid {
        message: "the evaluation result is unavailable".to_owned(),
    }
}

fn aggregate_text(evidence: &Evidence) -> Option<Value> {
    let view = evidence.proposer_view();
    let cases = view.cases();
    // Without a passing canary there are no scores to read as a pass.
    if evidence.canary().is_err() {
        return Some(Value::text(&format!(
            "{{\"canary_passed\":false,\"held_out_cases\":{cases}}}"
        )));
    }
    // A fixed schema and fixed-width scores bound the payload independently of suite size.
    let baseline = variant_json(view.baseline(), view.baseline_score()?);
    let candidate = variant_json(view.candidate(), view.candidate_score()?);
    let regressions = view.regressions();
    Some(Value::text(&format!(
        "{{\"canary_passed\":true,\"held_out_cases\":{cases},\"regressions\":{regressions},\
         \"baseline\":{baseline},\"candidate\":{candidate}}}"
    )))
}

/// Exact step and time totals stay in the host's evidence: the answer omits them, because
/// they would tell the caller more about the held-out split than a verdict needs.
fn variant_json(aggregate: VariantAggregate, score: PassRate) -> String {
    let VariantAggregate {
        passed,
        steps: _,
        tokens,
        wall: _,
        cost,
    } = aggregate;
    let PassRate { rate, lower, upper } = score;
    format!(
        "{{\"passed\":{passed},\"tokens\":{tokens},\"cost_microusd\":{cost},\
         \"pass_rate\":{rate:.6},\"wilson_lower\":{lower:.6},\"wilson_upper\":{upper:.6}}}"
    )
}
