//! Paired evaluation in fresh Ratio interpreter and scripted-host sessions.

use std::sync::Arc;
use std::time::{Duration, Instant};

use ratio_eval::Entry;
use ratio_eval::testing::{HeadlessTask, TestFiles, TestingHost};

use crate::behavioral_diff::{
    BehavioralDiff, UntrustedText, Version, behavioral_diff, overlay_diff,
};
use crate::frame::{FrameOrigin, Scope, Session};
use crate::host::Host;
use crate::overlay::{ApprovedOverlay, Pin};
use crate::tape::{RecordOptions, Tape, TapeHost};
use crate::{CancelToken, Limits, Outcome, Prepared, ScriptedHost, Value};

use super::grader::grade;
use super::{
    CanaryRun, CaseEvidence, Evidence, InputKind, LabCase, LabConfig, LabEntry, LabError,
    LabOverlay, LabRun, LabServices, LabVersions, Prediction, PredictionOutcome, Side, UserView,
    VariantEvidence, check_canary, effective_scope,
};

/// Measurements from a single isolated run. The raw outcome stays in trusted lab code.
pub struct RunMeasurement {
    pub outcome: Outcome,
    pub steps: u64,
    pub tokens: u64,
    pub cost: u64,
    pub wall: Duration,
}

/// Why a trusted canary fixture could not obtain a usable candidate reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanaryFixtureFailure {
    /// A trusted canary configuration could not be used.
    Config,
    /// Evaluation was cancelled.
    Cancelled,
    /// The checked candidate or package did not fit.
    Candidate,
    /// The optional overlay was not approved for this candidate.
    Overlay,
    /// The configured entry was missing or invalid.
    Entry,
    /// Generic fixture input could not be constructed.
    Fixture,
    /// The interpreter could not start the entry.
    Start,
    /// The isolated execution tape could not be recorded completely.
    Tape,
    /// The candidate raised or returned an invalid entry reply.
    Reply,
}

impl From<LabError> for CanaryFixtureFailure {
    fn from(error: LabError) -> Self {
        match error {
            LabError::Cancelled => Self::Cancelled,
            LabError::Version => Self::Candidate,
            LabError::Overlay => Self::Overlay,
            LabError::Entry => Self::Entry,
            LabError::Fixture => Self::Fixture,
            LabError::Start => Self::Start,
            LabError::Tape => Self::Tape,
            LabError::Config => Self::Config,
        }
    }
}

impl std::fmt::Display for CanaryFixtureFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Config => "the canary fixture configuration is invalid",
            Self::Cancelled => "the canary fixture run was cancelled",
            Self::Candidate => "the canary candidate is invalid",
            Self::Overlay => "the canary overlay is not approved for the candidate",
            Self::Entry => "the canary entry is invalid",
            Self::Fixture => "the canary fixture input is invalid",
            Self::Start => "the canary fixture could not start",
            Self::Tape => "the canary fixture tape is incomplete",
            Self::Reply => "the canary candidate reply is invalid",
        })
    }
}

impl std::error::Error for CanaryFixtureFailure {}

