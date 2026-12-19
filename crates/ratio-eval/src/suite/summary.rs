//! What a comparison reads of a report.

use super::json::{get, items_of, json_text, node, parse_json, str_at, uint_at};
use super::stats::f;

/// What a comparison reads of a report.
#[derive(Clone, Debug)]
pub struct Summary {
    /// `sha256` of the task file's bytes.
    pub task_set: String,
    /// The scorer, as the report names it.
    pub scorer: String,
    /// The scorer's closure hash, when it has one.
    pub scorer_hash: Option<String>,
    /// How many times each task was run.
    pub runs: u64,
    /// The pass threshold, as the report writes it.
    pub pass_at: String,
    /// The suite's `limits`, as canonical JSON.
    pub limits: String,
    /// The suite's `budget`, as canonical JSON.
    pub budget: String,
    /// Per task, in id order: id, runs passing, runs, mean cost, mean tokens.
    pub tasks: Vec<(String, u64, u64, f64, f64)>,
    /// `sha256` of the report's text without its wall times.
    pub digest: [u8; 32],
}

impl Summary {
    /// `self` for the run's own scores, else `package`: what a comparison checks of the scorer
    /// besides its function and hash (the path's spelling is not part of the scorer).
    pub(super) fn scorer_kind(&self) -> &'static str {
        if self.scorer == "self" {
            "self"
        } else {
            "package"
        }
    }

    /// The scorer's function name (the hash covers the package, not which function of it).
    pub(super) fn scorer_function(&self) -> &str {
        self.scorer.rsplit_once('#').map_or("", |(_, f)| f)
    }

    pub(super) fn hash_text(&self) -> String {
        self.scorer_hash.clone().unwrap_or_default()
    }

    /// The summary of a report written by [`SuiteReport::to_json`](super::SuiteReport::to_json).
    ///
    /// # Errors
    ///
    /// When the text is not such a report.
    pub fn parse(text: &str) -> Result<Summary, String> {
        let j = parse_json(text.trim()).map_err(|e| format!("not a report: {e}"))?;
        let s = |k: &str| {
            str_at(&j, k)
                .map(str::to_owned)
                .ok_or_else(|| format!("no `{k}`"))
        };
        let tasks = get(&j, "tasks")
            .and_then(items_of)
            .ok_or("no `tasks` list")?;
        let mut out = Vec::with_capacity(tasks.len());
        for t in &tasks {
            let id = str_at(t, "id").ok_or("a task without an id")?.to_owned();
            let runs = get(t, "runs")
                .and_then(items_of)
                .ok_or_else(|| format!("task `{id}` has no runs"))?;
            let n = runs.len() as u64;
            let passing = runs
                .iter()
                .filter(|r| {
                    matches!(
                        get(r, "pass").and_then(node),
                        Some(crate::value::Json::Bool(true))
                    )
                })
                .count() as u64;
            let mean = |keys: &[&str]| {
                let total: u64 = runs
                    .iter()
                    .map(|r| keys.iter().filter_map(|k| uint_at(r, k)).sum::<u64>())
                    .sum();
                f(total) / f(n.max(1))
            };
            out.push((id, passing, n, mean(&["cost"]), mean(&["tokens"])));
        }
        // The digest is over the form without wall times, as the report's own.
        let digest = ratio_check::sha256(strip_walls(text.trim()).as_bytes());
        Ok(Summary {
            task_set: s("task_set")?,
            scorer: s("scorer")?,
            scorer_hash: str_at(&j, "scorer_hash").map(str::to_owned),
            runs: uint_at(&j, "runs").ok_or("no `runs`")?,
            pass_at: get(&j, "pass_at").map(json_text).ok_or("no `pass_at`")?,
            limits: get(&j, "limits").map(json_text).unwrap_or_default(),
            budget: get(&j, "budget").map(json_text).unwrap_or_default(),
            tasks: out,
            digest,
        })
    }
}

/// A report's text without its wall-time fields.
pub(super) fn strip_walls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(",\"wall_") {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after.find(':').map_or(after.len(), |c| {
            c + 1
                + after[c + 1..]
                    .bytes()
                    .take_while(u8::is_ascii_digit)
                    .count()
        });
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}
