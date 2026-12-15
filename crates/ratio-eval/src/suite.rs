//! Scored suites and baseline comparisons: a package run over a task set, each
//! run scored by an independent scorer, aggregated into a report whose numbers are formatted
//! deterministically, and two reports compared task by task.
//!
//! **The suite file** (JSON): `{ suite, entry: "turn" | "task", tasks, runs (1 to 20), scorer:
//! "<path>#<function>" | "self", pass_at, limits?: { steps }, budget?: { cost, tokens } }`.
//! `tasks` names a JSON Lines file of `{ id, text, ratio_fixtures?, expected? }`. A run is the
//! package's `@turn` entry with the task's text as the turn's message, or its `@task` entry with
//! it as the brief, against a host per run ([`RunHost`]): the testing host answering from the
//! task's `ratio_fixtures.model` (a `[ScriptedReply]`), or a recorded tape replayed strictly.
//!
//! **The scorer** is a public `fn(task: EvalTask, run: RunRecord) -> Float` of a separate
//! package, pinned in the report by its closure hash, so the harness under test cannot grade
//! itself; `"self"` explicitly uses the mean of the run's own `eval.score`s instead. It runs in
//! its own frame (no tools, `sees` empty), its model calls charged to a scoring ledger reported
//! apart. A score outside 0..1 or `NaN` makes the run an error.
//!
//! **The report**: per run its score, `pass` (score ≥ `pass_at`), tokens, cost, calls, steps,
//! wall time and error or stop reason; per suite the pass rate (the mean over tasks of each
//! task's passing share) with a Wilson 95 % interval over tasks × runs, the share of tasks
//! passing in every run, mean and median tokens and cost per task, cost per passing run, and
//! p50 and p90 wall time. Tasks are in id order, runs in index order; the same tapes give the
//! same report apart from wall times ([`SuiteReport::to_json`] with `walls: false`).
//!
//! **Comparison** ([`compare`]): only reports with the same task set, scorer, `runs`,
//! `pass_at`, `limits` and `budget`. A task passes when strictly more than half its runs pass
//! (a tie does not). The result lists the tasks improved, regressed and unchanged, the exact
//! two-sided sign test on the discordant tasks, and the ratios of mean cost and mean tokens with
//! a paired bootstrap 95 % interval (10,000 resamples, seeded from the two reports' digests). It
//! reports numbers, never a verdict.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use crate::frame::{Caps, FrameOrigin, Scope, Sees, Session, ToolSet};
use crate::host::Host;
use crate::machine::Outcome;
use crate::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use crate::testing::{Counted, HeadlessTask, RunNotes, TestFiles, TestingHost};
use crate::value::{Repr, Value};
use crate::{CancelToken, Entry, Limits, Prepared};

/// The most runs a suite repeats each task.
pub const MAX_RUNS: u32 = 20;

/// The bootstrap's resamples.
pub const RESAMPLES: u32 = 10_000;

/// The redaction key of suite tapes.
const TAPE_KEY: [u8; 32] = [0x5c; 32];

/// The 97.5th percentile of the standard normal distribution.
const Z: f64 = 1.959_963_984_540_054;

// ---- JSON (with floats: the value parser, not the tape's) ----

fn parse_json(text: &str) -> Result<Value, String> {
    crate::json::parse(&crate::Heap::unmetered(), text, crate::Labels::NONE).map_err(|f| match f {
        crate::value::Fault::Invalid(m) => m,
        _ => "too large or nested too deeply".to_owned(),
    })
}

fn node(v: &Value) -> Option<&crate::value::Json> {
    match &v.repr {
        Repr::Json(j) => Some(&j.node),
        _ => None,
    }
}

fn members(v: &Value) -> Option<&[(Value, Value)]> {
    match node(v)? {
        crate::value::Json::Object(e) => Some(e),
        _ => None,
    }
}

fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    members(v)?
        .iter()
        .find(|(k, _)| k.as_text() == Some(key))
        .map(|(_, v)| v)
}

fn text_of(v: &Value) -> Option<&str> {
    match node(v)? {
        crate::value::Json::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    get(v, key).and_then(text_of)
}

fn uint_at(v: &Value, key: &str) -> Option<u64> {
    match node(get(v, key)?)? {
        crate::value::Json::Int(i) => u64::try_from(*i).ok(),
        _ => None,
    }
}

fn float_at(v: &Value, key: &str) -> Option<f64> {
    match node(get(v, key)?)? {
        #[allow(
            clippy::cast_precision_loss,
            reason = "a small integer written as a number"
        )]
        crate::value::Json::Int(i) => Some(*i as f64),
        crate::value::Json::Float(x) => Some(*x),
        _ => None,
    }
}

fn items_of(v: &Value) -> Option<Vec<Value>> {
    match node(v)? {
        crate::value::Json::Array(_) => v.elements(),
        _ => None,
    }
}

/// A JSON value's compact text, members in document order.
fn json_text(v: &Value) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Value, out: &mut String) {
    use crate::value::Json;
    match node(v) {
        None | Some(Json::Null) => out.push_str("null"),
        Some(Json::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        Some(Json::Int(i)) => {
            let _ = write!(out, "{i}");
        }
        Some(Json::Float(x)) => crate::json::number(*x, out),
        Some(Json::Str(s)) => crate::json::quote(s.as_str(), out),
        Some(Json::Array(_)) => {
            out.push('[');
            for (i, x) in v.elements().unwrap_or_default().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(x, out);
            }
            out.push(']');
        }
        Some(Json::Object(e)) => {
            out.push('{');
            for (i, (k, x)) in e.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                crate::json::quote(k.as_text().unwrap_or_default(), out);
                out.push(':');
                write_json(x, out);
            }
            out.push('}');
        }
    }
}

/// Which entry a run starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Turn,
    Task,
}

/// How runs are scored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScorerSpec {
    /// The mean of the run's own `eval.score`s (the report says so).
    OwnScores,
    /// `<path>#<function>`: a public function of a separate package, the path relative to the
    /// suite file.
    Package { path: String, function: String },
}

/// A parsed suite file.
#[derive(Clone, Debug)]
pub struct Suite {
    pub name: String,
    pub entry: EntryKind,
    /// The task file, relative to the suite file.
    pub tasks: String,
    pub runs: u32,
    pub scorer: ScorerSpec,
    pub pass_at: f64,
    pub steps: Option<u64>,
    pub budget: Caps,
    /// `limits` and `budget` as canonical JSON (what comparison checks).
    pub limits_text: String,
    pub budget_text: String,
}

fn money(text: &str) -> Option<u64> {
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
    #[allow(
        clippy::too_many_lines,
        reason = "reads every field of the suite file, naming the field on error"
    )]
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
        let scorer = match string("scorer")?.as_str() {
            "self" => ScorerSpec::OwnScores,
            s => {
                let (path, function) = s
                    .rsplit_once('#')
                    .filter(|(p, f)| !p.is_empty() && !f.is_empty())
                    .ok_or("`scorer` must be \"<path>#<function>\" or \"self\"")?;
                ScorerSpec::Package {
                    path: path.to_owned(),
                    function: function.to_owned(),
                }
            }
        };
        let pass_at = float_at(&j, "pass_at")
            .filter(|p| (0.0..=1.0).contains(p))
            .ok_or("`pass_at` must be a number in 0..1")?;
        let mut steps = None;
        let limits_text = match get(&j, "limits") {
            None => "{}".to_owned(),
            Some(l) => {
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
                steps = uint_at(l, "steps");
                match steps {
                    Some(n) => format!("{{\"steps\":{n}}}"),
                    None if e.is_empty() => "{}".to_owned(),
                    None => return Err("`limits.steps` must be a whole number".to_owned()),
                }
            }
        };
        let mut budget = Caps::NONE;
        let budget_text = match get(&j, "budget") {
            None => "{}".to_owned(),
            Some(b) => {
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
                            budget.tokens = Some(
                                uint_at(b, "tokens")
                                    .ok_or("`budget.tokens` must be a whole number")?,
                            );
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
                format!("{{{}}}", parts.join(","))
            }
        };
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

/// One task of a task file.
#[derive(Clone, Debug)]
pub struct Task {
    pub id: String,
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
    pub program: Arc<Prepared>,
    pub entry: Entry,
    pub path: String,
    pub function: String,
    pub hash: [u8; 32],
}

/// A run's recorded tape, by task id and run index (`None` when there is none).
pub type Tapes = Arc<dyn Fn(&str, u32) -> Option<String> + Send + Sync>;

