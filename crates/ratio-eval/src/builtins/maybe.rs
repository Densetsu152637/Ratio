//! The `maybe` built-ins of chapter 06 (`data`): combinators on options `T?`.
//!
//! The receiver is the first parameter, so every row is also a method. An option is the value
//! itself or `none`, so the receiver's labels `Lx` are the present value's own labels or the
//! `none`'s. Every result carries `Lx`, and `filter` adds the labels of the predicate's result,
//! which decided what it kept. A value that passes through keeps its own labels. A result that
//! is itself an option collapses (`T??` is `T?`) because an option has no wrapper to nest.
//! `maybe.unwrap_or` is not a built-in: the checker resolves it to `x ?? d`, so that `d` is
//! evaluated only when `x` is `none`.

use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::Value;

use super::either::task_out_of_order;
use super::{Args, Resume, Task, TaskStep, arg, result_value};

/// What the built-in makes of its callback's result.
#[derive(Clone, Copy, Debug)]
enum Then {
    /// The result itself.
    Same,
    /// `x` when the predicate held, else `none`.
    Filter,
}

/// A built-in that calls its callback at most once: the value to return when it is not
/// needed, or the call and what to make of its result.
#[derive(Debug)]
struct Branch {
    call: Option<(Value, Vec<Value>)>,
    pass: Option<Value>,
    then: Then,
    /// The receiver, kept for `filter`.
    x: Value,
    /// The receiver's labels, added to the result.
    lx: Labels,
}

impl Task for Branch {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => Ok(match self.call.take() {
                Some((f, args)) => TaskStep::Call(f, args),
                None => TaskStep::Done(self.pass.take().unwrap_or_else(Value::none)),
            }),
            Resume::Value(v) => {
                crate::work::add(1);
                let out = match self.then {
                    Then::Same => v.with_labels(self.lx),
                    // Whether `x` was kept depended on the predicate's result.
                    Then::Filter => {
                        let decided = self.lx | v.quick();
                        if v.as_bool() == Some(true) {
                            self.x.clone().with_labels(decided)
                        } else {
                            Value::none().with_labels(decided)
                        }
                    }
                };
                Ok(TaskStep::Done(out))
            }
            Resume::Raised(_) | Resume::Charged | Resume::RefinementBegan(_) => {
                Err(task_out_of_order(cx))
            }
        }
    }
}

/// `f(x)` when `x` is present, else the receiver as it is.
fn when_present(cx: &Cx<'_>, args: &Args, then: Then) -> Result<Box<dyn Task>, RtError> {
    let x = arg(cx, args, 0)?;
    let f = arg(cx, args, 1)?;
    let (call, pass) = if x.is_none() {
        (None, Some(x.clone()))
    } else {
        (Some((f.clone(), vec![x.clone()])), None)
    };
    Ok(Box::new(Branch {
        call,
        pass,
        then,
        x: x.clone(),
        lx: x.labels,
    }))
}

/// `f()` when `x` is `none`, else the receiver as it is.
fn when_none(cx: &Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let x = arg(cx, args, 0)?;
    let f = arg(cx, args, 1)?;
    let (call, pass) = if x.is_none() {
        (Some((f.clone(), Vec::new())), None)
    } else {
        (None, Some(x.clone()))
    };
    Ok(Box::new(Branch {
        call,
        pass,
        then: Then::Same,
        x: x.clone(),
        lx: x.labels,
    }))
}

pub(super) fn map(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    when_present(cx, args, Then::Same)
}

pub(super) fn and_then(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    when_present(cx, args, Then::Same)
}

pub(super) fn filter(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    when_present(cx, args, Then::Filter)
}

pub(super) fn or_else(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    when_none(cx, args)
}

/// `unwrap_or_else`: the present value, or `f()`.
pub(super) fn unwrap_or_else(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    when_none(cx, args)
}

pub(super) fn ok_or(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (x, err) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let made = if x.is_none() {
        result_value(cx, false, err.clone())?
    } else {
        result_value(cx, true, x.clone())?
    };
    Ok(made.with_labels(x.labels))
}

/// `zip`: `(a, b)` when both are present, else `none`; both receivers' labels are on it.
pub(super) fn zip(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (a, b) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = a.labels | b.labels;
    if a.is_none() || b.is_none() {
        return Ok(Value::none().with_labels(labels));
    }
    let pair =
        Value::new_tuple(cx.heap, vec![a.clone(), b.clone()]).map_err(|f| cx.fault(f, labels))?;
    Ok(pair.with_labels(labels))
}

pub(super) fn is_some(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let x = arg(cx, args, 0)?;
    Ok(Value::bool(!x.is_none()).with_labels(x.labels))
}

pub(super) fn is_none(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let x = arg(cx, args, 0)?;
    Ok(Value::bool(x.is_none()).with_labels(x.labels))
}