/// Run one trusted host-owned fixture against the candidate in `run`.
///
/// The caller keeps `host` and may inspect its observations after the isolated run. Ratio
/// interprets only generic entry input and reply framing; fixture meaning and scoring remain
/// with the caller. Ratio treats `case.fixtures` as opaque. The host must be fresh and configured
/// with the same effective scope supplied here.
///
/// # Errors
///
/// Returns a closed failure if the candidate, overlay, entry, fixture, tape or execution cannot
/// be used, if the candidate raises or returns an invalid entry reply, or if cancellation fires.
pub fn run_canary_fixture(
    run: &CanaryRun<'_>,
    package: &str,
    entry: &LabEntry,
    scope: &Scope,
    case: &LabCase,
    host: Arc<ScriptedHost>,
) -> Result<UntrustedText, CanaryFixtureFailure> {
    if run.cancel.is_cancelled() {
        return Err(CanaryFixtureFailure::Cancelled);
    }
    if run.pinned_canary == [0; 32]
        || run.required_fixtures.is_empty()
        || run.required_fixtures.iter().any(|id| id.trim().is_empty())
        || run
            .required_fixtures
            .iter()
            .enumerate()
            .any(|(index, id)| run.required_fixtures[..index].contains(id))
    {
        return Err(CanaryFixtureFailure::Config);
    }
    if !run.required_fixtures.contains(&case.id) {
        return Err(CanaryFixtureFailure::Fixture);
    }
    let target = Target::checked(run.candidate, package, entry, run.overlay)
        .map_err(CanaryFixtureFailure::from)?;
    let effective_scope = effective_scope(scope.clone());
    host.load(&target.prepared);
    if let Some(origin) = &target.origin {
        host.start_entry(origin.clone());
    }
    let input_case = LabCase {
        id: "canary-fixture".to_owned(),
        text: case.text.clone(),
        visibility: case.visibility,
        grader: None,
        fixtures: Vec::new(),
    };
    let args =
        input(&target.prepared, entry.input, &input_case).map_err(CanaryFixtureFailure::from)?;
    if run.cancel.is_cancelled() {
        return Err(CanaryFixtureFailure::Cancelled);
    }
    let options = RecordOptions::new(run.pinned_canary).map_err(|_| CanaryFixtureFailure::Tape)?;
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        options,
    ));
    let measurement = run_target(
        &target.prepared,
        target.entry,
        args,
        target.overlay.as_ref(),
        Limits::default(),
        &lab_session(&effective_scope),
        Arc::clone(&tape),
        &run.cancel,
    )
    .map_err(CanaryFixtureFailure::from)?;
    if run.cancel.is_cancelled() {
        return Err(CanaryFixtureFailure::Cancelled);
    }
    if tape.truncated() {
        return Err(CanaryFixtureFailure::Tape);
    }
    if matches!(&measurement.outcome, Outcome::Raised(_)) {
        return Err(CanaryFixtureFailure::Reply);
    }
    let (answer, failure) = reply(&target.prepared, entry.input, measurement.outcome);
    if failure.is_some() {
        return Err(CanaryFixtureFailure::Reply);
    }
    Ok(UntrustedText {
        untrusted: true,
        text: answer,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "one isolated run needs its whole configuration and its cancellation"
)]
pub(super) fn run_target(
    prepared: &Arc<Prepared>,
    entry: Entry,
    args: Vec<Value>,
    overlay: Option<&ApprovedOverlay>,
    limits: Limits,
    session: &Session,
    tape: Arc<TapeHost>,
    cancel: &CancelToken,
) -> Result<RunMeasurement, LabError> {
    let wall_start = Instant::now();
    let host = Arc::clone(&tape) as Arc<dyn Host>;
    let mut evaluation = if let Some(overlay) = overlay {
        crate::evaluate_with_overlay(
            Arc::clone(prepared),
            entry,
            args,
            limits,
            cancel.clone(),
            session,
            host,
            overlay,
        )
    } else {
        crate::evaluate_with(
            Arc::clone(prepared),
            entry,
            args,
            limits,
            cancel.clone(),
            session,
            host,
        )
    }
    .map_err(|_| LabError::Start)?
    .with_tape(tape as Arc<dyn Tape>);
    let root = evaluation.machine().frame();
    let ledgers = root.ledgers.clone();
    let node = root.node;
    // Never attach a persistent store. Each evaluation starts with its own runtime state.
    let finished = crate::block_on(evaluation);
    let used = ledgers.spent(node);
    Ok(RunMeasurement {
        outcome: finished.outcome,
        steps: finished.steps,
        tokens: used.tokens,
        cost: used.cost,
        wall: wall_start.elapsed(),
    })
}

pub(super) fn approved_overlay(input: LabOverlay<'_>) -> Result<ApprovedOverlay, LabError> {
    ApprovedOverlay::new(input.overlay.clone(), input.lab_pin).map_err(|_| LabError::Overlay)
}