/// Where each run's host answers from.
#[derive(Clone)]
#[non_exhaustive]
pub enum RunHost {
    /// The testing host, from the task's `ratio_fixtures.model`; with `keep`, each run's tape is
    /// returned in its result.
    Scripted { keep: bool },
    /// Recorded tapes, replayed strictly: `tapes(task id, run index)` gives each one's text.
    Replay(Tapes),
    /// A host of the caller's own, one per run (a live engine's).
    ///
    /// `run` makes its runs **one at a time**, in task id then run index order, and calls `make`
    /// once for each, just before the run starts. An engine that wants parallel runs builds the
    /// `RunResult`s itself (that is not supported through this variant yet).
    ///
    /// Ratio builds the run's `Session` itself, with the scope of [`LiveRun::scope`] and the root
    /// `turn`: the host cannot widen the scope or the budget, which Ratio's ledgers enforce. Ratio
    /// records the run's tape over the host, so usage is read as for the scripted path, and
    /// captures the run's `eval.score`, `eval.label` and `eval.expect` calls as the program makes
    /// them, so a host cannot forge them. It does everything else itself too: the entry's
    /// argument, the outcome, the scoring and the report. With `keep`, each run's tape is
    /// returned in its result.
    ///
    /// A replay of the tape labels replies by the testing host's source rules, so a live host
    /// whose rules label differently can give a replay report that differs from the live one.
    Live { make: LiveHosts, keep: bool },
}

/// What a live run is: the facts a host needs to set up the run's host, as the scripted path
/// sets up its own.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct LiveRun<'a> {
    /// The suite being run (its name, limits and budget).
    pub suite: &'a Suite,
    /// The task this run answers: its id, text, raw line and `ratio_fixtures`.
    pub task: &'a Task,
    /// The run's index, from 0.
    pub index: u32,
    /// The run's seed: [`run_seed`] of the suite's name, the task's id and `index`.
    pub seed: [u8; 32],
    /// The scope the run's session has: unattended, `sees` only `secrets`, and the suite's
    /// `budget`. Ratio builds the session with it; a host's own records must be within it.
    pub scope: Scope,
    /// The origin of the entry that is about to start. The host must tell its session the entry
    /// has started (for `ScriptedHost`, `start_entry(origin)`), or the entry cannot open its
    /// frame.
    pub origin: FrameOrigin,
}

/// The host a caller gives one live run.
///
/// It answers the whole host contract, including the headless task's operations: `eval.task`
/// (an `EvalTask` of the task's `id`, `text` and `raw`), `eval.is_headless` (true) and
/// `eval.fixture` from the task's `ratio_fixtures`. `TestingHost::headless` is the reference.
/// Ratio captures `eval.score`, `eval.label` and `eval.expect` itself, on their way to the host.
pub struct LiveHost {
    /// The host the entry runs against.
    pub host: Arc<dyn Host>,
}

impl LiveHost {
    /// A live run's host.
    #[must_use]
    pub fn new(host: Arc<dyn Host>) -> LiveHost {
        LiveHost { host }
    }
}

/// Makes the host of each live run.
pub type LiveHosts = Arc<dyn Fn(&LiveRun<'_>) -> Result<LiveHost, String> + Send + Sync>;

impl std::fmt::Debug for RunHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunHost::Scripted { keep } => write!(f, "Scripted {{ keep: {keep} }}"),
            RunHost::Replay(_) => f.write_str("Replay"),
            RunHost::Live { keep, .. } => write!(f, "Live {{ keep: {keep} }}"),
        }
    }
}

/// One run's result.
#[derive(Clone, Debug, Default)]
pub struct RunResult {
    pub index: u32,
    pub score: Option<f64>,
    pub pass: bool,
    /// Tokens, input and output together, as the run's tape completes them (a tape keeps no
    /// split, so a replay reports what the recording did).
    pub tokens: u64,
    pub cost: u64,
    pub model_calls: u64,
    pub tool_calls: u64,
    pub steps: u64,
    pub wall_ms: u64,
    /// The error kind, or why the run counts as an error (a bad score).
    pub error: Option<String>,
    /// The reply's status when it is not `done`.
    pub stop: Option<String>,
    /// The reply's text, or `[secret: <digest>]` for a labelled reply (the substitution the
    /// daemon makes in everything it sends a client): a report never holds a secret.
    pub reply: String,
    /// What the scorer used: model calls, tokens and cost.
    pub scoring: (u64, u64, u64),
    pub tape: Option<String>,
}

/// One task's runs.
#[derive(Clone, Debug)]
pub struct TaskResult {
    pub id: String,
    pub runs: Vec<RunResult>,
}

impl TaskResult {
    /// How many of its runs passed.
    #[must_use]
    pub fn passing(&self) -> usize {
        self.runs.iter().filter(|r| r.pass).count()
    }

    fn mean(&self, f: impl Fn(&RunResult) -> u64) -> f64 {
        #[allow(clippy::cast_precision_loss, reason = "counts far below 2^53")]
        let total = self.runs.iter().map(&f).sum::<u64>() as f64;
        #[allow(clippy::cast_precision_loss, reason = "at most 20 runs")]
        let n = self.runs.len().max(1) as f64;
        total / n
    }
}

/// A suite's report.
#[derive(Clone, Debug)]
pub struct SuiteReport {
    pub suite: String,
    pub package: String,
    pub package_hash: String,
    /// `self`, or `<path>#<function>` with the scorer's closure hash.
    pub scorer: String,
    pub scorer_hash: Option<String>,
    /// `sha256` of the task file's bytes.
    pub task_set: String,
    pub runs: u32,
    pub pass_at: f64,
    pub limits: String,
    pub budget: String,
    pub tasks: Vec<TaskResult>,
}

/// A suite's figures: what [`SuiteReport::to_json`] puts in `summary`, and more.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    /// Runs in all, and how many passed.
    pub runs: u64,
    pub passes: u64,
    /// The Wilson 95 % interval of `passes` of `runs`.
    pub wilson: (f64, f64),
    /// The share of tasks passing in every run.
    pub all_runs: f64,
    pub mean_tokens: f64,
    pub median_tokens: f64,
    pub mean_cost: f64,
    pub median_cost: f64,
    /// Total cost over passing runs (NaN when none passed).
    pub cost_per_pass: f64,
    /// What the scorer used in all: model calls, tokens and cost.
    pub scoring: (u64, u64, u64),
    pub wall_p50: u64,
    pub wall_p90: u64,
}

/// A float as the report writes it: 6 decimals, never `-0`.
fn num(x: f64) -> String {
    if x.is_nan() {
        return "null".to_owned();
    }
    let s = format!("{x:.6}");
    if s == "-0.000000" {
        "0.000000".to_owned()
    } else {
        s
    }
}

fn quote(s: &str) -> String {
    let mut out = String::new();
    crate::json::quote(s, &mut out);
    out
}

#[allow(
    clippy::cast_precision_loss,
    reason = "counts and micro-units far below 2^53"
)]
fn f(x: u64) -> f64 {
    x as f64
}

fn median(mut xs: Vec<f64>) -> f64 {
    if xs.is_empty() {
        return f64::NAN;
    }
    xs.sort_by(f64::total_cmp);
    let n = xs.len();
    if n % 2 == 1 {
        xs[n / 2]
    } else {
        f64::midpoint(xs[n / 2 - 1], xs[n / 2])
    }
}

/// The nearest-rank percentile `p` (0..100) of `xs`.
fn percentile(mut xs: Vec<u64>, p: u64) -> u64 {
    if xs.is_empty() {
        return 0;
    }
    xs.sort_unstable();
    let n = xs.len() as u64;
    let rank = (p * n).div_ceil(100).max(1);
    xs[usize::try_from(rank - 1).unwrap_or(0).min(xs.len() - 1)]
}

/// The Wilson score interval at 95 % for `k` successes of `n`.
#[must_use]
pub fn wilson(k: u64, n: u64) -> (f64, f64) {
    if n == 0 {
        return (0.0, 1.0);
    }
    let (k, n) = (f(k), f(n));
    let p = k / n;
    let z2 = Z * Z;
    let denom = 1.0 + z2 / n;
    let centre = (p + z2 / (2.0 * n)) / denom;
    let half = Z * (p * (1.0 - p) / n + z2 / (4.0 * n * n)).sqrt() / denom;
    ((centre - half).max(0.0), (centre + half).min(1.0))
}

impl SuiteReport {
    /// The pass rate: the mean over tasks of each task's passing share.
    #[must_use]
    pub fn pass_rate(&self) -> f64 {
        if self.tasks.is_empty() {
            return 0.0;
        }
        let shares: f64 = self
            .tasks
            .iter()
            .map(|t| f(t.passing() as u64) / f(t.runs.len().max(1) as u64))
            .sum();
        shares / f(self.tasks.len() as u64)
    }

