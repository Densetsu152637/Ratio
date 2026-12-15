//! The suite file and the task file, parsed.

use std::sync::Arc;

use crate::frame::Caps;
use crate::value::Value;
use crate::{Entry, Prepared};

use super::json::{float_at, get, json_text, members, parse_json, str_at, uint_at};

/// The most runs a suite repeats each task.
pub const MAX_RUNS: u32 = 20;

/// Which entry a run starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    /// A conversation turn: the task's text is the turn's message (`@turn`).
    Turn,
    /// A headless task: the task's text is the brief (`@task`).
    Task,
}

/// How runs are scored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScorerSpec {
    /// The mean of the run's own `eval.score`s (the report says so).
    OwnScores,
    /// `<path>#<function>`: a public function of a separate package, the path relative to the
    /// suite file.
    Package {
        /// The scorer package's path, relative to the suite file.
        path: String,
        /// The scorer's public function.
        function: String,
    },
}

/// A parsed suite file.
#[derive(Clone, Debug)]
pub struct Suite {
    /// The suite's name.
    pub name: String,
    /// Which entry each run starts.
    pub entry: EntryKind,
    /// The task file, relative to the suite file.
    pub tasks: String,
    /// How many times each task is run.
    pub runs: u32,
    /// How runs are scored.
    pub scorer: ScorerSpec,
    /// The score a run needs to pass.
    pub pass_at: f64,
    /// The step limit of a run, when the suite sets one.
    pub steps: Option<u64>,
    /// The budget each run's scope holds.
    pub budget: Caps,
    /// `limits` and `budget` as canonical JSON (what comparison checks).
    pub limits_text: String,
    /// The `budget` field as canonical JSON.
    pub budget_text: String,
}

pub(super) fn money(text: &str) -> Option<u64> {
    let t = text.strip_prefix('$')?;
    let (whole, frac) = t.split_once('.').unwrap_or((t, ""));
    if whole.is_empty()
        || frac.len() > 6
        || !(whole.bytes().chain(frac.bytes())).all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let micro = format!("{frac:0<6}").parse::<u64>().ok()?;
    whole
        .parse::<u64>()
        .ok()?
        .checked_mul(1_000_000)?
        .checked_add(micro)
}

impl Suite {
    /// Reads a suite file.
    ///
    /// # Errors
    ///
    /// What is wrong with it, naming the field.
    pub fn parse(text: &str) -> Result<Suite, String> {
        let j = parse_json(text).map_err(|e| format!("not JSON: {e}"))?;
        let Some(fields) = members(&j) else {
            return Err("a suite is a JSON object".to_owned());
        };
        for (k, _) in fields {
            let k = k.as_text().unwrap_or_default();
            if !matches!(
                k,
                "suite" | "entry" | "tasks" | "runs" | "scorer" | "pass_at" | "limits" | "budget"
            ) {
                return Err(format!("unknown field `{k}`"));
            }
        }
        let string = |k: &str| {
            str_at(&j, k)
                .map(str::to_owned)
                .ok_or_else(|| format!("`{k}` must be a string"))
        };
        let entry = match string("entry")?.as_str() {
            "turn" => EntryKind::Turn,
            "task" => EntryKind::Task,
            _ => return Err("`entry` must be \"turn\" or \"task\"".to_owned()),
        };
        let runs = uint_at(&j, "runs")
            .and_then(|r| u32::try_from(r).ok())
            .filter(|r| (1..=MAX_RUNS).contains(r))
            .ok_or_else(|| format!("`runs` must be 1 to {MAX_RUNS}"))?;
        let scorer = parse_scorer(&string("scorer")?)?;
        let pass_at = float_at(&j, "pass_at")
            .filter(|p| (0.0..=1.0).contains(p))
            .ok_or("`pass_at` must be a number in 0..1")?;
        let (steps, limits_text) = parse_limits(&j)?;
        let (budget, budget_text) = parse_budget(&j)?;
        Ok(Suite {
            name: string("suite")?,
            entry,
            tasks: string("tasks")?,
            runs,
            scorer,
            pass_at,
            steps,
            budget,
            limits_text,
            budget_text,
        })
    }
}

/// The scorer field: `"self"` or `"<path>#<function>"`.
fn parse_scorer(field: &str) -> Result<ScorerSpec, String> {
    match field {
        "self" => Ok(ScorerSpec::OwnScores),
        s => {
            let (path, function) = s
                .rsplit_once('#')
                .filter(|(p, f)| !p.is_empty() && !f.is_empty())
                .ok_or("`scorer` must be \"<path>#<function>\" or \"self\"")?;
            Ok(ScorerSpec::Package {
                path: path.to_owned(),
                function: function.to_owned(),
            })
        }
    }
}