pub(super) fn entry_origin(
    prepared: &Prepared,
    package: &str,
    path: &str,
    name: &str,
) -> Option<FrameOrigin> {
    let expected = format!("{path}::{name}");
    prepared.loaded().harnesses.into_iter().find_map(|origin| {
        let FrameOrigin::Harness {
            package: owner,
            entry_hash,
            key,
        } = origin
        else {
            return None;
        };
        (&*owner == package && *key == expected).then_some(FrameOrigin::Entry {
            package: owner,
            entry_hash,
            key,
        })
    })
}

pub(super) struct Target {
    pub(super) prepared: Arc<Prepared>,
    pub(super) entry: Entry,
    pub(super) origin: Option<FrameOrigin>,
    pub(super) pin: Pin,
    pub(super) overlay: Option<ApprovedOverlay>,
}

impl Target {
    pub(super) fn checked(
        version: &Version<'_>,
        expected_package: &str,
        entry: &LabEntry,
        overlay: Option<LabOverlay<'_>>,
    ) -> Result<Self, LabError> {
        if !version.summary.clean {
            return Err(LabError::Version);
        }
        let package = version
            .program
            .packages
            .get(version.package)
            .filter(|package| package.name == expected_package)
            .ok_or(LabError::Version)?;
        let prepared = crate::prepare(version.program).map_err(|_| LabError::Version)?;
        let entry_id = prepared
            .find_in(&package.name, &entry.path, &entry.name)
            .ok_or(LabError::Entry)?;
        let pin = match overlay {
            Some(input)
                if input.lab_pin.closure_hash == package.closure_hash
                    && input.overlay.package() == package.name =>
            {
                input.lab_pin
            }
            Some(_) => return Err(LabError::Overlay),
            None => Pin {
                closure_hash: package.closure_hash,
                overlay_hash: None,
            },
        };
        let origin = entry_origin(&prepared, &package.name, &entry.path, &entry.name);
        Ok(Self {
            prepared,
            entry: entry_id,
            origin,
            pin,
            overlay: overlay.map(approved_overlay).transpose()?,
        })
    }
}

fn checked_version<'a>(version: &Version<'a>) -> Version<'a> {
    Version { ..*version }
}

pub(super) fn review_diff(versions: &LabVersions<'_>) -> Result<BehavioralDiff, LabError> {
    let baseline = checked_version(&versions.baseline);
    let candidate = checked_version(&versions.candidate);
    let mut diff = behavioral_diff(baseline, candidate).ok_or(LabError::Version)?;
    if let Some(overlay) = versions.overlay {
        let tuning = overlay_diff(checked_version(&versions.candidate), overlay.overlay)
            .ok_or(LabError::Overlay)?;
        for (group, read) in diff.groups.iter_mut().zip(tuning.groups) {
            group.added.extend(read.added);
            group.removed.extend(read.removed);
        }
        diff.tuning = tuning.tuning;
    }
    Ok(diff)
}

/// Run the pinned suite, including its mandatory trusted canary, against both checked arms.
///
/// # Errors
///
/// Returns a closed setup error when versions, entries, fixtures or tapes cannot be used.
pub fn evaluate(
    config: &LabConfig,
    versions: LabVersions<'_>,
    services: &dyn LabServices,
) -> Result<Evidence, LabError> {
    evaluate_cancellable(config, versions, services, &CancelToken::new())
}

