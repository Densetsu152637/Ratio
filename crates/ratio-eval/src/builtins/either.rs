//! The `either` built-ins of chapter 06 (`data`): combinators on `Result<T>`.
//!
//! The receiver is the first parameter, so every row is also a method. Every result carries the
//! labels of everything that decided it: the receiver's own labels `Lr` (which variant it is) are
//! added to whatever the call returns on either branch, and a value read out of the receiver
//! takes them too, as a value read out of any container does. A callback result that decided a
//! choice is added by the built-ins that make one (`traverse`). A `Result` passed through as it
//! is keeps its labels. A built-in that takes a callback is `const` (one step) plus the callback's
//! own steps; `sequence` and `traverse` are `linear` and stop at the first `Err`, as `list.any`
//! stops.

use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{Repr, Value};

use super::util::{Gather, Pace};
use super::{Args, Resume, Task, TaskStep, Walk, arg, list as xs_of, result_value};

fn invalid(cx: &Cx<'_>, message: &str, labels: Labels) -> RtError {
    raise(cx.p, Kind::Invalid, message, labels, cx.loc)
}

/// The refusal of a task resumed with an input it never asks for.
pub(super) fn task_out_of_order(cx: &Cx<'_>) -> RtError {
    invalid(cx, "a task resumed out of order", Labels::NONE)
}

/// Whether a `Result` is an `Ok`, and what it holds, with the result's own labels added (a
/// value read out of a container takes the container's own labels).
pub(super) fn split(cx: &Cx<'_>, r: &Value) -> Result<(bool, Value), RtError> {
    let Repr::VariantP(vd) = &r.repr else {
        return Err(invalid(cx, "expected a `Result`", r.labels));
    };
    if vd.enum_ != cx.p.rt.result {
        return Err(invalid(cx, "expected a `Result`", r.labels));
    }
    let ok = cx.p.enums[vd.enum_ as usize].variant("Ok") == Some(vd.index);
    let inner = vd
        .payload
        .field(if ok { "value" } else { "error" })
        .ok_or_else(|| invalid(cx, "a malformed `Result`", r.labels))?;
    Ok((ok, inner.with_labels(r.labels)))
}

/// What the built-in does with what its callback returns.
#[derive(Clone, Copy, Debug)]
enum Then {
    /// `Ok { v }`.
    WrapOk,
    /// `Err { v }`.
    WrapErr,
    /// `v` itself.
    Same,
}

/// A built-in that calls its callback at most once, or none: the pass-through value (the
/// receiver, when the callback is not needed), or the call and what to make of its result.
#[derive(Debug)]
struct Branch {
    call: Option<(Value, Vec<Value>)>,
    pass: Option<Value>,
    then: Then,
    /// The receiver's own labels, added to the result.
    lr: Labels,
}

impl Task for Branch {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => Ok(match self.call.take() {
                Some((f, args)) => TaskStep::Call(f, args),
                None => TaskStep::Done(self.pass.take().unwrap_or_else(Value::unit)),
            }),
            Resume::Value(v) => {
                let out = match self.then {
                    Then::WrapOk => result_value(cx, true, v)?,
                    Then::WrapErr => result_value(cx, false, v)?,
                    Then::Same => v,
                };
                Ok(TaskStep::Done(out.with_labels(self.lr)))
            }
            Resume::Raised(_) | Resume::Charged | Resume::RefinementBegan(_) => {
                Err(task_out_of_order(cx))
            }
        }
    }
}

/// The callback of a branching combinator: called with `on` when the receiver is an `Ok`
/// (`on_ok`) or an `Err`, else the receiver is the result.
fn branch(cx: &Cx<'_>, args: &Args, on_ok: bool, then: Then) -> Result<Box<dyn Task>, RtError> {
    let r = arg(cx, args, 0)?;
    let f = arg(cx, args, 1)?;
    let (ok, inner) = split(cx, r)?;
    let (call, pass) = if ok == on_ok {
        (Some((f.clone(), vec![inner])), None)
    } else {
        (None, Some(r.clone()))
    };
    Ok(Box::new(Branch {
        call,
        pass,
        then,
        lr: r.labels,
    }))
}

pub(super) fn map(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    branch(cx, args, true, Then::WrapOk)
}

pub(super) fn and_then(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    branch(cx, args, true, Then::Same)
}

pub(super) fn map_err(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    branch(cx, args, false, Then::WrapErr)
}

pub(super) fn or_else(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    branch(cx, args, false, Then::Same)
}

