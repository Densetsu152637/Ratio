//! Typed projections of suite evidence. The proposer payload stores numbers only.

use std::time::Duration;

/// Whether a case belongs to the held-out split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseVisibility {
    Visible,
    HeldOut,
}

/// User-visible evidence for one variant of one case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VariantEvidence {
    pub reply: String,
    pub passed: bool,
    pub steps: u64,
    pub tokens: u64,
    pub wall: Duration,
    /// Cost in millionths of a dollar.
    pub cost: u64,
    /// A runtime or grader failure kind, if the case could not be scored.
    pub failure: Option<String>,
    pub tape: Option<String>,
}

/// User-visible comparison of the two variants on one case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CaseEvidence {
    pub id: String,
    pub visibility: CaseVisibility,
    pub baseline: VariantEvidence,
    pub candidate: VariantEvidence,
}

/// Full case evidence for the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserView {
    cases: Vec<CaseEvidence>,
}

impl UserView {
    #[must_use]
    pub fn new(cases: Vec<CaseEvidence>) -> Self {
        Self { cases }
    }

    #[must_use]
    pub fn cases(&self) -> &[CaseEvidence] {
        &self.cases
    }

    /// Aggregate the pinned held-out split into an owned payload.
    #[must_use]
    pub fn proposer_view(&self) -> ProposerView {
        let mut view = ProposerView::default();
        for case in self
            .cases
            .iter()
            .filter(|case| case.visibility == CaseVisibility::HeldOut)
        {
            view.cases += 1;
            view.baseline.add(&case.baseline);
            view.candidate.add(&case.candidate);
            view.regressions += usize::from(case.baseline.passed && !case.candidate.passed);
        }
        view
    }
}

/// Held-out aggregate evidence suitable for the proposer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProposerView {
    cases: usize,
    baseline: VariantAggregate,
    candidate: VariantAggregate,
    regressions: usize,
}

impl ProposerView {
    #[must_use]
    pub fn cases(&self) -> usize {
        self.cases
    }

    #[must_use]
    pub fn baseline(&self) -> VariantAggregate {
        self.baseline
    }

    #[must_use]
    pub fn candidate(&self) -> VariantAggregate {
        self.candidate
    }

    /// Number of held-out cases that passed at baseline and failed for the candidate.
    #[must_use]
    pub fn regressions(&self) -> usize {
        self.regressions
    }

    /// The baseline pass rate and its 95% Wilson interval, if there were held-out cases.
    #[must_use]
    pub fn baseline_score(&self) -> Option<PassRate> {
        self.baseline.score(self.cases)
    }

    /// The candidate pass rate and its 95% Wilson interval, if there were held-out cases.
    #[must_use]
    pub fn candidate_score(&self) -> Option<PassRate> {
        self.candidate.score(self.cases)
    }
}

/// A pass rate and the endpoints of its 95% Wilson score interval.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassRate {
    pub rate: f64,
    pub lower: f64,
    pub upper: f64,
}

/// Totals for one variant across the held-out split.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VariantAggregate {
    pub passed: usize,
    pub steps: u128,
    pub tokens: u128,
    pub wall: Duration,
    /// Cost in millionths of a dollar.
    pub cost: u128,
}

impl VariantAggregate {
    fn add(&mut self, evidence: &VariantEvidence) {
        self.passed += usize::from(evidence.passed);
        self.steps += u128::from(evidence.steps);
        self.tokens += u128::from(evidence.tokens);
        self.wall = self.wall.saturating_add(evidence.wall);
        self.cost += u128::from(evidence.cost);
    }

    #[allow(
        clippy::cast_precision_loss,
        reason = "the score interval is an approximate floating-point statistic"
    )]
    fn score(&self, cases: usize) -> Option<PassRate> {
        if cases == 0 {
            return None;
        }
        let sample_size = cases as f64;
        let rate = self.passed as f64 / sample_size;
        let z = 1.959_963_984_540_054_f64;
        let z_squared = z * z;
        let denominator = 1.0 + z_squared / sample_size;
        let center = (rate + z_squared / (2.0 * sample_size)) / denominator;
        let half_width = z
            * ((rate * (1.0 - rate) + z_squared / (4.0 * sample_size)) / sample_size).sqrt()
            / denominator;
        Some(PassRate {
            rate,
            lower: (center - half_width).max(0.0),
            upper: (center + half_width).min(1.0),
        })
    }
}

#[cfg(test)]
#[path = "projection_tests.rs"]
mod tests;
