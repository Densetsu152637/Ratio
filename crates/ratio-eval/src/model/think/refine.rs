//! `refine`: critique-and-revise rounds.

use std::fmt::Debug;

use super::common::{Args, Stopping, at, bad, fault, list, round, stopping};
use super::labelling::Labelling;
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::{rec, unit};
use crate::value::Value;

/// `think.refine(draft, critique, revise, stop)`.
pub(crate) fn refine(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let stop = stopping(cx, at(args, 3).as_ref(), 3)?;
    Ok(Box::new(Labelling::new(Refine {
        value: at(args, 0).unwrap_or_default(),
        critique: at(args, 1).unwrap_or_default(),
        revise: at(args, 2).unwrap_or_default(),
        stop,
        rounds: 0,
        history: Vec::new(),
        st: RefineSt::Critique,
    })))
}

#[derive(Debug)]
enum RefineSt {
    Critique,
    /// Asked `until` about the critique.
    Until(Value),
    Revise,
}

#[derive(Debug)]
struct Refine {
    value: Value,
    critique: Value,
    revise: Value,
    stop: Stopping,
    rounds: i64,
    history: Vec<Value>,
    st: RefineSt,
}

impl Refine {
    fn done(&mut self, cx: &Cx<'_>, why: &str) -> Result<TaskStep, RtError> {
        let history = list(cx, std::mem::take(&mut self.history), Labels::NONE)?;
        let r = rec(
            cx.heap,
            vec![
                ("value", self.value.clone()),
                ("rounds", Value::int(self.rounds)),
                ("history", history),
                (
                    "stopped",
                    unit(cx.p, "StopReason", why).map_err(|f| fault(cx, f))?,
                ),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    fn after_critique(&mut self, cx: &mut Cx<'_>, c: &Value) -> Result<TaskStep, RtError> {
        if c.field("pass").and_then(|p| p.as_bool()) == Some(true) {
            return self.done(cx, "until");
        }
        if self.rounds >= self.stop.max_rounds {
            return self.done(cx, "max_rounds");
        }
        self.st = RefineSt::Revise;
        Ok(TaskStep::Call(
            self.revise.clone(),
            vec![self.value.clone(), c.clone()],
        ))
    }
}

impl Task for Refine {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => {
                self.rounds = 1;
                return Ok(TaskStep::Call(
                    self.critique.clone(),
                    vec![self.value.clone()],
                ));
            }
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => return Err(bad(cx, "refine resumed out of order", Labels::NONE)),
            Resume::RefinementBegan(_) => {
                return Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                ));
            }
        };
        match std::mem::replace(&mut self.st, RefineSt::Critique) {
            RefineSt::Critique => {
                self.history.push(v.clone());
                if let Some(u) = self.stop.until.clone() {
                    self.st = RefineSt::Until(v);
                    return Ok(TaskStep::Call(u, vec![round(cx, self.rounds, None)?]));
                }
                self.after_critique(cx, &v)
            }
            RefineSt::Until(c) => {
                if v.as_bool() == Some(true) {
                    return self.done(cx, "until");
                }
                self.after_critique(cx, &c)
            }
            RefineSt::Revise => {
                self.value = v;
                self.rounds += 1;
                Ok(TaskStep::Call(
                    self.critique.clone(),
                    vec![self.value.clone()],
                ))
            }
        }
    }
}