/// The `limits` field: the step limit, if any, and the field as canonical JSON text.
fn parse_limits(j: &Value) -> Result<(Option<u64>, String), String> {
    let Some(l) = get(j, "limits") else {
        return Ok((None, "{}".to_owned()));
    };
    let Some(e) = members(l) else {
        return Err("`limits` must be an object".to_owned());
    };
    for (k, _) in e {
        if k.as_text() != Some("steps") {
            return Err(format!(
                "unknown limit `{}`",
                k.as_text().unwrap_or_default()
            ));
        }
    }
    let steps = uint_at(l, "steps");
    match steps {
        Some(n) => Ok((steps, format!("{{\"steps\":{n}}}"))),
        None if e.is_empty() => Ok((steps, "{}".to_owned())),
        None => Err("`limits.steps` must be a whole number".to_owned()),
    }
}

/// The `budget` field: the caps it sets and the field as canonical JSON text.
fn parse_budget(j: &Value) -> Result<(Caps, String), String> {
    let mut budget = Caps::NONE;
    let Some(b) = get(j, "budget") else {
        return Ok((budget, "{}".to_owned()));
    };
    let Some(e) = members(b) else {
        return Err("`budget` must be an object".to_owned());
    };
    for (k, _) in e {
        match k.as_text().unwrap_or_default() {
            "cost" => {
                budget.cost = Some(
                    str_at(b, "cost")
                        .and_then(money)
                        .ok_or("`budget.cost` must be money, as \"$2.00\"")?,
                );
            }
            "tokens" => {
                budget.tokens =
                    Some(uint_at(b, "tokens").ok_or("`budget.tokens` must be a whole number")?);
            }
            other => return Err(format!("unknown budget `{other}`")),
        }
    }
    let mut parts = Vec::new();
    if let Some(c) = budget.cost {
        parts.push(format!("\"cost\":{c}"));
    }
    if let Some(t) = budget.tokens {
        parts.push(format!("\"tokens\":{t}"));
    }
    Ok((budget, format!("{{{}}}", parts.join(","))))
}

/// One task of a task file.
#[derive(Clone, Debug)]
pub struct Task {
    /// The task's id.
    pub id: String,
    /// The task's text: the turn's message or the brief.
    pub text: String,
    /// `ratio_fixtures`, by name, each as JSON text.
    pub fixtures: Vec<(String, String)>,
    /// `expected`, as JSON text.
    pub expected: Option<String>,
    /// The line, as JSON text.
    pub raw: String,
}

/// Reads a task file (JSON Lines), in id order.
///
/// # Errors
///
/// A line that is not a task object, a missing `id` or `text`, an id given twice, or no task at all
/// (a report over no tasks would pass vacuously).
pub fn parse_tasks(text: &str) -> Result<Vec<Task>, String> {
    let mut out: Vec<Task> = Vec::new();
    for (n, line) in text.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let j = parse_json(line).map_err(|e| format!("line {}: {e}", n + 1))?;
        let id = str_at(&j, "id")
            .ok_or_else(|| format!("line {}: a task needs a string `id`", n + 1))?
            .to_owned();
        let text = str_at(&j, "text")
            .ok_or_else(|| format!("line {}: a task needs a string `text`", n + 1))?
            .to_owned();
        let fixtures = match get(&j, "ratio_fixtures") {
            None => Vec::new(),
            Some(f) => members(f)
                .ok_or_else(|| format!("line {}: `ratio_fixtures` must be an object", n + 1))?
                .iter()
                .map(|(k, v)| (k.as_text().unwrap_or_default().to_owned(), json_text(v)))
                .collect(),
        };
        out.push(Task {
            id,
            text,
            fixtures,
            expected: get(&j, "expected").map(json_text),
            raw: json_text(&j),
        });
    }
    if out.is_empty() {
        return Err("the task file has no tasks".to_owned());
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    if let Some(w) = out.windows(2).find(|w| w[0].id == w[1].id) {
        return Err(format!("the task id `{}` is given twice", w[0].id));
    }
    Ok(out)
}

/// A scorer, prepared: its program, its function and the closure hash it is pinned by.
#[derive(Clone)]
pub struct Scorer {
    /// The scorer's prepared program.
    pub program: Arc<Prepared>,
    /// The scorer function's entry in that program.
    pub entry: Entry,
    /// The scorer package's path.
    pub path: String,
    /// The scorer's function name.
    pub function: String,
    /// The scorer's closure hash.
    pub hash: [u8; 32],
}
