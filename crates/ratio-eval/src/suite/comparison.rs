//! Two reports compared: the sign test and the paired bootstrap.

use std::fmt::Write as _;

use super::stats::{f, num, quote};
use super::summary::Summary;

/// The bootstrap's resamples.
pub const RESAMPLES: u32 = 10_000;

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
    /// The tasks that pass in the new report and did not in the baseline.
    pub improved: Vec<String>,
    /// The tasks that passed in the baseline and do not in the new report.
    pub regressed: Vec<String>,
    /// The tasks whose outcome is the same in both reports.
    pub unchanged: Vec<String>,
    /// The two-sided p-value of the exact sign test on the discordant tasks.
    pub sign_test_p: f64,
    /// The ratio of mean cost per task (new over baseline) with its bootstrap interval;
    /// `None` when the baseline's mean is 0.
    pub cost_ratio: Option<(f64, f64, f64)>,
    /// The same ratio and interval for the mean tokens per task.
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