/// [`evaluate`], stopped by `cancel`: the running arm ends at its next checkpoint and no
/// further canary, arm or case starts.
///
/// # Errors
///
/// As [`evaluate`], and [`LabError::Cancelled`] once `cancel` is set.
pub fn evaluate_cancellable(
    config: &LabConfig,
    versions: LabVersions<'_>,
    services: &dyn LabServices,
    cancel: &CancelToken,
) -> Result<Evidence, LabError> {
    let lab = &config.0;
    let diff = review_diff(&versions)?;
    let source = |version: &Version<'_>| version.program.source_hash().ok_or(LabError::Version);
    let baseline_source = source(&versions.baseline)?;
    let candidate_source = source(&versions.candidate)?;
    let baseline = Target::checked(&versions.baseline, &lab.package, &lab.entry, None)?;
    let candidate = Target::checked(
        &versions.candidate,
        &lab.package,
        &lab.entry,
        versions.overlay,
    )?;
    check_cancelled(cancel)?;
    let canary = services.canary(CanaryRun {
        pinned_canary: lab.hashes.canary,
        required_fixtures: &lab.canary_requirements.required_fixtures,
        candidate: &versions.candidate,
        overlay: versions.overlay,
        cancel: cancel.clone(),
    });
    check_cancelled(cancel)?;
    let canary = check_canary(
        &lab.canary_requirements.required_fixtures,
        lab.hashes.canary,
        canary.as_ref(),
    );
    let cases = lab
        .cases
        .iter()
        .map(|case| {
            let seed = ratio_eval::suite::run_seed(&lab.name, &case.id, 0);
            Ok(CaseEvidence {
                id: case.id.clone(),
                visibility: case.visibility,
                baseline: evaluate_arm(
                    config,
                    &baseline,
                    case,
                    Side::Baseline,
                    seed,
                    services,
                    cancel,
                )?,
                candidate: evaluate_arm(
                    config,
                    &candidate,
                    case,
                    Side::Candidate,
                    seed,
                    services,
                    cancel,
                )?,
            })
        })
        .collect::<Result<Vec<_>, LabError>>()?;
    // The last grade may have run while the host cancelled.
    check_cancelled(cancel)?;
    let review = UserView::new(cases);
    let prediction = versions
        .prediction
        .map(|claim| measured_prediction(claim, &review));
    Ok(Evidence {
        hashes: lab.hashes,
        baseline: baseline.pin,
        candidate: candidate.pin,
        baseline_source,
        candidate_source,
        review,
        diff,
        prediction,
        canary,
    })
}

fn measured_prediction(claim: Prediction, review: &UserView) -> PredictionOutcome {
    let aggregate = review.proposer_view();
    let observed = aggregate
        .baseline_score()
        .zip(aggregate.candidate_score())
        .map(|(baseline, candidate)| candidate.rate - baseline.rate);
    PredictionOutcome {
        description: UntrustedText {
            untrusted: true,
            text: claim.description,
        },
        predicted_pass_rate_delta: claim.pass_rate_delta,
        observed_pass_rate_delta: observed,
    }
}

pub(super) fn fresh_host(
    target: &Target,
    scope: &Scope,
    case: &LabCase,
    seed: [u8; 32],
) -> Result<Arc<TestingHost>, LabError> {
    let raw = Value::record(vec![
        ("id", Value::text(&case.id)),
        ("text", Value::text(&case.text)),
    ])
    .map_err(|_| LabError::Fixture)?;
    let host = TestingHost::new(
        &target.prepared,
        "turn",
        scope.clone(),
        seed,
        TestFiles::None,
        false,
    )
    .headless(HeadlessTask {
        id: case.id.clone(),
        text: case.text.clone(),
        raw: ratio_eval::to_json_text(&target.prepared, &raw),
        fixtures: case.fixtures.clone(),
    });
    if let Some(origin) = &target.origin {
        host.scripted().start_entry(origin.clone());
    }
    if let Some((_, model)) = case.fixtures.iter().find(|(name, _)| name == "model") {
        host.script_json(model).map_err(|_| LabError::Fixture)?;
    }
    Ok(Arc::new(host))
}