    /// The report as JSON, one object; `walls: false` leaves the wall times out (what the same
    /// tapes give byte for byte).
    #[must_use]
    pub fn to_json(&self, walls: bool) -> String {
        let mut o = format!(
            "{{\"suite\":{},\"package\":{},\"package_hash\":{},\"scorer\":{}",
            quote(&self.suite),
            quote(&self.package),
            quote(&self.package_hash),
            quote(&self.scorer)
        );
        if let Some(h) = &self.scorer_hash {
            let _ = write!(o, ",\"scorer_hash\":{}", quote(h));
        }
        let _ = write!(
            o,
            ",\"task_set\":{},\"runs\":{},\"pass_at\":{},\"limits\":{},\"budget\":{},\"tasks\":[",
            quote(&self.task_set),
            self.runs,
            num(self.pass_at),
            self.limits,
            self.budget
        );
        for (i, t) in self.tasks.iter().enumerate() {
            if i > 0 {
                o.push(',');
            }
            let _ = write!(
                o,
                "{{\"id\":{},\"passing\":{},\"runs\":[",
                quote(&t.id),
                t.passing()
            );
            for (j, r) in t.runs.iter().enumerate() {
                if j > 0 {
                    o.push(',');
                }
                let _ = write!(
                    o,
                    "{{\"index\":{},\"score\":{},\"pass\":{},\"tokens\":{},\"cost\":{},\"model_calls\":{},\"tool_calls\":{},\"steps\":{}",
                    r.index,
                    r.score.map_or_else(|| "null".to_owned(), num),
                    r.pass,
                    r.tokens,
                    r.cost,
                    r.model_calls,
                    r.tool_calls,
                    r.steps
                );
                if walls {
                    let _ = write!(o, ",\"wall_ms\":{}", r.wall_ms);
                }
                let _ = write!(o, ",\"reply\":{}", quote(&r.reply));
                if let Some(e) = &r.error {
                    let _ = write!(o, ",\"error\":{}", quote(e));
                }
                if let Some(s) = &r.stop {
                    let _ = write!(o, ",\"stop\":{}", quote(s));
                }
                let _ = write!(
                    o,
                    ",\"scoring\":{{\"model_calls\":{},\"tokens\":{},\"cost\":{}}}}}",
                    r.scoring.0, r.scoring.1, r.scoring.2
                );
            }
            o.push_str("]}");
        }
        let st = self.stats();
        let _ = write!(
            o,
            "],\"summary\":{{\"pass_rate\":{},\"wilson\":[{},{}],\"all_runs\":{},\"mean_tokens\":{},\"median_tokens\":{},\"mean_cost\":{},\"median_cost\":{},\"cost_per_pass\":{}",
            num(self.pass_rate()),
            num(st.wilson.0),
            num(st.wilson.1),
            num(st.all_runs),
            num(st.mean_tokens),
            num(st.median_tokens),
            num(st.mean_cost),
            num(st.median_cost),
            num(st.cost_per_pass)
        );
        if walls {
            let _ = write!(
                o,
                ",\"wall_p50_ms\":{},\"wall_p90_ms\":{}",
                st.wall_p50, st.wall_p90
            );
        }
        o.push_str("}}");
        o
    }

    /// The suite's figures, the same for the JSON and the text report.
    #[must_use]
    pub fn stats(&self) -> Stats {
        let runs: Vec<&RunResult> = self.tasks.iter().flat_map(|t| &t.runs).collect();
        let passes = runs.iter().filter(|r| r.pass).count() as u64;
        let every = self
            .tasks
            .iter()
            .filter(|t| !t.runs.is_empty() && t.passing() == t.runs.len())
            .count();
        let tokens: Vec<f64> = self.tasks.iter().map(|t| t.mean(|r| r.tokens)).collect();
        let costs: Vec<f64> = self.tasks.iter().map(|t| t.mean(|r| r.cost)).collect();
        let n = f(self.tasks.len().max(1) as u64);
        let total_cost: u64 = runs.iter().map(|r| r.cost).sum();
        let walls: Vec<u64> = runs.iter().map(|r| r.wall_ms).collect();
        Stats {
            runs: runs.len() as u64,
            passes,
            wilson: wilson(passes, runs.len() as u64),
            all_runs: f(every as u64) / n,
            mean_tokens: tokens.iter().sum::<f64>() / n,
            median_tokens: median(tokens),
            mean_cost: costs.iter().sum::<f64>() / n,
            median_cost: median(costs),
            cost_per_pass: if passes == 0 {
                f64::NAN
            } else {
                f(total_cost) / f(passes)
            },
            scoring: runs.iter().fold((0, 0, 0), |a, r| {
                (a.0 + r.scoring.0, a.1 + r.scoring.1, a.2 + r.scoring.2)
            }),
            wall_p50: percentile(walls.clone(), 50),
            wall_p90: percentile(walls, 90),
        }
    }

    /// The report as text for a person: per task its runs, then the suite's figures, every
    /// number formatted as in [`SuiteReport::to_json`]. `clean` makes an untrusted string (a
    /// task id, an error) safe to show; `walls: false` leaves the wall times out.
    #[must_use]
    pub fn to_text(&self, walls: bool, clean: &dyn Fn(&str) -> String) -> String {
        let mut o = String::new();
        let _ = writeln!(
            o,
            "suite {}: package {}, scorer {}{}",
            clean(&self.suite),
            clean(&self.package),
            clean(&self.scorer),
            match (&self.scorer_hash, self.scorer == "self") {
                (Some(h), _) => format!(" (hash {h})"),
                (None, true) =>
                    " (the run's own `eval.score`s, not an independent scorer)".to_owned(),
                (None, false) => String::new(),
            }
        );
        let _ = writeln!(
            o,
            "task set {}, {} run(s) per task, pass at {}",
            self.task_set,
            self.runs,
            num(self.pass_at)
        );
        for t in &self.tasks {
            let _ = writeln!(
                o,
                "task {}: {}/{} runs passed",
                clean(&t.id),
                t.passing(),
                t.runs.len()
            );
            for r in &t.runs {
                let _ = write!(
                    o,
                    "  run {}: score {}, {}, tokens {}, cost {}, model calls {}, tool calls {}, steps {}",
                    r.index,
                    r.score.map_or_else(|| "none".to_owned(), num),
                    if r.pass { "pass" } else { "fail" },
                    r.tokens,
                    r.cost,
                    r.model_calls,
                    r.tool_calls,
                    r.steps
                );
                if walls {
                    let _ = write!(o, ", wall {} ms", r.wall_ms);
                }
                if let Some(e) = &r.error {
                    let _ = write!(o, ", error {}", clean(e));
                }
                if let Some(s) = &r.stop {
                    let _ = write!(o, ", stopped {}", clean(s));
                }
                o.push('\n');
            }
        }
        let st = self.stats();
        let _ = writeln!(
            o,
            "pass rate {} (Wilson 95 % interval {} to {}, {} of {} runs passed)",
            num(self.pass_rate()),
            num(st.wilson.0),
            num(st.wilson.1),
            st.passes,
            st.runs
        );
        let _ = writeln!(
            o,
            "tasks passing in every run {}; tokens per task: mean {}, median {}",
            num(st.all_runs),
            num(st.mean_tokens),
            num(st.median_tokens)
        );
        let _ = writeln!(
            o,
            "cost per task (micro-units): mean {}, median {}; cost per passing run {}",
            num(st.mean_cost),
            num(st.median_cost),
            num(st.cost_per_pass)
        );
        if walls {
            let _ = writeln!(
                o,
                "wall time: p50 {} ms, p90 {} ms",
                st.wall_p50, st.wall_p90
            );
        }
        let _ = writeln!(
            o,
            "scoring, apart from the runs: {} model call(s), {} token(s), cost {}",
            st.scoring.0, st.scoring.1, st.scoring.2
        );
        o
    }

    /// The report's digest: `sha256` over its form without wall times.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        ratio_check::sha256(self.to_json(false).as_bytes())
    }
}

/// The session a run starts in: the suite's budget, unattended, and `sees` only `secrets`, as
/// a test's.
fn run_scope(budget: Caps) -> Scope {
    let mut scope = Scope::session();
    scope.attended = false;
    scope.budget = budget;
    scope.sees = Sees::NONE.with(crate::frame::SeesItem::Secrets);
    scope
}

/// The entry `kind` of the package `package` in `p`: its origin and item.
fn entry_of(
    p: &Prepared,
    package: &str,
    kind: EntryKind,
) -> Result<(Entry, u32, FrameOrigin), String> {
    let want = match kind {
        EntryKind::Turn => "turn",
        EntryKind::Task => "task",
    };
    let mut found = p
        .signatures
        .iter()
        .filter(|(_, s)| s.entry.as_deref() == Some(want))
        .filter_map(|(&item, s)| {
            let module = p.modules.get(s.item.module as usize)?;
            (&*module.0 == package).then_some((item, s))
        })
        .collect::<Vec<_>>();
    found.sort_by_key(|(item, _)| *item);
    let (item, sig) = found
        .first()
        .ok_or_else(|| format!("the package has no `@{want}` entry"))?;
    let param = sig
        .params
        .first()
        .map(|(_, t, _)| *t)
        .ok_or_else(|| format!("the `@{want}` entry takes no input"))?;
    let crate::prepare::PItemKind::Func(func) = p.items[*item as usize].kind else {
        return Err(format!("the `@{want}` entry is not a harness"));
    };
    let FrameOrigin::Harness {
        package,
        entry_hash,
        key,
    } = p.harness_origin(func)
    else {
        return Err("no entry origin".to_owned());
    };
    Ok((
        Entry(*item),
        param,
        FrameOrigin::Entry {
            package,
            entry_hash,
            key,
        },
    ))
}

