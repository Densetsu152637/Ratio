//! Native operation adapter for a host-authorized candidate and pinned suite.

use std::collections::{HashMap, hash_map::Entry};
use std::sync::Mutex;

use ratio_eval::host::{DeniedBy, EffectKey, Guard, HostError, Operation};
use ratio_eval::tape::Resolution;

use crate::Value;

use super::{EvaluationLab, LabCandidate, LabServices, PassRate, ProposerView, VariantAggregate};

type EvaluationResult = Result<Value, HostError>;

enum Attempt {
    Issued,
    Finished(EvaluationResult),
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
        self.authorize(session, op)?;
        {
            let mut attempts = self.attempts.lock().map_err(|_| unavailable())?;
            match attempts.entry(key.clone()) {
                Entry::Occupied(entry) => {
                    return match entry.get() {
                        Attempt::Issued => Err(unavailable()),
                        Attempt::Finished(result) => result.clone(),
                    };
                }
                Entry::Vacant(entry) => {
                    entry.insert(Attempt::Issued);
                }
            }
        }

        let result = self
            .lab
            .evaluate(&self.candidate)
            .map_err(|_| unavailable())
            .and_then(|evidence| aggregate_text(evidence.proposer_view()).ok_or_else(unavailable));
        self.attempts
            .lock()
            .map_err(|_| unavailable())?
            .insert(key.clone(), Attempt::Finished(result.clone()));
        result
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
            Some(Attempt::Finished(result)) => Resolution::Answer(result.clone()),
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

fn aggregate_text(view: ProposerView) -> Option<Value> {
    // A fixed schema and fixed-width scores bound the payload independently of suite size.
    let baseline = variant_json(view.baseline(), view.baseline_score()?);
    let candidate = variant_json(view.candidate(), view.candidate_score()?);
    let cases = view.cases();
    let regressions = view.regressions();
    Some(Value::text(&format!(
        "{{\"held_out_cases\":{cases},\"regressions\":{regressions},\
         \"baseline\":{baseline},\"candidate\":{candidate}}}"
    )))
}

fn variant_json(aggregate: VariantAggregate, score: PassRate) -> String {
    let VariantAggregate {
        passed,
        steps,
        tokens,
        wall,
        cost,
    } = aggregate;
    let PassRate { rate, lower, upper } = score;
    let wall_micros = wall.as_micros();
    format!(
        "{{\"passed\":{passed},\"steps\":{steps},\"tokens\":{tokens},\
         \"wall_micros\":{wall_micros},\"cost_microusd\":{cost},\
         \"pass_rate\":{rate:.6},\"wilson_lower\":{lower:.6},\"wilson_upper\":{upper:.6}}}"
    )
}
