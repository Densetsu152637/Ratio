//! A suite's report: per-run results, per-task results and their JSON and text.

use std::fmt::Write as _;

use super::stats::{Stats, f, median, num, percentile, quote, wilson};

/// One run's result.
#[derive(Clone, Debug, Default)]
pub struct RunResult {
    /// The run's index, from 0.
    pub index: u32,
    /// The run's score, when it has one.
    pub score: Option<f64>,
    /// Whether the score reaches the suite's `pass_at`.
    pub pass: bool,
    /// Tokens, input and output together, as the run's tape completes them (a tape keeps no
    /// split, so a replay reports what the recording did).
    pub tokens: u64,
    /// The run's cost, in micro-units of the currency.
    pub cost: u64,
    /// How many model calls the run made.
    pub model_calls: u64,
    /// How many tool calls the run made.
    pub tool_calls: u64,
    /// The steps the run took.
    pub steps: u64,
    /// The run's wall time, in milliseconds.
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
    /// The run's tape, when the host asked to keep it.
    pub tape: Option<String>,
}

/// One task's runs.
#[derive(Clone, Debug)]
pub struct TaskResult {
    /// The task's id.
    pub id: String,
    /// The task's runs, in index order.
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
    /// The suite's name.
    pub suite: String,
    /// The name of the package under test.
    pub package: String,
    /// The package's closure hash, as hex.
    pub package_hash: String,
    /// `self`, or `<path>#<function>` with the scorer's closure hash.
    pub scorer: String,
    /// The scorer's closure hash, as hex; `None` for `self`.
    pub scorer_hash: Option<String>,
    /// `sha256` of the task file's bytes.
    pub task_set: String,
    /// How many times each task was run.
    pub runs: u32,
    /// The score a run needs to pass.
    pub pass_at: f64,
    /// The suite's `limits`, as canonical JSON.
    pub limits: String,
    /// The suite's `budget`, as canonical JSON.
    pub budget: String,
    /// The tasks, in id order.
    pub tasks: Vec<TaskResult>,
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