/// The entry's argument for `task`: the turn's message, or the task's brief.
fn entry_arg(p: &Prepared, kind: EntryKind, ty: u32, task: &Task) -> Result<Value, String> {
    let mut text = String::new();
    crate::json::quote(&task.text, &mut text);
    let mut title = String::new();
    crate::json::quote(&task.id, &mut title);
    let json = match kind {
        EntryKind::Turn => format!(
            "{{\"message\":{text},\"payloads\":[],\"attachments\":[],\"index\":0,\"resumed\":false}}"
        ),
        EntryKind::Task => format!(
            "{{\"brief\":{text},\"title\":{title},\"access\":\"read\",\"follow_up\":false}}"
        ),
    };
    let heap = crate::Heap::unmetered();
    let j = crate::json::parse(&heap, &json, crate::Labels::NONE)
        .map_err(|_| "the task's input".to_owned())?;
    match crate::json::decode(p, &heap, &j, ty) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(violations)) => Err(format!(
            "the entry's input does not fit: {}",
            violations.join("; ")
        )),
        Err(_) => Err("the entry's input is too large".to_owned()),
    }
}

/// The seed of a suite run: SHA-256 of `"ratio-suite"`, the suite's name, a zero byte, the
/// task's id and the run's index as four little-endian bytes. It seeds the run's random
/// generators (`ScriptedHost::with_seed`), so a host that seeds its own the same way draws the
/// same numbers a scripted run does.
#[must_use]
pub fn run_seed(suite: &str, task: &str, run: u32) -> [u8; 32] {
    let mut s = b"ratio-suite".to_vec();
    s.extend_from_slice(suite.as_bytes());
    s.push(0);
    s.extend_from_slice(task.as_bytes());
    s.extend_from_slice(&run.to_le_bytes());
    ratio_check::sha256(&s)
}

/// The seed of a task's scorer: [`run_seed`] with the suite name `"score"` and run index 0, so
/// every run of a task is scored from one seed, whatever the suite is called.
#[must_use]
pub fn scorer_seed(task: &str) -> [u8; 32] {
    run_seed("score", task, 0)
}

/// A host that forwards everything to the host under it and, on the way, notes the run's
/// `eval.score`, `eval.label` and `eval.expect` calls that the host answers, so a live run's
/// notes are the program's own calls, as a scripted run's are, never the host's report.
struct NoteHost {
    inner: Arc<dyn Host>,
    notes: std::sync::Mutex<RunNotes>,
}

impl NoteHost {
    fn new(inner: Arc<dyn Host>) -> NoteHost {
        NoteHost {
            inner,
            notes: std::sync::Mutex::new(RunNotes::default()),
        }
    }

    fn notes(&self) -> RunNotes {
        self.notes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn note(&self, op: &crate::host::Operation) {
        let text = |n: &str| {
            op.args
                .iter()
                .find(|(k, _)| &**k == n)
                .and_then(|(_, v)| v.as_text())
                .unwrap_or_default()
                .to_owned()
        };
        let arg = |n: &str| op.args.iter().find(|(k, _)| &**k == n).map(|(_, v)| v);
        let mut notes = self
            .notes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*op.builtin {
            "eval.score" => {
                if let Some(v) = arg("value").and_then(Value::as_float)
                    && (0.0..=1.0).contains(&v)
                {
                    notes.scores.push((text("name"), v));
                }
            }
            "eval.label" => notes.labels.push((text("key"), text("value"))),
            "eval.expect" => {
                let cond = arg("cond").and_then(Value::as_bool).unwrap_or(false);
                notes.expectations.push((text("name"), cond));
            }
            _ => {}
        }
    }
}

impl Host for NoteHost {
    fn generate(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        req: crate::host::ModelRequest,
    ) -> crate::host::HostFuture<Result<crate::host::ModelResponse, crate::host::HostError>> {
        Arc::clone(&self.inner).generate(frame, cx, req)
    }

