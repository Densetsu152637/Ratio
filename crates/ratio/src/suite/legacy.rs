//! Scored suites and baseline comparisons from the standalone evaluation API.
use std::sync::Arc;

pub use ratio_eval::suite::{
    Comparison, EntryKind, LiveHost, LiveHosts, LiveRun, MAX_RUNS, RESAMPLES, RunHost,
    RunResult, Scorer, ScorerSpec, Stats, Suite, SuiteReport, Summary, Task, TaskResult,
    compare, parse_tasks, run, run_seed, scorer_seed, sign_test, wilson,
};

use crate::test::RunError;

/// Checks, lowers and prepares the package `loaded` loaded: its program, its qualified
/// name and its IR hash.
///
/// # Errors
///
/// When it does not load or check cleanly.
pub fn prepare_loaded(
    loaded: &crate::Loaded,
) -> Result<(Arc<crate::Prepared>, String, [u8; 32]), RunError> {
    let (program, name) = lowered(loaded)?;
    let hash = program
        .packages
        .iter()
        .find(|p| p.name == name)
        .map_or([0; 32], |p| p.hash);
    let prepared = crate::prepare(&program).map_err(|e| RunError::Lower(e.to_string()))?;
    Ok((prepared, name, hash))
}

fn lowered(loaded: &crate::Loaded) -> Result<(crate::ir::Program, String), RunError> {
    let Some(entry) = loaded.entry.and_then(|e| loaded.module(e)) else {
        return Err(RunError::Diagnostics(vec![
            "the package's entry was not found".to_owned(),
        ]));
    };
    if !loaded.is_clean() {
        return Err(RunError::Diagnostics(
            loaded
                .diagnostics
                .iter()
                .filter(|d| !d.code.is_warning())
                .map(ToString::to_string)
                .collect(),
        ));
    }
    let checked = crate::check(loaded);
    if !checked.is_clean() {
        return Err(RunError::Diagnostics(
            checked
                .diagnostics
                .iter()
                .filter(|d| !d.code.is_warning())
                .map(ToString::to_string)
                .collect(),
        ));
    }
    let program = crate::lower(loaded, &checked).map_err(|e| RunError::Lower(e.to_string()))?;
    Ok((program, entry.package.to_string()))
}

/// The scorer `function` of the package `loaded` loaded (`path` as the suite names it): a
/// public function of its entry module, pinned by the package's closure hash.
///
/// # Errors
///
/// When the package does not check, or has no such public function.
pub fn scorer(loaded: &crate::Loaded, path: &str, function: &str) -> Result<Scorer, RunError> {
    let (program, name) = lowered(loaded)?;
    let entry_module = loaded
        .entry
        .and_then(|e| loaded.module(e))
        .map(|m| m.path.to_string())
        .unwrap_or_default();
    let public = program
        .modules
        .iter()
        .filter(|m| m.package == name && m.path == entry_module)
        .flat_map(|m| m.items.iter().flatten())
        .any(|i| {
            i.name == function && i.public && matches!(i.kind, crate::ir::ItemKind::Fn(_))
        });
    if !public {
        return Err(RunError::Diagnostics(vec![format!(
            "the scorer package has no public function `{function}`"
        )]));
    }
    let hash = program
        .packages
        .iter()
        .find(|p| p.name == name)
        .map_or([0; 32], |p| p.closure_hash);
    let prepared = crate::prepare(&program).map_err(|e| RunError::Lower(e.to_string()))?;
    let entry = prepared.find(&entry_module, function).ok_or_else(|| {
        RunError::Diagnostics(vec![format!("no scorer function `{function}`")])
    })?;
    Ok(Scorer {
        program: prepared,
        entry,
        path: path.to_owned(),
        function: function.to_owned(),
        hash,
    })
}
