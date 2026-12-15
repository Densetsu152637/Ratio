//! Running a suite: every task `runs` times, each run scored.

use std::sync::Arc;

use crate::Prepared;

use super::host::RunHost;
use super::report::{RunResult, SuiteReport, TaskResult};
use super::score::score;
use super::spec::{Scorer, ScorerSpec, Suite, parse_tasks};
use super::task::{run_task, shown_reply};

/// Runs a suite: every task `runs` times, each run scored.
///
/// # Errors
///
/// When the package has no fitting entry, or a run cannot start (a missing tape, a bad
/// `ratio_fixtures.model`).
pub fn run(
    p: &Arc<Prepared>,
    package: &str,
    package_hash: [u8; 32],
    suite: &Suite,
    tasks_text: &str,
    scorer: Option<&Scorer>,
    host: &RunHost,
) -> Result<SuiteReport, String> {
    let tasks = parse_tasks(tasks_text)?;
    if scorer.is_none() != (suite.scorer == ScorerSpec::OwnScores) {
        return Err("the suite's scorer and the one given differ".to_owned());
    }
    let mut results = Vec::with_capacity(tasks.len());
    for task in &tasks {
        let mut runs = Vec::with_capacity(suite.runs as usize);
        for index in 0..suite.runs {
            let (ran, stop, tape) = run_task(p, package, suite, task, index, host)?;
            let (scored, scoring) = score(scorer, task, &ran);
            let (score, error) = match (&ran.error, scored) {
                (Some(e), _) => (None, Some(e.clone())),
                (None, Ok(s)) => (Some(s), None),
                (None, Err(e)) => (None, Some(e)),
            };
            runs.push(RunResult {
                index,
                pass: score.is_some_and(|s| s >= suite.pass_at),
                score,
                tokens: ran.counted.input_tokens,
                cost: ran.counted.cost,
                model_calls: ran.counted.model_calls,
                tool_calls: ran.counted.tool_calls,
                steps: ran.steps,
                wall_ms: ran.wall_ms,
                error,
                stop,
                reply: shown_reply(&ran.reply),
                scoring,
                tape,
            });
        }
        results.push(TaskResult {
            id: task.id.clone(),
            runs,
        });
    }
    let (scorer_name, scorer_hash) = match (&suite.scorer, scorer) {
        (ScorerSpec::Package { path, function }, Some(s)) => (
            format!("{path}#{function}"),
            Some(ratio_check::hex(&s.hash)),
        ),
        _ => ("self".to_owned(), None),
    };
    Ok(SuiteReport {
        suite: suite.name.clone(),
        package: package.to_owned(),
        package_hash: ratio_check::hex(&package_hash),
        scorer: scorer_name,
        scorer_hash,
        // Line endings normalised, so a checkout's conversion changes no digest.
        task_set: ratio_check::hex(&ratio_check::sha256(
            tasks_text.replace("\r\n", "\n").as_bytes(),
        )),
        runs: suite.runs,
        pass_at: suite.pass_at,
        limits: suite.limits_text.clone(),
        budget: suite.budget_text.clone(),
        tasks: results,
    })
}
