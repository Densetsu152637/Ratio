//! The sampling task of `self_consistency` and `best_of`: samples run concurrently and an early stop.

use std::fmt::Debug;

use super::common::{Args, at, bad, bool_arg, float_of};
use super::tally::{Sample, best, tally};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::fork::ForkKind;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::Fork;
use crate::model::util::{reraise, result_of};
use crate::prepare::NodeId;
use crate::value::Value;

/// Sampling `n` times, then a vote (`self_consistency`) or the best score (`best_of`).
///
/// The samples run in **batches**, each a `par_map_settled`-like construct of its own (so its
/// branches are admitted, keyed and taped like a program's), and each sample is measured
/// (`key` or `score`) in sample order once its batch has settled. Without `early_stop` there is
/// one batch of `n` (or, without `parallel`, batches of one). With `early_stop`, batches of
/// `n − m` for a vote (`m` the strict majority of `n`; at most `⌈n / 2⌉` for `best_of`), or of
/// one without `parallel`; after each batch the stop rule is checked, so the samples after the
/// stop never start and make no model call. The batches make the number of calls the same
/// whatever the completion order, live and in replay.
#[derive(Debug)]
pub(super) struct Sampling {
    n: u32,
    sample: Value,
    measure: Value,
    batch: u32,
    early: bool,
    good: Option<f64>,
    best: bool,
    node: NodeId,
    /// Samples started so far.
    started: u32,
    /// The current batch's returned samples, waiting to be measured (index, value).
    to_measure: std::collections::VecDeque<(i64, Value)>,
    measuring: Option<(i64, Value)>,
    samples: Vec<Sample>,
    failures: i64,
    first_error: Option<Value>,
    labels: Labels,
    charging: bool,
}

impl Sampling {
    pub(super) fn new(n: i64, args: &Args, early: bool, good: Option<f64>, best: bool) -> Sampling {
        let n = u32::try_from(n).unwrap_or(1);
        let parallel = bool_arg(args, 3, true);
        let batch = match (parallel, early) {
            (false, _) => 1,
            (true, false) => n,
            (true, true) if best => n.div_ceil(2),
            (true, true) => n - (n / 2 + 1),
        }
        .max(1);
        Sampling {
            n,
            sample: at(args, 1).unwrap_or_default(),
            measure: at(args, 2).unwrap_or_default(),
            batch,
            early,
            good,
            best,
            node: 0,
            started: 0,
            to_measure: std::collections::VecDeque::new(),
            measuring: None,
            samples: Vec::new(),
            failures: 0,
            first_error: None,
            labels: Labels::NONE,
            charging: false,
        }
    }

    /// Starts the next batch, or ends.
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.started >= self.n || (self.early && self.stop()) {
            return self.finish(cx);
        }
        let k = self.batch.min(self.n - self.started);
        self.started += k;
        Ok(TaskStep::Fork(Box::new(Fork {
            node: self.node,
            kind: ForkKind::Settled,
            thunks: vec![self.sample.clone(); k as usize],
            limit: None,
            own: Labels::NONE,
            fold: None,
        })))
    }

    /// Whether the stop rule holds over the samples measured so far.
    fn stop(&self) -> bool {
        if self.best {
            let g = self.good.unwrap_or(f64::INFINITY);
            return self
                .samples
                .iter()
                .any(|s| float_of(&s.key).is_some_and(|x| x >= g));
        }
        self.samples.iter().any(|s| {
            let same = self
                .samples
                .iter()
                .filter(|o| crate::ops::eq(&o.key, &s.key))
                .count() as u64;
            same.saturating_mul(2) > u64::from(self.n)
        })
    }

    /// Measures the next returned sample of the batch, or starts the next batch.
    #[allow(clippy::unnecessary_wraps, reason = "the shape of every step")]
    fn next_measure(&mut self, _cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if let Some((i, v)) = self.to_measure.pop_front() {
            self.measuring = Some((i, v.clone()));
            return Ok(TaskStep::Call(self.measure.clone(), vec![v]));
        }
        // The stop rule compares every pair of keys: charged before it runs.
        let w: u64 = self.samples.iter().map(|s| s.key.weight()).sum();
        self.charging = true;
        Ok(TaskStep::Charge(
            w.saturating_mul(self.samples.len() as u64).div_ceil(64),
        ))
    }

    fn finish(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.samples.is_empty() {
            return Err(match self.first_error.take() {
                Some(e) => reraise(e),
                None => bad(cx, "no samples", Labels::NONE),
            });
        }
        let samples = std::mem::take(&mut self.samples);
        let v = if self.best {
            best(cx, samples, self.failures)?
        } else {
            tally(cx, samples, self.failures)?
        };
        Ok(TaskStep::Done(v.with_labels(self.labels)))
    }
}

impl Task for Sampling {
    fn bind(&mut self, node: NodeId, _site: u32) {
        self.node = node;
    }

    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.next_batch(cx),
            Resume::Value(v) => {
                self.labels |= v.quick();
                if let Some((i, s)) = self.measuring.take() {
                    self.samples.push(Sample {
                        index: i,
                        key: v,
                        value: s,
                    });
                    return self.next_measure(cx);
                }
                // A batch settled: its samples that returned are measured in order.
                let settled = v.elements().map_or(0, |e| e.len());
                let first = i64::from(self.started) - i64::try_from(settled).unwrap_or(0);
                for (k, r) in v.elements().unwrap_or_default().iter().enumerate() {
                    let index = first + i64::try_from(k).unwrap_or(0);
                    match result_of(cx.p, r) {
                        Ok(x) => self.to_measure.push_back((index, x)),
                        Err(e) => {
                            self.failures += 1;
                            if self.first_error.is_none() {
                                self.first_error = Some(e);
                            }
                        }
                    }
                }
                self.next_measure(cx)
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged if self.charging => {
                self.charging = false;
                self.next_batch(cx)
            }
            Resume::Charged => Err(bad(cx, "sampling resumed out of order", Labels::NONE)),
            Resume::RefinementBegan(_) => Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                )),
        }
    }
}