    fn stream(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        req: crate::host::ModelRequest,
    ) -> Box<dyn crate::host::ModelStream> {
        Arc::clone(&self.inner).stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        texts: Vec<crate::host::Labelled<String>>,
        model: Option<crate::host::ModelRef>,
    ) -> crate::host::HostFuture<Result<Vec<Vec<f32>>, crate::host::HostError>> {
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: Option<crate::host::EffectCtx>,
        model: crate::host::ModelRef,
        what: crate::host::Countable,
    ) -> crate::host::HostFuture<Result<crate::host::TokenCount, crate::host::HostError>> {
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(
        &self,
        frame: &crate::frame::FrameCtx,
        model: &crate::host::ModelRef,
    ) -> Result<crate::host::ModelCard, crate::host::HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        call: crate::host::ToolInvocation,
    ) -> crate::host::HostFuture<Result<crate::host::ToolOutcome, crate::host::HostError>> {
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn tool_class(&self, frame: &crate::frame::FrameCtx, tool: &str) -> crate::host::ToolClass {
        self.inner.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &crate::frame::FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }

    fn source_labels(
        &self,
        frame: &crate::frame::FrameCtx,
        builtin: &str,
        args: &[(Arc<str>, Value)],
    ) -> crate::labels::Labels {
        self.inner.source_labels(frame, builtin, args)
    }

    fn conversation(
        &self,
        frame: &crate::frame::FrameCtx,
        which: crate::host::ConvSelector,
    ) -> Result<crate::host::ConvId, crate::host::HostError> {
        self.inner.conversation(frame, which)
    }

    fn conversation_digest(
        &self,
        frame: &crate::frame::FrameCtx,
        conv: crate::host::ConvId,
    ) -> Result<crate::host::Digest, crate::host::HostError> {
        self.inner.conversation_digest(frame, conv)
    }

    fn conversation_labels(
        &self,
        frame: &crate::frame::FrameCtx,
        conv: crate::host::ConvId,
    ) -> Result<crate::labels::Labels, crate::host::HostError> {
        self.inner.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        conv: crate::host::ConvId,
        req: crate::host::ChatRequest,
    ) -> crate::host::HostFuture<Result<crate::host::ModelResponse, crate::host::HostError>> {
        Arc::clone(&self.inner).chat(frame, cx, conv, req)
    }

    fn open_frame(
        &self,
        parent: &crate::frame::FrameCtx,
        child: &crate::frame::FrameCtx,
    ) -> Result<(), crate::host::HostError> {
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &crate::frame::FrameCtx, outcome: crate::host::FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        op: crate::host::Operation,
    ) -> crate::host::HostFuture<Result<Value, crate::host::HostError>> {
        let fut = Arc::clone(&self.inner).operate(frame, cx, op.clone());
        Box::pin(async move {
            let r = fut.await;
            if r.is_ok() {
                self.note(&op);
            }
            r
        })
    }

    fn approve(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        req: crate::host::ApprovalRequest,
    ) -> crate::host::HostFuture<Result<bool, crate::host::HostError>> {
        Arc::clone(&self.inner).approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> crate::host::WallClock {
        self.inner.wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: Instant) -> crate::host::HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(
        &self,
        frame: &crate::frame::FrameCtx,
        event: crate::host::RatioEvent,
    ) -> Result<(), crate::host::HostError> {
        self.inner.emit(frame, event)
    }
}

/// What a run gave its scorer.
struct Ran {
    /// The reply's text with its labels: a labelled reply stays labelled up to the scorer.
    reply: Value,
    ok: bool,
    error: Option<String>,
    /// The error's payload, by name, when the scorer's `ErrorKind` can carry it: the budget of
    /// `Budget`, what refused for `Denied`, the (unlabelled) tag of `User`.
    detail: Option<String>,
    notes: crate::testing::RunNotes,
    counted: Counted,
    steps: u64,
    wall_ms: u64,
}

/// Runs the package's entry once on `task`.
#[allow(
    clippy::too_many_lines,
    reason = "runs one task through its set-up, run and check steps in order"
)]
fn run_task(
    p: &Arc<Prepared>,
    package: &str,
    suite: &Suite,
    task: &Task,
    index: u32,
    host: &RunHost,
) -> Result<(Ran, Option<String>, Option<String>), String> {
    let (entry, ty, origin) = entry_of(p, package, suite.entry)?;
    let arg = entry_arg(p, suite.entry, ty, task)?;
    let seed = run_seed(&suite.name, &task.id, index);
    let scope = run_scope(suite.budget);
    let session = Session {
        scope: scope.clone(),
        root: "turn".into(),
    };
    let (inner, notes): (Arc<dyn Host>, Box<dyn FnOnce() -> RunNotes + Send>) =
        if let RunHost::Live { make, .. } = host {
            let live = make(&LiveRun {
                suite,
                task,
                index,
                seed,
                scope,
                origin,
            })
            .map_err(|e| format!("task `{}` run {index}: {e}", task.id))?;
            let recorder = Arc::new(NoteHost::new(live.host));
            (
                Arc::clone(&recorder) as Arc<dyn Host>,
                Box::new(move || recorder.notes()),
            )
        } else {
            let testing = Arc::new(
                TestingHost::new(p, "turn", scope, seed, TestFiles::None, false).headless(
                    HeadlessTask {
                        id: task.id.clone(),
                        text: task.text.clone(),
                        raw: task.raw.clone(),
                        fixtures: task.fixtures.clone(),
                    },
                ),
            );
            testing.scripted().start_entry(origin);
            if let RunHost::Scripted { .. } = host
                && let Some((_, model)) = task.fixtures.iter().find(|(n, _)| n == "model")
            {
                testing.script_json(model).map_err(|e| {
                    format!("task `{}`: its `ratio_fixtures.model`: {e:?}", task.id)
                })?;
            }
            (
                Arc::clone(&testing) as Arc<dyn Host>,
                Box::new(move || testing.recorded()),
            )
        };
    let tape = match host {
        RunHost::Scripted { .. } | RunHost::Live { .. } => Arc::new(TapeHost::record(
            inner,
            RecordOptions::new(TAPE_KEY).map_err(|e| e.0)?,
        )),
        RunHost::Replay(tapes) => {
            let text = tapes(&task.id, index)
                .ok_or_else(|| format!("no tape for task `{}` run {index}", task.id))?;
            Arc::new(
                TapeHost::replay(inner, &text, ReplayOptions::default())
                    .map_err(|e| format!("task `{}` run {index}: {}", task.id, e.0))?,
            )
        }
    };
    let limits = Limits {
        steps: suite.steps.unwrap_or(Limits::default().steps),
        ..Limits::default()
    };
    let started = Instant::now();
    let eval = crate::evaluate_with(
        Arc::clone(p),
        entry,
        vec![arg],
        limits,
        CancelToken::new(),
        &session,
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .map_err(|e| format!("the entry could not start: {e:?}"))?
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let finished = crate::block_on(eval);
    let wall_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (reply, ok, error, stop) = match &finished.outcome {
        Outcome::Returned(v) => {
            // `field` keeps the record's labels on the field; the text keeps its own.
            let reply = v
                .field("text")
                .filter(|t| t.as_text().is_some())
                .unwrap_or_else(|| Value::text(""));
            match suite.entry {
                EntryKind::Turn => {
                    let status = v.field("status").and_then(|s| match s.repr {
                        Repr::Variant(e, i, _) => p
                            .enums
                            .get(e as usize)
                            .and_then(|en| en.variants.get(i as usize))
                            .map(|x| x.name.to_string()),
                        _ => None,
                    });
                    let done = status.as_deref() == Some("done");
                    (
                        reply,
                        done,
                        None,
                        (!done).then(|| status.unwrap_or_default()),
                    )
                }
                EntryKind::Task => {
                    let ok = v.field("ok").and_then(|o| o.as_bool()).unwrap_or(false);
                    (reply, ok, None, None)
                }
            }
        }
        Outcome::Raised(e) => (Value::text(""), false, Some(e.kind(p)), None),
    };
    let detail = match &finished.outcome {
        Outcome::Raised(e) => error_detail(p, e),
        Outcome::Returned(_) => None,
    };
    // What the run used, from its tape's completions: the same whether recorded or replayed.
    let text = match host {
        RunHost::Scripted { .. } | RunHost::Live { .. } => tape.tape(),
        RunHost::Replay(tapes) => tapes(&task.id, index).unwrap_or_default(),
    };
    let counted = tape_spent(&text);
    let kept = match host {
        RunHost::Scripted { keep: true } | RunHost::Live { keep: true, .. } => Some(text),
        _ => None,
    };
    Ok((
        Ran {
            reply,
            ok,
            error,
            detail,
            notes: notes(),
            counted,
            steps: finished.steps,
            wall_ms,
        },
        stop,
        kept,
    ))
}

/// The payload of a raised error, by name, for the kinds whose payload is a closed name or a
/// tag the program itself chose (never a label-carrying value, never a `Question`'s text).
fn error_detail(p: &Prepared, e: &crate::error::RtError) -> Option<String> {
    match e.kind(p).as_str() {
        "Budget" => e.budget(p),
        "Denied" => e.denied_by(p),
        "User" => {
            let kind = e.value().field("kind")?;
            let Repr::VariantP(v) = &kind.repr else {
                return None;
            };
            let tag = v.payload.field("tag")?;
            tag.scan()
                .is_empty()
                .then(|| tag.as_text().map(str::to_owned))?
        }
        _ => None,
    }
}

/// The scorer program's `ErrorKind` value for the kind `name` and its payload `detail`, or
/// `None` when the kind's payload cannot be given (a `Question`'s text, a labelled tag).
fn error_kind_value(s: &Prepared, name: &str, detail: Option<&str>) -> Option<Value> {
    let heap = crate::Heap::unmetered();
    let ek = s.rt.error_kind;
    let index = s.enums[ek as usize].variant(name)?;
    let payload = if s.enums[ek as usize].variants[index as usize]
        .payload
        .is_none()
    {
        None
    } else {
        let layout = s.layout_of(ek, index)?;
        let field = match name {
            "Budget" | "Denied" => {
                let en = if name == "Budget" {
                    s.rt.budget_kind
                } else {
                    s.rt.denied_by
                };
                let v = s.enums[en as usize].variant(detail?)?;
                Value::new_variant(&heap, en, v, s.variant_weight(en, v), None).ok()?
            }
            "User" => Value::text(detail?),
            _ => return None,
        };
        Some(Value::new_record(&heap, Arc::clone(layout), vec![field]).ok()?)
    };
    Value::new_variant(&heap, ek, index, s.variant_weight(ek, index), payload).ok()
}

/// A reply as a report shows it: its text, or `[secret: <digest>]` when it is labelled (the
/// digest keyed, as a tape's redaction digests are, so it names the text without revealing it).
fn shown_reply(reply: &Value) -> String {
    let text = reply.as_text().unwrap_or_default();
    if reply.scan().is_empty() {
        text.to_owned()
    } else {
        format!(
            "[secret: {}]",
            crate::tape::redaction_digest(&TAPE_KEY, text.as_bytes()).hex()
        )
    }
}

/// What a tape's completions charged: tokens (in `input_tokens`), cost and calls.
fn tape_spent(text: &str) -> Counted {
    let mut c = Counted::default();
    for line in text.lines() {
        if !line.contains("\"ev\":\"complete\"") {
            continue;
        }
        let Ok(j) = crate::tape::json::parse(line) else {
            continue;
        };
        let Some(actual) = j.get("actual") else {
            continue;
        };
        let n = |k: &str| actual.uint(k).unwrap_or(0);
        c.input_tokens += n("tokens");
        c.cost += n("cost");
        c.model_calls += n("model_calls");
        c.tool_calls += n("tool_calls");
    }
    c
}

/// `EvalTask` and `RunRecord` for the scorer.
fn scorer_args(s: &Prepared, task: &Task, ran: &Ran) -> Result<Vec<Value>, String> {
    let heap = crate::Heap::unmetered();
    let bad = |_| "the scorer's arguments could not be built".to_owned();
    let raw = crate::json::parse(&heap, &task.raw, crate::Labels::NONE)
        .map_err(|_| "the task's JSON".to_owned())?;
    let eval_task = Value::record(vec![
        ("id", Value::text(&task.id)),
        ("raw", raw),
        ("text", Value::text(&task.text)),
    ])
    .map_err(bad)?;
    let map_of = |pairs: Vec<(String, Value)>| -> Result<Value, String> {
        let mut m = crate::Map::empty();
        for (k, v) in pairs {
            m = m.insert(&heap, Value::text(&k), v).map_err(bad)?;
        }
        Ok(Value::new_map(m))
    };
    let error = match &ran.error {
        None => Value::none(),
        // The kind with its payload (`Denied { by }`, `Budget { which }`, `User { tag }`); a
        // `Question`'s text is not given, so that kind (never raised in an unattended run) is
        // `none`.
        Some(kind) => error_kind_value(s, kind, ran.detail.as_deref()).unwrap_or_else(Value::none),
    };
    let c = ran.counted;
    let i64_of = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    let spent = Value::record(vec![
        ("tokens", i64_of(c.input_tokens)),
        (
            "cost",
            Value::money(i64::try_from(c.cost).unwrap_or(i64::MAX)),
        ),
        (
            "wall",
            Value::duration(i64::try_from(ran.wall_ms.saturating_mul(1000)).unwrap_or(i64::MAX)),
        ),
        ("steps", i64_of(ran.steps)),
        ("model_calls", i64_of(c.model_calls)),
        ("tool_calls", i64_of(c.tool_calls)),
    ])
    .map_err(bad)?;
    let record = Value::record(vec![
        ("reply", ran.reply.clone()),
        ("ok", Value::bool(ran.ok)),
        ("error", error),
        (
            "scores",
            map_of(
                ran.notes
                    .scores
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::float(*v)))
                    .collect(),
            )?,
        ),
        (
            "expectations",
            map_of(
                ran.notes
                    .expectations
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::bool(*v)))
                    .collect(),
            )?,
        ),
        (
            "labels",
            map_of(
                ran.notes
                    .labels
                    .iter()
                    .map(|(k, v)| (k.clone(), Value::text(v)))
                    .collect(),
            )?,
        ),
        ("spent", spent),
    ])
    .map_err(bad)?;
    Ok(vec![eval_task, record])
}