/// `unwrap_or_else`: the `Ok` value, or `f(e)`; either way it is the result, not the receiver.
pub(super) fn unwrap_or_else(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let r = arg(cx, args, 0)?;
    let f = arg(cx, args, 1)?;
    let (ok, inner) = split(cx, r)?;
    let (call, pass) = if ok {
        (None, Some(inner))
    } else {
        (Some((f.clone(), vec![inner])), None)
    };
    Ok(Box::new(Branch {
        call,
        pass,
        then: Then::Same,
        lr: r.labels,
    }))
}

pub(super) fn unwrap_or(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (r, d) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let (ok, inner) = split(cx, r)?;
    let chosen = if ok { inner } else { d.clone() };
    Ok(chosen.with_labels(r.labels))
}

/// `or_raise`: the `Ok` value, or `raise e`, with the receiver's labels added to the error
/// value's own labels (so its kind, message and data read as labelled). The target of `?`.
pub(super) fn or_raise(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let r = arg(cx, args, 0)?;
    let (ok, inner) = split(cx, r)?;
    if ok {
        return Ok(inner);
    }
    Err(RtError {
        value: inner,
        class: ErrClass::Catchable,
        scope: 0,
    })
}

pub(super) fn ok(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let r = arg(cx, args, 0)?;
    let (ok, inner) = split(cx, r)?;
    let chosen = if ok { inner } else { Value::none() };
    Ok(chosen.with_labels(r.labels))
}

pub(super) fn is_ok(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let r = arg(cx, args, 0)?;
    Ok(Value::bool(split(cx, r)?.0).with_labels(r.labels))
}

pub(super) fn is_err(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let r = arg(cx, args, 0)?;
    Ok(Value::bool(!split(cx, r)?.0).with_labels(r.labels))
}

/// `zip`: the first `Err` in argument order, else `Ok { (x, y) }`; both receivers' labels are
/// on the result.
pub(super) fn zip(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (a, b) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = a.labels | b.labels;
    let (a_ok, x) = split(cx, a)?;
    if !a_ok {
        return Ok(a.clone().with_labels(labels));
    }
    let (b_ok, y) = split(cx, b)?;
    if !b_ok {
        return Ok(b.clone().with_labels(labels));
    }
    let pair = Value::new_tuple(cx.heap, vec![x, y]).map_err(|f| cx.fault(f, labels))?;
    Ok(result_value(cx, true, pair)?.with_labels(labels))
}

/// `sequence`: the first `Err` by index, else `Ok` of the values. Its own labels are the
/// list's and those of every element read (which element failed first depends on each one
/// before it).
pub(super) fn sequence(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let rs = arg(cx, args, 0)?;
    let mut labels = rs.labels;
    let mut out = Gather::new();
    let mut pace = Pace::new();
    for r in xs_of(cx, rs)?.iter() {
        pace.tick(cx, 1)?;
        labels |= r.labels;
        let (ok, inner) = split(cx, r)?;
        if !ok {
            return Ok(r.clone().with_labels(labels));
        }
        out.push(cx, inner)?;
    }
    let values = out.finish(cx, Labels::NONE)?;
    Ok(result_value(cx, true, values)?.with_labels(labels))
}

/// `traverse`: calls `f` on each element in order and stops calling it at the first `Err`.
#[derive(Debug)]
struct Traverse {
    walk: Walk,
    out: Gather,
    /// The labels of every callback result read: which one failed first depends on each one
    /// before it.
    decided: Labels,
}

impl Task for Traverse {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => {}
            Resume::Value(r) => {
                crate::work::add(1);
                self.decided |= r.labels;
                let (ok, inner) = split(cx, &r)?;
                if !ok {
                    return Ok(TaskStep::Done(r.with_labels(self.walk.own | self.decided)));
                }
                self.out.push(cx, inner)?;
            }
            Resume::Raised(_) | Resume::Charged | Resume::RefinementBegan(_) => {
                return Err(task_out_of_order(cx));
            }
        }
        if let Some(x) = self.walk.next() {
            return Ok(TaskStep::Call(self.walk.f.clone(), vec![x]));
        }
        let labels = self.walk.own | self.decided;
        let out = std::mem::replace(&mut self.out, Gather::new());
        let values = out.finish(cx, Labels::NONE)?;
        Ok(TaskStep::Done(
            result_value(cx, true, values)?.with_labels(labels),
        ))
    }
}

pub(super) fn traverse(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(Traverse {
        walk: Walk::new(cx, args)?,
        out: Gather::new(),
        decided: Labels::NONE,
    }))
}
