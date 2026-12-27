//! `check`: a value held to a list of checks.

use std::fmt::Debug;

use super::common::{Args, at, bad, fault, list};
use super::labelling::Labelling;
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::rec;
use crate::value::Value;

/// `think.check(value, checks)`: every check runs; one that raises fails with its error.
#[allow(
    clippy::unnecessary_wraps,
    reason = "the shape of every task built-in's constructor"
)]
pub(crate) fn check(_cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(Labelling::new(Checks {
        value: at(args, 0).unwrap_or_default(),
        todo: at(args, 1)
            .and_then(|c| c.elements())
            .unwrap_or_default()
            .into(),
        current: None,
        results: Vec::new(),
        passed: true,
    })))
}

#[derive(Debug)]
struct Checks {
    value: Value,
    todo: std::collections::VecDeque<Value>,
    current: Option<Value>,
    results: Vec<Value>,
    passed: bool,
}

impl Checks {
    fn record(&mut self, cx: &Cx<'_>, ok: bool, error: Value) -> Result<(), RtError> {
        let name = self
            .current
            .take()
            .and_then(|c| c.field("name"))
            .unwrap_or_default();
        self.passed &= ok;
        self.results.push(
            rec(
                cx.heap,
                vec![("name", name), ("ok", Value::bool(ok)), ("error", error)],
            )
            .map_err(|f| fault(cx, f))?,
        );
        Ok(())
    }
}

impl Task for Checks {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Value(v) => {
                let ok = v.as_bool() == Some(true);
                self.record(cx, ok, Value::none())?;
            }
            Resume::Raised(e) => self.record(cx, false, e.value)?,
            Resume::Start | Resume::Charged => {}
            Resume::RefinementBegan(_) => {
                return Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                ));
            }
        }
        if let Some(c) = self.todo.pop_front() {
            let run = c.field("run").unwrap_or_default();
            self.current = Some(c);
            return Ok(TaskStep::Call(run, vec![self.value.clone()]));
        }
        let results = list(cx, std::mem::take(&mut self.results), Labels::NONE)?;
        let r = rec(
            cx.heap,
            vec![("passed", Value::bool(self.passed)), ("results", results)],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    fn catches(&self) -> bool {
        true
    }
}