/// Scores a run: the scorer's function in its own frame (no tools, `sees` empty), or the mean of
/// the run's own `eval.score`s.
fn score(
    scorer: Option<&Scorer>,
    task: &Task,
    ran: &Ran,
) -> (Result<f64, String>, (u64, u64, u64)) {
    let Some(s) = scorer else {
        let scores = &ran.notes.scores;
        if scores.is_empty() {
            return (
                Err("the run recorded no `eval.score`".to_owned()),
                (0, 0, 0),
            );
        }
        return (
            Ok(scores.iter().map(|(_, v)| v).sum::<f64>() / f(scores.len() as u64)),
            (0, 0, 0),
        );
    };
    // The scorer's frame sees nothing: a labelled reply is refused as a frame without
    // `secrets` refuses any labelled value it would receive, and the run is an error. The text
    // never reaches the scorer, nor any model it would call.
    if !ran.reply.scan().is_empty() {
        return (
            Err("Denied { by: sees }: the reply is labelled and the scorer's frame does not see `secrets`".to_owned()),
            (0, 0, 0),
        );
    }
    let args = match scorer_args(&s.program, task, ran) {
        Ok(a) => a,
        Err(e) => return (Err(e), (0, 0, 0)),
    };
    let mut scope = Scope::session();
    scope.attended = false;
    scope.sees = Sees::NONE;
    scope.tools = ToolSet::none();
    let host = Arc::new(TestingHost::new(
        &s.program,
        "score",
        scope,
        scorer_seed(&task.id),
        TestFiles::None,
        false,
    ));
    if let Some((_, model)) = task.fixtures.iter().find(|(n, _)| n == "scorer_model")
        && let Err(e) = host.script_json(model)
    {
        return (
            Err(format!("`ratio_fixtures.scorer_model`: {e:?}")),
            (0, 0, 0),
        );
    }
    let session: Session = host.session();
    let eval = match crate::evaluate_with(
        Arc::clone(&s.program),
        s.entry,
        args,
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&host) as Arc<dyn Host>,
    ) {
        Ok(e) => e,
        Err(e) => return (Err(format!("the scorer could not start: {e:?}")), (0, 0, 0)),
    };
    let finished = crate::block_on(eval);
    let c = host.counted();
    let used = (c.model_calls, c.input_tokens + c.output_tokens, c.cost);
    let r = match &finished.outcome {
        Outcome::Returned(v) if !v.scan().is_empty() => {
            Err("the scorer's score is labelled: it depended on a secret".to_owned())
        }
        Outcome::Returned(v) => match v.as_float() {
            Some(x) if (0.0..=1.0).contains(&x) => Ok(x),
            Some(x) => Err(format!("the scorer gave {x}, outside 0..1")),
            None => Err("the scorer gave no Float".to_owned()),
        },
        Outcome::Raised(e) => Err(format!("the scorer raised {}", e.kind(&s.program))),
    };
    (r, used)
}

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

// ---- comparison ----

/// What a comparison reads of a report.
#[derive(Clone, Debug)]
pub struct Summary {
    pub task_set: String,
    pub scorer: String,
    pub scorer_hash: Option<String>,
    pub runs: u64,
    pub pass_at: String,
    pub limits: String,
    pub budget: String,
    /// Per task, in id order: id, runs passing, runs, mean cost, mean tokens.
    pub tasks: Vec<(String, u64, u64, f64, f64)>,
    pub digest: [u8; 32],
}

impl Summary {
    /// `self` for the run's own scores, else `package`: what a comparison checks of the scorer
    /// besides its function and hash (the path's spelling is not part of the scorer).
    fn scorer_kind(&self) -> &'static str {
        if self.scorer == "self" {
            "self"
        } else {
            "package"
        }
    }

    /// The scorer's function name (the hash covers the package, not which function of it).
    fn scorer_function(&self) -> &str {
        self.scorer.rsplit_once('#').map_or("", |(_, f)| f)
    }

    fn hash_text(&self) -> String {
        self.scorer_hash.clone().unwrap_or_default()
    }

    /// The summary of a report written by [`SuiteReport::to_json`].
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
fn strip_walls(text: &str) -> String {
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

/// The exact two-sided sign test (`McNemar`'s exact binomial test) on `b` and `c` discordant
/// pairs: `min(1, 2 · P(X ≤ min(b, c)))` for `X ~ Binomial(b + c, 1/2)`.
#[must_use]
pub fn sign_test(b: u64, c: u64) -> f64 {
    let n = b + c;
    if n == 0 {
        return 1.0;
    }
    let k = b.min(c);
    // The binomial probabilities by their logarithms, summed in index order.
    let mut log_choose = 0.0_f64;
    let ln_half = -std::f64::consts::LN_2 * f(n);
    let mut tail = 0.0;
    for i in 0..=k {
        if i > 0 {
            log_choose += (f(n - i + 1)).ln() - f(i).ln();
        }
        tail += (log_choose + ln_half).exp();
    }
    (2.0 * tail).min(1.0)
}

/// Two reports compared.
#[derive(Clone, Debug)]
pub struct Comparison {
    pub improved: Vec<String>,
    pub regressed: Vec<String>,
    pub unchanged: Vec<String>,
    pub sign_test_p: f64,
    /// The ratio of mean cost per task (new over baseline) with its bootstrap interval;
    /// `None` when the baseline's mean is 0.
    pub cost_ratio: Option<(f64, f64, f64)>,
    pub tokens_ratio: Option<(f64, f64, f64)>,
}

impl Comparison {
    /// As text for a person: the same numbers as [`Comparison::to_json`], no verdict word.
    /// `clean` makes an untrusted string (a task id) safe to show.
    #[must_use]
    pub fn to_text(&self, clean: &dyn Fn(&str) -> String) -> String {
        let mut o = format!(
            "compared with the baseline: {} improved, {} regressed, {} unchanged
",
            self.improved.len(),
            self.regressed.len(),
            self.unchanged.len()
        );
        for (what, ids) in [("improved", &self.improved), ("regressed", &self.regressed)] {
            if !ids.is_empty() {
                let shown: Vec<String> = ids.iter().map(|i| clean(i)).collect();
                let _ = writeln!(o, "  {what}: {}", shown.join(", "));
            }
        }
        let _ = writeln!(
            o,
            "sign test (exact, two-sided) on {} discordant task(s): p = {}",
            self.improved.len() + self.regressed.len(),
            num(self.sign_test_p)
        );
        for (what, r) in [("cost", self.cost_ratio), ("tokens", self.tokens_ratio)] {
            match r {
                Some((x, lo, hi)) => {
                    let _ = writeln!(
                        o,
                        "mean {what}, new over baseline: {} (paired bootstrap 95 % interval {} to {})",
                        num(x),
                        num(lo),
                        num(hi)
                    );
                }
                None => {
                    let _ = writeln!(
                        o,
                        "mean {what}, new over baseline: no ratio (the baseline's mean is 0)"
                    );
                }
            }
        }
        o
    }

    /// As JSON: numbers only, no verdict.
    #[must_use]
    pub fn to_json(&self) -> String {
        let list = |xs: &[String]| {
            let items: Vec<String> = xs.iter().map(|x| quote(x)).collect();
            format!("[{}]", items.join(","))
        };
        let ratio = |r: Option<(f64, f64, f64)>| {
            r.map_or_else(
                || "null".to_owned(),
                |(x, lo, hi)| {
                    format!(
                        "{{\"ratio\":{},\"interval\":[{},{}]}}",
                        num(x),
                        num(lo),
                        num(hi)
                    )
                },
            )
        };
        format!(
            "{{\"improved\":{},\"regressed\":{},\"unchanged\":{},\"sign_test_p\":{},\"cost\":{},\"tokens\":{}}}",
            list(&self.improved),
            list(&self.regressed),
            list(&self.unchanged),
            num(self.sign_test_p),
            ratio(self.cost_ratio),
            ratio(self.tokens_ratio)
        )
    }
}

/// The ratio of means `Σ new / Σ base` over `pairs`, with a paired bootstrap 95 % interval.
fn ratio_interval(pairs: &[(f64, f64)], seed: &[u8; 32]) -> Option<(f64, f64, f64)> {
    let base: f64 = pairs.iter().map(|p| p.0).sum();
    if pairs.is_empty() || base == 0.0 {
        return None;
    }
    let ratio = pairs.iter().map(|p| p.1).sum::<f64>() / base;
    let mut rng = crate::rng::BranchRng::from_key(seed);
    let n = pairs.len() as u64;
    let mut samples = Vec::with_capacity(RESAMPLES as usize);
    for _ in 0..RESAMPLES {
        let (mut a, mut b) = (0.0, 0.0);
        for _ in 0..n {
            let i = usize::try_from(rng.below(n)).unwrap_or(0);
            a += pairs[i].0;
            b += pairs[i].1;
        }
        if a > 0.0 {
            samples.push(b / a);
        }
    }
    if samples.is_empty() {
        return Some((ratio, f64::NAN, f64::NAN));
    }
    samples.sort_by(f64::total_cmp);
    let at = |q: f64| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "an index within the sample"
        )]
        let i = ((f(samples.len() as u64) - 1.0) * q).round() as usize;
        samples[i.min(samples.len() - 1)]
    };
    Some((ratio, at(0.025), at(0.975)))
}

