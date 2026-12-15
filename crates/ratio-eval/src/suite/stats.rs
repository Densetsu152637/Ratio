//! The figures a report gives: means, medians, percentiles and the Wilson interval.

/// The 97.5th percentile of the standard normal distribution.
const Z: f64 = 1.959_963_984_540_054;

/// A suite's figures: what [`SuiteReport::to_json`](super::SuiteReport::to_json) puts in `summary`, and more.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    /// Runs in all, and how many passed.
    pub runs: u64,
    /// How many of those runs passed.
    pub passes: u64,
    /// The Wilson 95 % interval of `passes` of `runs`.
    pub wilson: (f64, f64),
    /// The share of tasks passing in every run.
    pub all_runs: f64,
    /// The mean tokens per task.
    pub mean_tokens: f64,
    /// The median tokens per task.
    pub median_tokens: f64,
    /// The mean cost per task.
    pub mean_cost: f64,
    /// The median cost per task.
    pub median_cost: f64,
    /// Total cost over passing runs (NaN when none passed).
    pub cost_per_pass: f64,
    /// What the scorer used in all: model calls, tokens and cost.
    pub scoring: (u64, u64, u64),
    /// The median wall time of a run, in milliseconds.
    pub wall_p50: u64,
    /// The 90th-percentile wall time of a run, in milliseconds.
    pub wall_p90: u64,
}

/// A float as the report writes it: 6 decimals, never `-0`.
pub(super) fn num(x: f64) -> String {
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

pub(super) fn quote(s: &str) -> String {
    let mut out = String::new();
    crate::json::quote(s, &mut out);
    out
}

#[allow(
    clippy::cast_precision_loss,
    reason = "counts and micro-units far below 2^53"
)]
pub(super) fn f(x: u64) -> f64 {
    x as f64
}

pub(super) fn median(mut xs: Vec<f64>) -> f64 {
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
pub(super) fn percentile(mut xs: Vec<u64>, p: u64) -> u64 {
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
