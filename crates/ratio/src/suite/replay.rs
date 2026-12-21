//! Paired, strict replay inside the S5 evaluation lab.

use std::fmt;
use std::sync::Arc;

use crate::behavioral_diff::{BehavioralDiff, Version};
use crate::frame::Session;
use crate::tape::{ReplayOptions, Tape, TapeError};
use crate::test::{TestFiles, TestingHost};
use crate::{Host, Limits, Outcome, TapeHost, Value, prepare};

use super::runner::{approved_overlay, entry_origin, review_diff, run_target};
use super::{LabError, LabOverlay, LabVersions, RunMeasurement};

/// A checked package version and its own evaluator-owned tape for this case.
pub struct ReplayArm<'a> {
    /// The checked IR version used both for execution and for the M6 review.
    pub checked: Version<'a>,
    /// The recorded tape, held privately by the evaluator.
    pub tape: &'a str,
}

impl ReplayArm<'_> {
    fn review_version(&self) -> Version<'_> {
        Version { ..self.checked }
    }
}

/// The evaluator-owned inputs shared by both arms of a paired replay.
pub struct ReplayInputs<'a> {
    /// Entry module path within the package under review.
    pub entry_path: &'a str,
    /// Entry item name in that module.
    pub entry_name: &'a str,
    /// The case arguments. Values must use representations valid in both checked versions.
    pub args: &'a [Value],
    /// The pinned session configuration, which must be unattended.
    pub session: &'a Session,
    /// The pinned per-arm interpreter resource limits.
    pub limits: Limits,
    /// The evaluator's key for matching redacted digests on headless tapes.
    pub redaction_key: [u8; 32],
}

/// Private lab results for one paired case. Project results before showing them to proposers.
pub struct ReplayPair {
    /// The baseline's verified outcome and measured replay costs.
    pub baseline: RunMeasurement,
    /// The candidate's verified outcome and measured replay costs.
    pub candidate: RunMeasurement,
    /// The M6 review computed from the checked versions or overlay.
    pub behavioral_diff: BehavioralDiff,
}

/// Why the lab could not establish a verified pair.
#[derive(Debug)]
#[non_exhaustive]
pub enum ReplayError {
    /// The checked versions do not form a reviewable pair.
    Review,
    /// The lab session grants attended permissions.
    Attended,
    /// The tapes were recorded with different seeds.
    SeedMismatch,
    /// An arm could not prepare the specified entry.
    Entry,
    /// A tape could not be loaded or diverged during execution.
    Tape(TapeError),
    /// An overlay could not be selected or the shared lab runner could not start.
    Lab(LabError),
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Review => f.write_str("the versions do not form a reviewable pair"),
            Self::Attended => f.write_str("paired replay requires an unattended lab session"),
            Self::SeedMismatch => f.write_str("the paired tapes have different seeds"),
            Self::Entry => f.write_str("the paired replay entry could not be prepared"),
            Self::Tape(error) => fmt::Display::fmt(error, f),
            Self::Lab(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for ReplayError {}

/// Replay one case against a checked baseline and a checked candidate, from their own tapes.
/// An overlay candidate uses an independently selected lab pin. Each arm uses a fresh host
/// with local, scripted metadata and no persistent session store.
/// The lab records promotion evidence separately. Replay wall times measure replay work.
///
/// # Errors
///
/// Returns an error for incompatible checked versions, an attended session, mismatched seeds,
/// an invalid overlay pin or a tape that cannot be verified against its arm.
pub fn replay_pair(
    baseline: ReplayArm<'_>,
    candidate: ReplayArm<'_>,
    overlay: Option<LabOverlay<'_>>,
    inputs: &ReplayInputs<'_>,
) -> Result<ReplayPair, ReplayError> {
    if inputs.session.scope.attended {
        return Err(ReplayError::Attended);
    }
    let behavioral_diff = review_diff(&LabVersions {
        baseline: baseline.review_version(),
        candidate: candidate.review_version(),
        overlay,
        prediction: None,
    })
    .map_err(ReplayError::Lab)?;
    let approved = overlay
        .map(approved_overlay)
        .transpose()
        .map_err(ReplayError::Lab)?;
    let baseline = PreparedReplay::new(baseline, inputs)?;
    let candidate = PreparedReplay::new(candidate, inputs)?;
    if baseline.tape.seed() != candidate.tape.seed() {
        return Err(ReplayError::SeedMismatch);
    }
    Ok(ReplayPair {
        baseline: baseline.run(inputs, None)?,
        candidate: candidate.run(inputs, approved.as_ref())?,
        behavioral_diff,
    })
}

struct PreparedReplay {
    prepared: Arc<crate::Prepared>,
    entry: crate::interp::Entry,
    tape: Arc<TapeHost>,
}

impl PreparedReplay {
    fn new(arm: ReplayArm<'_>, inputs: &ReplayInputs<'_>) -> Result<Self, ReplayError> {
        let version = arm.checked;
        let package = version
            .program
            .packages
            .get(version.package)
            .ok_or(ReplayError::Review)?;
        let prepared = prepare(version.program).map_err(|_| ReplayError::Entry)?;
        let entry = prepared
            .find_in(&package.name, inputs.entry_path, inputs.entry_name)
            .ok_or(ReplayError::Entry)?;
        let host = TestingHost::new(
            &prepared,
            &inputs.session.root,
            inputs.session.scope.clone(),
            [0; 32],
            TestFiles::None,
            false,
        );
        if let Some(origin) = entry_origin(
            &prepared,
            &package.name,
            inputs.entry_path,
            inputs.entry_name,
        ) {
            host.scripted().start_entry(origin);
        }
        let tape =
            strict_tape(Arc::new(host), arm.tape, inputs.redaction_key).map_err(ReplayError::Tape)?;
        Ok(Self {
            prepared,
            entry,
            tape,
        })
    }

    fn run(
        self,
        inputs: &ReplayInputs<'_>,
        overlay: Option<&crate::overlay::ApprovedOverlay>,
    ) -> Result<RunMeasurement, ReplayError> {
        let measurement = run_target(
            &self.prepared,
            self.entry,
            inputs.args.to_vec(),
            overlay,
            inputs.limits,
            inputs.session,
            Arc::clone(&self.tape),
        );
        if let Some(message) = self.tape.divergence() {
            return Err(ReplayError::Tape(TapeError(message)));
        }
        let measurement = measurement.map_err(ReplayError::Lab)?;
        if let Outcome::Raised(error) = &measurement.outcome
            && error.kind(&self.prepared) == "Replay"
        {
            return Err(ReplayError::Tape(TapeError(
                "the replay diverged".to_owned(),
            )));
        }
        Ok(measurement)
    }
}

/// Build a strict tape over a lab host. The inner host still handles metadata and user-only
/// operations, so callers supply a fresh, unattended scripted lab host.
pub(super) fn strict_tape(
    inner: Arc<dyn Host>,
    text: &str,
    redaction_key: [u8; 32],
) -> Result<Arc<TapeHost>, TapeError> {
    let tape = TapeHost::replay(
        inner,
        text,
        ReplayOptions {
            redaction_key: Some(redaction_key),
            ..ReplayOptions::default()
        },
    )?;
    if let Some(message) = tape.divergence() {
        return Err(TapeError(message));
    }
    Ok(Arc::new(tape))
}

#[cfg(test)]
mod tests;