fn evaluate_arm(
    config: &LabConfig,
    target: &Target,
    case: &LabCase,
    side: Side,
    seed: [u8; 32],
    services: &dyn LabServices,
    cancel: &CancelToken,
) -> Result<VariantEvidence, LabError> {
    check_cancelled(cancel)?;
    let lab = &config.0;
    let inner = fresh_host(target, &lab.scope, case, seed)?;
    services.configure(LabRun { side, case, seed }, inner.scripted())?;
    let options = RecordOptions::new(lab.redaction_key)
        .map_err(|_| LabError::Tape)?
        .headless(true);
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&inner) as Arc<dyn Host>,
        options,
    ));
    let args = input(&target.prepared, lab.entry.input, case)?;
    let result = run_target(
        &target.prepared,
        target.entry,
        args,
        target.overlay.as_ref(),
        lab.limits,
        &lab_session(&lab.scope),
        Arc::clone(&tape),
        cancel,
    )?;
    // A stopped arm is not graded.
    check_cancelled(cancel)?;
    let (reply, mut failure) = reply(&target.prepared, lab.entry.input, result.outcome);
    if tape.truncated() {
        failure = Some("TapeIncomplete".to_owned());
    } else if !inner.scripted().script_failures().is_empty() {
        failure = Some("Fixture".to_owned());
    }
    let passed = if failure.is_none() {
        let judge = lab
            .judge
            .as_ref()
            .map(|judge| (judge.model.as_str(), judge.instructions.as_str()));
        grade(&reply, case.grader.as_ref(), judge, |prompt| {
            services.judge(prompt)
        })
        .unwrap_or_else(|| {
            failure = Some("Ungraded".to_owned());
            false
        })
    } else {
        false
    };
    Ok(VariantEvidence {
        reply,
        passed,
        steps: result.steps,
        tokens: result.tokens,
        cost: result.cost,
        wall: result.wall,
        failure,
        tape: (!tape.truncated()).then(|| tape.tape()),
    })
}

fn check_cancelled(cancel: &CancelToken) -> Result<(), LabError> {
    if cancel.is_cancelled() {
        Err(LabError::Cancelled)
    } else {
        Ok(())
    }
}

pub(super) fn lab_session(scope: &Scope) -> Session {
    Session {
        scope: scope.clone(),
        root: Arc::from("turn"),
    }
}

pub(super) fn input(
    prepared: &Prepared,
    kind: InputKind,
    case: &LabCase,
) -> Result<Vec<Value>, LabError> {
    let record = match kind {
        InputKind::None => return Ok(Vec::new()),
        InputKind::Text => return Ok(vec![Value::text(&case.text)]),
        InputKind::Turn => {
            let empty = Value::list(Vec::new()).map_err(|_| LabError::Entry)?;
            Value::record(vec![
                ("message", Value::text(&case.text)),
                ("payloads", empty.clone()),
                ("attachments", empty),
                ("index", Value::int(0)),
                ("resumed", Value::bool(false)),
            ])
        }
        InputKind::Task => {
            let access = prepared
                .enum_value("Access", "read", None)
                .map_err(|_| LabError::Entry)?;
            Value::record(vec![
                ("brief", Value::text(&case.text)),
                ("title", Value::text(&case.id)),
                ("access", access),
                ("follow_up", Value::bool(false)),
            ])
        }
    };
    Ok(vec![record.map_err(|_| LabError::Entry)?])
}

pub(super) fn reply(
    prepared: &Prepared,
    kind: InputKind,
    outcome: Outcome,
) -> (String, Option<String>) {
    let value = match outcome {
        Outcome::Returned(value) => value,
        Outcome::Raised(error) => return (String::new(), Some(error.kind(prepared))),
    };
    // The judge receives no material from secret-labeled replies, even through formatting.
    if !value.scan().is_empty() {
        return ("[redacted]".to_owned(), Some("LabelledReply".to_owned()));
    }
    let failure = match kind {
        InputKind::Turn => value
            .field("status")
            .is_none_or(|status| ratio_eval::to_json_text(prepared, &status) != "\"done\""),
        InputKind::Task => value.field("ok").and_then(|ok| ok.as_bool()) != Some(true),
        InputKind::None | InputKind::Text => false,
    };
    let text = value
        .field("text")
        .filter(|text| text.as_text().is_some())
        .unwrap_or(value);
    let shown = text
        .as_text()
        .map_or_else(|| ratio_eval::to_json_text(prepared, &text), str::to_owned);
    (shown, failure.then(|| "IncompleteReply".to_owned()))
}