/// Compares `new` with `base`.
///
/// # Errors
///
/// When the two reports do not compare, naming the field that differs.
pub fn compare(base: &Summary, new: &Summary) -> Result<Comparison, String> {
    for (field, a, b) in [
        ("task set", base.task_set.clone(), new.task_set.clone()),
        (
            "scorer",
            base.scorer_kind().to_owned(),
            new.scorer_kind().to_owned(),
        ),
        (
            "scorer function",
            base.scorer_function().to_owned(),
            new.scorer_function().to_owned(),
        ),
        ("scorer hash", base.hash_text(), new.hash_text()),
        ("pass_at", base.pass_at.clone(), new.pass_at.clone()),
        ("limits", base.limits.clone(), new.limits.clone()),
        ("budget", base.budget.clone(), new.budget.clone()),
    ] {
        if a != b {
            return Err(format!("the reports do not compare: their {field} differs"));
        }
    }
    if base.runs != new.runs {
        return Err("the reports do not compare: their runs differ".to_owned());
    }
    let passing = |p: u64, n: u64| 2 * p > n;
    let mut cmp = Comparison {
        improved: Vec::new(),
        regressed: Vec::new(),
        unchanged: Vec::new(),
        sign_test_p: 1.0,
        cost_ratio: None,
        tokens_ratio: None,
    };
    let mut costs = Vec::new();
    let mut tokens = Vec::new();
    for (b, n) in base.tasks.iter().zip(&new.tasks) {
        if b.0 != n.0 {
            return Err("the reports do not compare: their tasks differ".to_owned());
        }
        match (passing(b.1, b.2), passing(n.1, n.2)) {
            (false, true) => cmp.improved.push(n.0.clone()),
            (true, false) => cmp.regressed.push(n.0.clone()),
            _ => cmp.unchanged.push(n.0.clone()),
        }
        costs.push((b.3, n.3));
        tokens.push((b.4, n.4));
    }
    if base.tasks.len() != new.tasks.len() {
        return Err("the reports do not compare: their tasks differ".to_owned());
    }
    cmp.sign_test_p = sign_test(cmp.improved.len() as u64, cmp.regressed.len() as u64);
    let mut seed_input = base.digest.to_vec();
    seed_input.extend_from_slice(&new.digest);
    let seed = ratio_check::sha256(&seed_input);
    cmp.cost_ratio = ratio_interval(&costs, &seed);
    cmp.tokens_ratio = ratio_interval(&tokens, &seed);
    Ok(cmp)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statistics() {
        let (lo, hi) = wilson(5, 10);
        assert!(
            (lo - 0.236_593).abs() < 1e-5 && (hi - 0.763_407).abs() < 1e-5,
            "{lo} {hi}"
        );
        assert_eq!(wilson(0, 0), (0.0, 1.0));
        assert!((sign_test(0, 5) - 0.0625).abs() < 1e-12);
        assert!((sign_test(1, 1) - 1.0).abs() < 1e-12);
        assert!((sign_test(2, 8) - 0.109_375).abs() < 1e-9);
        assert_eq!(money("$2.00"), Some(2_000_000));
        assert_eq!(money("$0.5"), Some(500_000));
        assert_eq!(money("2"), None);
        assert_eq!(percentile(vec![5, 1, 9, 3], 50), 3);
        assert_eq!(percentile(vec![5, 1, 9, 3], 90), 9);
        assert!((median(vec![1.0, 3.0, 2.0, 4.0]) - 2.5).abs() < 1e-12);
        assert_eq!(
            strip_walls("{\"a\":1,\"wall_ms\":12,\"b\":2}"),
            "{\"a\":1,\"b\":2}"
        );
    }

    #[test]
    fn seeds_are_pinned() {
        // Test vectors: a host that derives the seeds itself must get these.
        let hex = |s: [u8; 32]| ratio_check::hex(&s);
        assert_eq!(
            hex(run_seed("s", "a", 0)),
            "e8c52566b5a005872362360a4da20a26bcd0b022c4d28865efa148d3252d6a32"
        );
        assert_eq!(
            hex(run_seed("s", "a", 1)),
            "010bd5d793c6891e28c275862eb416c86c42179426c1a5219826cdc40b5d1156"
        );
        assert_eq!(
            hex(run_seed("demo", "task-1", 19)),
            "352361a88811285dcad3dcb13fcb108aa23400cc3e0a093dd4ea0c5fe4bcdaea"
        );
        assert_eq!(
            hex(run_seed("", "", 0)),
            "997721c111e31eb5dc27449a97d28cbfc3170ea1f82b8314ed09d424b55031bc"
        );
        assert_eq!(
            hex(scorer_seed("a")),
            "f327fbdd0c4e25a61ad9891e7436a283886c0dab0a443a1b711d636b5534a3d2"
        );
        assert_eq!(scorer_seed("a"), run_seed("score", "a", 0));
        // The suite name and the task id are separated, the run index is not a text.
        assert_ne!(run_seed("ab", "c", 0), run_seed("a", "bc", 0));
        assert_ne!(run_seed("s", "a", 0), run_seed("s", "a", 1));
    }

    #[test]
    fn suite_files() {
        let s = Suite::parse(
            r#"{ "suite": "s", "entry": "turn", "tasks": "t.jsonl", "runs": 3, "scorer": "scorers/a.ratio#score", "pass_at": 1.0, "limits": { "steps": 5000 }, "budget": { "cost": "$2.00", "tokens": 400 } }"#,
        )
        .unwrap();
        assert_eq!(s.runs, 3);
        assert_eq!(s.steps, Some(5000));
        assert_eq!(s.budget.cost, Some(2_000_000));
        assert_eq!(
            s.scorer,
            ScorerSpec::Package {
                path: "scorers/a.ratio".into(),
                function: "score".into()
            }
        );
        for bad in [
            r#"{ "suite": "s", "entry": "x", "tasks": "t", "runs": 1, "scorer": "self", "pass_at": 1 }"#,
            r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 21, "scorer": "self", "pass_at": 1 }"#,
            r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 1, "scorer": "nohash", "pass_at": 1 }"#,
            r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 1, "scorer": "self", "pass_at": 2 }"#,
            r#"{ "suite": "s", "entry": "turn", "tasks": "t", "runs": 1, "scorer": "self", "pass_at": 1, "extra": 1 }"#,
        ] {
            assert!(Suite::parse(bad).is_err(), "{bad}");
        }
        let tasks = parse_tasks("{\"id\":\"b\",\"text\":\"x\"}\n{\"id\":\"a\",\"text\":\"y\",\"ratio_fixtures\":{\"model\":[]}}\n").unwrap();
        assert_eq!(tasks[0].id, "a");
        assert_eq!(tasks[0].fixtures[0].0, "model");
        assert!(
            parse_tasks("{\"id\":\"a\",\"text\":\"x\"}\n{\"id\":\"a\",\"text\":\"y\"}").is_err()
        );
    }

    type Edit = fn(&mut Summary);

    /// A summary of tasks `(id, runs passing, runs, mean cost, mean tokens)`.
    fn summary(tasks: &[(&str, u64, u64, f64, f64)], digest: u8) -> Summary {
        Summary {
            task_set: "ts".to_owned(),
            scorer: "s.ratio#score".to_owned(),
            scorer_hash: Some("h".to_owned()),
            runs: tasks.first().map_or(1, |t| t.2),
            pass_at: "1.000000".to_owned(),
            limits: "{}".to_owned(),
            budget: "{}".to_owned(),
            tasks: tasks
                .iter()
                .map(|(i, p, n, c, t)| ((*i).to_owned(), *p, *n, *c, *t))
                .collect(),
            digest: [digest; 32],
        }
    }

    #[test]
    fn a_task_passes_on_a_strict_majority_and_a_tie_does_not() {
        // Four runs: 2 of 4 is a tie (not passing) in both reports alike; 3 of 4 passes.
        let base = summary(
            &[
                ("a", 2, 4, 1.0, 1.0),
                ("b", 2, 4, 1.0, 1.0),
                ("c", 3, 4, 1.0, 1.0),
                ("d", 3, 4, 1.0, 1.0),
            ],
            1,
        );
        let new = summary(
            &[
                ("a", 2, 4, 1.0, 1.0),
                ("b", 3, 4, 1.0, 1.0),
                ("c", 2, 4, 1.0, 1.0),
                ("d", 4, 4, 1.0, 1.0),
            ],
            2,
        );
        let c = compare(&base, &new).unwrap();
        assert_eq!(c.improved, ["b"]);
        assert_eq!(c.regressed, ["c"]);
        assert_eq!(c.unchanged, ["a", "d"]);
        // One discordant each way: p = 1.
        assert!((c.sign_test_p - 1.0).abs() < 1e-12);
        // An odd number of runs has no tie: 1 of 3 does not pass, 2 of 3 does.
        let b3 = summary(&[("a", 1, 3, 1.0, 1.0)], 1);
        let n3 = summary(&[("a", 2, 3, 1.0, 1.0)], 2);
        assert_eq!(compare(&b3, &n3).unwrap().improved, ["a"]);
    }

    #[test]
    fn reports_that_do_not_compare_are_refused_naming_the_field() {
        let base = summary(&[("a", 1, 1, 1.0, 1.0)], 1);
        let edits: [(&str, Edit); 9] = [
            ("task set", |s| s.task_set = "other".to_owned()),
            ("scorer function", |s| s.scorer = "s.ratio#other".to_owned()),
            ("scorer", |s| {
                s.scorer = "self".to_owned();
                s.scorer_hash = None;
            }),
            ("pass_at", |s| s.pass_at = "0.500000".to_owned()),
            ("limits", |s| s.limits = "{\"steps\":1}".to_owned()),
            ("budget", |s| s.budget = "{\"tokens\":1}".to_owned()),
            ("scorer hash", |s| s.scorer_hash = Some("other".to_owned())),
            ("runs", |s| s.runs = 2),
            ("tasks", |s| s.tasks.push(("b".to_owned(), 1, 1, 1.0, 1.0))),
        ];
        for (field, edit) in edits {
            let mut other = base.clone();
            edit(&mut other);
            let e = compare(&base, &other).unwrap_err();
            assert!(e.contains(field), "{field}: {e}");
            // Both ways round.
            let e = compare(&other, &base).unwrap_err();
            assert!(e.contains(field), "{field}: {e}");
        }
        assert!(compare(&base, &base.clone()).is_ok());
        // The scorer is pinned by its hash and function, not by how its path is spelled.
        let mut moved = base.clone();
        moved.scorer = "../elsewhere/./s.ratio#score".to_owned();
        assert!(compare(&base, &moved).is_ok());
    }

    #[test]
    fn a_task_file_with_no_task_is_refused() {
        for empty in ["", "\n  \n"] {
            let e = parse_tasks(empty).unwrap_err();
            assert!(e.contains("no tasks"), "{e}");
        }
        assert!(parse_tasks("{\"id\":\"a\",\"text\":\"x\"}").is_ok());
    }

    #[test]
    fn the_comparison_is_reproducible_and_never_gives_a_verdict() {
        let tasks_a = [
            ("a", 1, 1, 100.0, 10.0),
            ("b", 1, 1, 200.0, 20.0),
            ("c", 0, 1, 300.0, 30.0),
            ("d", 1, 1, 400.0, 40.0),
        ];
        let tasks_b = [
            ("a", 1, 1, 150.0, 12.0),
            ("b", 1, 1, 150.0, 25.0),
            ("c", 1, 1, 350.0, 30.0),
            ("d", 0, 1, 400.0, 30.0),
        ];
        let (base, new) = (summary(&tasks_a, 1), summary(&tasks_b, 2));
        let one = compare(&base, &new).unwrap();
        let two = compare(&base, &new).unwrap();
        assert_eq!(one.to_json(), two.to_json());
        let (ratio, lo, hi) = one.cost_ratio.unwrap();
        assert!((ratio - 1050.0 / 1000.0).abs() < 1e-12);
        assert!(lo <= ratio && ratio <= hi, "{lo} {ratio} {hi}");
        // Other digests seed another resampling: with enough tasks the interval differs.
        let ids: Vec<String> = (0..16).map(|i| format!("t{i:02}")).collect();
        let rows = |k: f64| -> Vec<(&str, u64, u64, f64, f64)> {
            ids.iter()
                .enumerate()
                .map(|(i, id)| {
                    (
                        id.as_str(),
                        1,
                        1,
                        f64::from(u8::try_from((i * i + 1) % 200).unwrap())
                            + k * f64::from(u8::try_from((i * 7) % 11).unwrap()),
                        10.0,
                    )
                })
                .collect()
        };
        let a = compare(&summary(&rows(0.0), 3), &summary(&rows(5.0), 4)).unwrap();
        let b = compare(&summary(&rows(0.0), 5), &summary(&rows(5.0), 6)).unwrap();
        assert_ne!(a.cost_ratio.unwrap().1, b.cost_ratio.unwrap().1);
        // The text carries numbers and task ids, no verdict word.
        let text = one.to_text(&|s| s.to_owned()).to_lowercase();
        for word in [
            "better",
            "worse",
            "significant",
            "faster",
            "slower",
            "cheaper",
            "winner",
            "verdict",
        ] {
            assert!(!text.contains(word), "{word}: {text}");
        }
        assert!(
            text.contains("1 improved, 1 regressed, 2 unchanged"),
            "{text}"
        );
        // A baseline with no cost has no cost ratio.
        let free = compare(
            &summary(&[("a", 1, 1, 0.0, 10.0)], 1),
            &summary(&[("a", 1, 1, 5.0, 10.0)], 2),
        )
        .unwrap();
        assert!(free.cost_ratio.is_none() && free.tokens_ratio.is_some());
        assert!(free.to_text(&|s| s.to_owned()).contains("no ratio"));
    }

    #[test]
    fn the_report_text_gives_every_figure_and_its_json_reads_back() {
        let run = |index, score: Option<f64>, pass, tokens, cost| RunResult {
            index,
            score,
            pass,
            tokens,
            cost,
            model_calls: 1,
            steps: 10,
            wall_ms: 7,
            reply: "r".to_owned(),
            ..RunResult::default()
        };
        let report = SuiteReport {
            suite: "s".to_owned(),
            package: "user:p".to_owned(),
            package_hash: "00".to_owned(),
            scorer: "self".to_owned(),
            scorer_hash: None,
            task_set: "ts".to_owned(),
            runs: 2,
            pass_at: 0.5,
            limits: "{}".to_owned(),
            budget: "{}".to_owned(),
            tasks: vec![
                TaskResult {
                    id: "a".to_owned(),
                    runs: vec![
                        run(0, Some(1.0), true, 10, 100),
                        run(1, Some(0.0), false, 20, 300),
                    ],
                },
                TaskResult {
                    id: "b".to_owned(),
                    runs: vec![
                        run(0, Some(1.0), true, 30, 0),
                        run(1, Some(1.0), true, 30, 0),
                    ],
                },
            ],
        };
        let st = report.stats();
        assert_eq!((st.runs, st.passes), (4, 3));
        assert!((st.all_runs - 0.5).abs() < 1e-12);
        assert!((st.mean_tokens - 22.5).abs() < 1e-12, "{}", st.mean_tokens);
        assert!((st.cost_per_pass - 400.0 / 3.0).abs() < 1e-9);
        let text = report.to_text(true, &|s| s.to_owned());
        for want in [
            "scorer self (the run's own `eval.score`s",
            "task a: 1/2 runs passed",
            "run 1: score 0.000000, fail, tokens 20, cost 300",
            "pass rate 0.750000 (Wilson 95 % interval",
            "3 of 4 runs passed",
            "tasks passing in every run 0.500000",
            "wall time: p50 7 ms, p90 7 ms",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert!(!report.to_text(false, &|s| s.to_owned()).contains("wall"));
        // The text is the same twice, and the JSON reads back as the summary a comparison uses.
        assert_eq!(text, report.to_text(true, &|s| s.to_owned()));
        let sum = Summary::parse(&report.to_json(true)).unwrap();
        assert_eq!(sum.tasks[0], ("a".to_owned(), 1, 2, 200.0, 15.0));
        assert_eq!(sum.digest, report.digest());
    }
}
