//! `until`: a loop that runs until its condition holds or its stop rule says to stop.

use std::fmt::Debug;

use super::common::{Args, MAX_ROUNDS, Stopping, at, bad, fault, float_of, round, stopping};
use super::labelling::Labelling;
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::{rec, unit};
use crate::value::Value;

/// `think.until(init, step, stop, score)`.
pub(crate) fn until(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let stop = stopping(cx, at(args, 2).as_ref(), MAX_ROUNDS)?;
    Ok(Box::new(Labelling::new(Until {
        value: at(args, 0).unwrap_or_default(),
        step: at(args, 1).unwrap_or_default(),
        score: at(args, 3).filter(|s| !s.is_none()),
        stop,
        rounds: 0,
        best: None,
        last_score: None,
        since_best: 0,
        st: 0,
        pending_score: None,
    })))
}

#[derive(Debug)]
struct Until {
    value: Value,
    step: Value,
    score: Option<Value>,
    stop: Stopping,
    rounds: i64,
    best: Option<(f64, Value)>,
    last_score: Option<f64>,
    since_best: i64,
    /// 0 stepping, 1 scoring, 2 asking `until`.
    st: u8,
    pending_score: Option<f64>,
}

impl Until {
    fn done(&self, cx: &Cx<'_>, why: &str) -> Result<TaskStep, RtError> {
        let value = match &self.best {
            Some((_, v)) => v.clone(),
            None => self.value.clone(),
        };
        let best_score = self
            .best
            .as_ref()
            .map_or_else(Value::none, |(s, _)| Value::float(*s));
        let r = rec(
            cx.heap,
            vec![
                ("value", value),
                ("rounds", Value::int(self.rounds)),
                (
                    "stopped",
                    unit(cx.p, "StopReason", why).map_err(|f| fault(cx, f))?,
                ),
                ("best_score", best_score),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    /// After a round is measured: the stop criteria, in order.
    fn decide(&mut self, cx: &mut Cx<'_>, score: Option<f64>) -> Result<TaskStep, RtError> {
        if let Some(u) = self.stop.until.clone() {
            self.st = 2;
            self.pending_score = score;
            return Ok(TaskStep::Call(u, vec![round(cx, self.rounds, score)?]));
        }
        self.rest(cx, score)
    }

    fn rest(&mut self, cx: &mut Cx<'_>, score: Option<f64>) -> Result<TaskStep, RtError> {
        if let (Some(c), Some(s), Some(prev)) = (self.stop.converged, score, self.last_score)
            && (s - prev).abs() < c
        {
            return self.done(cx, "converged");
        }
        if let Some(k) = self.stop.no_progress
            && score.is_some()
            && self.since_best >= k
        {
            return self.done(cx, "no_progress");
        }
        self.last_score = score.or(self.last_score);
        if self.rounds >= self.stop.max_rounds {
            return self.done(cx, "max_rounds");
        }
        self.st = 0;
        Ok(TaskStep::Call(self.step.clone(), vec![self.value.clone()]))
    }
}

impl Task for Until {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => {
                return Ok(TaskStep::Call(self.step.clone(), vec![self.value.clone()]));
            }
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => return Err(bad(cx, "until resumed out of order", Labels::NONE)),
            Resume::RefinementBegan(_) => {
                return Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                ));
            }
        };
        match self.st {
            0 => {
                self.rounds += 1;
                self.value = v;
                match &self.score {
                    Some(s) => {
                        self.st = 1;
                        Ok(TaskStep::Call(s.clone(), vec![self.value.clone()]))
                    }
                    None => self.decide(cx, None),
                }
            }
            1 => {
                let s = float_of(&v)
                    .ok_or_else(|| bad(cx, "a score that is not a number", v.quick()))?;
                if self.best.as_ref().is_none_or(|(b, _)| s > *b) {
                    self.best = Some((s, self.value.clone()));
                    self.since_best = 0;
                } else {
                    self.since_best += 1;
                }
                self.decide(cx, Some(s))
            }
            _ => {
                if v.as_bool() == Some(true) {
                    return self.done(cx, "until");
                }
                let s = self.pending_score.take();
                self.rest(cx, s)
            }
        }
    }
}
