//! `vote`, `self_consistency` and `best_of`: sampling with a vote.

use std::fmt::Debug;

use super::common::{Args, MAX_SAMPLES, at, bad, bool_arg, float_of, int_arg};
use super::labelling::Labelling;
use super::sampling::Sampling;
use super::tally::{Sample, tally};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::reraise;
use crate::value::Value;

/// `think.vote(candidates, key)`.
pub(crate) fn vote(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let xs = at(args, 0).unwrap_or_default();
    let items = xs.elements().unwrap_or_default();
    if items.is_empty() {
        return Err(bad(cx, "`think.vote` needs candidates", xs.quick()));
    }
    let own = xs.labels();
    Ok(Box::new(Labelling::new(Keyed {
        key: at(args, 1).unwrap_or_default(),
        pending: items
            .into_iter()
            .map(|x| x.with_labels(own))
            .enumerate()
            .collect(),
        done: Vec::new(),
        current: None,
        failures: 0,
        first_error: None,
        charged: false,
    })))
}

/// Calls `key` on each sample, then tallies.
#[derive(Debug)]
struct Keyed {
    key: Value,
    pending: std::collections::VecDeque<(usize, Value)>,
    done: Vec<Sample>,
    current: Option<(usize, Value)>,
    failures: i64,
    first_error: Option<Value>,
    /// The grouping's comparisons were charged.
    charged: bool,
}

impl Keyed {
    fn go(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if let Some((i, v)) = self.pending.pop_front() {
            self.current = Some((i, v.clone()));
            return Ok(TaskStep::Call(self.key.clone(), vec![v]));
        }
        if self.done.is_empty() {
            return Err(match self.first_error.take() {
                Some(e) => reraise(e),
                None => bad(cx, "a vote with no candidates", Labels::NONE),
            });
        }
        if !self.charged {
            // Grouping compares each key with each group's: charged before it runs.
            self.charged = true;
            let w: u64 = self.done.iter().map(|s| s.key.weight()).sum();
            return Ok(TaskStep::Charge(
                w.saturating_mul(self.done.len() as u64).div_ceil(64),
            ));
        }
        let samples = std::mem::take(&mut self.done);
        Ok(TaskStep::Done(tally(cx, samples, self.failures)?))
    }
}

impl Task for Keyed {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start | Resume::Charged => self.go(cx),
            Resume::Value(k) => {
                if let Some((i, v)) = self.current.take() {
                    self.done.push(Sample {
                        index: i64::try_from(i).unwrap_or(0),
                        key: k,
                        value: v,
                    });
                }
                self.go(cx)
            }
            Resume::Raised(e) => Err(e),
            Resume::RefinementBegan(_) => Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                )),
        }
    }
}

/// `think.self_consistency(n, sample, key, parallel, early_stop)`.
pub(crate) fn self_consistency(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let n = int_arg(cx, args, 0, 1, 1, MAX_SAMPLES, "n")?;
    Ok(Box::new(Labelling::new(Sampling::new(
        n,
        args,
        bool_arg(args, 4, false),
        None,
        false,
    ))))
}

/// `think.best_of(n, sample, score, parallel, early_stop, good_enough)`.
pub(crate) fn best_of(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let n = int_arg(cx, args, 0, 1, 1, MAX_SAMPLES, "n")?;
    let early = bool_arg(args, 4, false);
    let good = at(args, 5)
        .filter(|g| !g.is_none())
        .and_then(|g| float_of(&g));
    if early && good.is_none() {
        return Err(bad(
            cx,
            "`think.best_of` with `early_stop` needs `good_enough`",
            Labels::NONE,
        ));
    }
    Ok(Box::new(Labelling::new(Sampling::new(
        n, args, early, good, true,
    ))))
}
