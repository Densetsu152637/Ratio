use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::super::{Record, TAPE_KEY, TestingHost, cuts, journal::Journal};
use super::{Case, TestOptions, TestOutcome, TestResult};
use crate::driver::ReissueObserver;
use crate::frame::{Scope, Sees, SeesItem};
use crate::host::Host;
use crate::machine::Outcome;
use crate::tape::{RecordOptions, Tape, TapeHost};
use crate::{CancelToken, Entry, Limits, Prepared};

/// The test's session scope: unattended, no budget, and `sees` only `secrets`, so a test can
/// hold a labelled value (a reply scripted `secret: true`) and check where it may go. A test
/// has no authority (every effect is the script's), so nothing is widened by it.
pub(in crate::testing) fn test_scope() -> Scope {
    let mut scope = Scope::session();
    scope.attended = false;
    scope.sees = Sees::NONE.with(SeesItem::Secrets);
    scope
}

/// What one evaluation of a test gave.
pub(in crate::testing) struct Ran {
    pub(in crate::testing) shown: String,
    pub(in crate::testing) raised: Option<(String, Option<String>, Option<String>)>,
    pub(in crate::testing) steps: u64,
}

pub(in crate::testing) fn ran(p: &Prepared, f: &crate::Finished) -> Ran {
    match &f.outcome {
        Outcome::Returned(v) => Ran {
            shown: format!("returned {}", crate::to_json_text(p, v)),
            raised: None,
            steps: f.steps,
        },
        Outcome::Raised(e) => {
            let site = e.value().field("site").map(|s| {
                format!(
                    "{}:{}:{}",
                    s.field("file")
                        .and_then(|f| f.as_text().map(str::to_owned))
                        .unwrap_or_default(),
                    s.field("line").and_then(|l| l.as_int()).unwrap_or(0),
                    s.field("column").and_then(|c| c.as_int()).unwrap_or(0)
                )
            });
            let kind = e.kind(p);
            Ran {
                shown: format!("raised {kind} {}", e.message().unwrap_or_default()),
                raised: Some((kind, e.message(), site)),
                steps: f.steps,
            }
        }
    }
}

pub(in crate::testing) fn evaluate(
    p: &Arc<Prepared>,
    entry: Entry,
    limits: Limits,
    host: &Arc<TestingHost>,
    tape: &Arc<TapeHost>,
    observer: Option<ReissueObserver>,
) -> Result<crate::Finished, String> {
    let session = host.session();
    let eval = crate::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        limits,
        CancelToken::new(),
        &session,
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .map_err(|e| format!("the test could not start: {e:?}"))?
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>)
    .for_tests();
    let eval = match observer {
        Some(observe) => eval.observe_reissues(observe),
        None => eval,
    };
    Ok(crate::block_on(eval))
}

pub(super) fn run_one(
    p: &Arc<Prepared>,
    index: usize,
    case: &Case,
    build_hash: &[u8; 32],
    opts: &TestOptions,
) -> TestResult {
    let mut seed_input = b"ratio-test".to_vec();
    seed_input.extend_from_slice(build_hash);
    seed_input.extend_from_slice(case.name.as_bytes());
    let seed = ratio_check::sha256(&seed_input);
    let root = format!("test@{index}");
    let mut result = TestResult::new(case.name.clone());
    let host = Arc::new(
        TestingHost::new(
            p,
            &root,
            test_scope(),
            seed,
            opts.files.clone(),
            opts.update_golden,
        )
        .tracked(),
    );
    let journal = Arc::new(Journal::new(&host, ""));
    let (recorded, text) = match record(p, case.entry, opts.limits, &host, &journal) {
        Ok(recording) => recording,
        Err(message) => {
            fail(&mut result, TestOutcome::Error, "Invalid", message);
            return result;
        }
    };
    result.steps = recorded.steps;
    result.model_calls = host.model_calls.load(Ordering::SeqCst);
    result.tool_calls = host.tool_calls.load(Ordering::SeqCst);
    result.tokens = host.tokens.load(Ordering::SeqCst);
    classify(
        &mut result,
        &host.report(),
        &recorded,
        host.unconsumed(),
        opts.strict_script,
    );
    if result.outcome == TestOutcome::Passed {
        let probes = cuts::Probes {
            program: p,
            case,
            options: opts,
            root: &root,
            seed,
            updates: host.recorded_golden_updates(),
        };
        if let Err(why) = probes.check(&text, &journal, &host.checkpoint(), &recorded) {
            fail(&mut result, TestOutcome::Failed, "nondeterministic", why);
        }
    }
    result.tape = opts.keep_tapes.then_some(text);
    result
}

fn record(
    p: &Arc<Prepared>,
    entry: Entry,
    limits: Limits,
    host: &Arc<TestingHost>,
    journal: &Arc<Journal>,
) -> Result<(Ran, String), String> {
    let options = RecordOptions::new(TAPE_KEY).map_err(|_| "no tape key".to_owned())?;
    let tape = Arc::new(TapeHost::record_to(
        Arc::clone(host) as Arc<dyn Host>,
        options,
        Arc::clone(journal) as Arc<dyn crate::tape::TapeSink>,
    ));
    let finished = evaluate(p, entry, limits, host, &tape, None)?;
    Ok((ran(p, &finished), tape.tape()))
}

fn fail(result: &mut TestResult, outcome: TestOutcome, kind: &str, message: String) {
    result.outcome = outcome;
    result.kind = Some(kind.to_owned());
    result.message = Some(message);
}

fn classify(
    result: &mut TestResult,
    report: &Record,
    recorded: &Ran,
    unconsumed: usize,
    strict_script: bool,
) {
    // The outcome: the script first (it explains the errors it causes), then an uncaught error,
    // the goldens, the expectations, the unused script, and the replay.
    if let Some(why) = report.failures.first() {
        fail(result, TestOutcome::Failed, "script", why.clone());
    } else if let Some((kind, message, site)) = &recorded.raised {
        result.outcome = TestOutcome::Error;
        result.kind = Some(kind.clone());
        result.message.clone_from(message);
        result.site.clone_from(site);
    } else if let Some((name, diff)) = report.mismatches.first() {
        fail(
            result,
            TestOutcome::Failed,
            "golden",
            format!("golden `{name}` differs:\n{diff}"),
        );
    } else if let Some((name, _)) = report.expectations.iter().find(|(_, ok)| !ok) {
        fail(
            result,
            TestOutcome::Failed,
            "expectation",
            format!("expectation `{name}` failed"),
        );
    } else if strict_script && unconsumed > 0 {
        fail(
            result,
            TestOutcome::Failed,
            "script",
            format!("{unconsumed} scripted replies or tool results were not used"),
        );
    }
}
