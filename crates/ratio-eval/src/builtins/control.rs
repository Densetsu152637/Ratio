//! The control built-ins: `fail`, `assert`, `result`, `ensure`, `fallback` and `formal.eval`.

use std::fmt::Debug;

use crate::error::{Kind, RtError, raise, raise_with};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::eq;
use crate::value::{Repr, Value};

use super::builtin::Args;
use super::call::{CallArgs, Resume, Task, TaskStep};
use super::helpers::{arg, opt, result_value, text};

// ---- control ----

pub(super) fn fail(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let tag = arg(cx, args, 0)?;
    let message = arg(cx, args, 1)?.clone().with_labels(tag.labels);
    let data = opt(args, 2).cloned();
    Ok(crate::error::error_value(
        cx.p,
        Kind::User(text(cx, tag)?, tag.labels),
        message,
        data,
        cx.loc,
    ))
}

pub(super) fn assert(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let cond = arg(cx, args, 0)?;
    if cond.as_bool() == Some(true) {
        return Ok(Value::unit());
    }
    let message = opt(args, 1)
        .cloned()
        .unwrap_or_else(|| Value::text("assertion failed"))
        .with_labels(cond.labels);
    Err(raise_with(cx.p, Kind::Assertion, message, None, cx.loc))
}

pub(super) fn assert_eq(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (a, b) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    if eq(a, b) {
        return Ok(Value::unit());
    }
    let labels = a.quick() | b.quick();
    let message = match opt(args, 2) {
        Some(m) if !m.is_none() => m.clone().with_labels(labels),
        _ => Value::text("assertion failed: the values differ").with_labels(labels),
    };
    Err(raise_with(cx.p, Kind::Assertion, message, None, cx.loc))
}

#[derive(Debug)]
struct ResultTask {
    f: Value,
}

impl Task for ResultTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => Ok(TaskStep::Invoke(self.f.clone(), CallArgs::none())),
            Resume::Value(v) => Ok(TaskStep::Done(result_value(cx, true, v)?)),
            Resume::Raised(e) => Ok(TaskStep::Done(result_value(cx, false, e.value)?)),
            Resume::Charged | Resume::RefinementBegan(_) => Err(raise(
                cx.p,
                Kind::Invalid,
                "a task resumed out of order",
                Labels::NONE,
                cx.loc,
            )),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

pub(super) fn result(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(ResultTask {
        f: arg(cx, args, 0)?.clone(),
    }))
}

/// `ensure(v, message)`: `v` unwrapped, or `Assertion`.
pub(super) fn ensure(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let v = arg(cx, args, 0)?;
    if !v.is_none() {
        return Ok(v.clone());
    }
    let message = arg(cx, args, 1)?.clone().with_labels(v.labels);
    Err(raise_with(cx.p, Kind::Assertion, message, None, cx.loc))
}

/// A variant's name (an `ErrorKind` in a list of kinds).
fn variant_name_of(p: &crate::prepare::Prepared, v: &Value) -> Option<String> {
    let (e, i) = match &v.repr {
        Repr::Variant(e, i, _) => (*e, *i),
        Repr::VariantP(vd) => (vd.enum_, vd.index),
        _ => return None,
    };
    Some(
        p.enums
            .get(e as usize)?
            .variants
            .get(i as usize)?
            .name
            .to_string(),
    )
}

/// `fallback(fs, on)`: each function in order, moving on only on the listed error kinds.
#[derive(Debug)]
struct FallbackTask {
    fs: Vec<Value>,
    next: usize,
    on: Vec<String>,
    labels: Labels,
}

impl Task for FallbackTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.call_next(cx),
            // Which function's value this is depended on the list and the kinds.
            Resume::Value(v) => Ok(TaskStep::Done(v.with_labels(self.labels))),
            Resume::Raised(e) => {
                let kind = e.kind(cx.p);
                if self.next < self.fs.len() && self.on.contains(&kind) {
                    return self.call_next(cx);
                }
                // Which function's error this is depended on the list: its labels.
                let mut e = e;
                if !self.labels.is_empty() {
                    e.value = e.value.clone().with_labels(self.labels);
                }
                Err(e)
            }
            Resume::Charged | Resume::RefinementBegan(_) => Err(raise(
                cx.p,
                Kind::Invalid,
                "a task resumed out of order",
                Labels::NONE,
                cx.loc,
            )),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

impl FallbackTask {
    fn call_next(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        let Some(f) = self.fs.get(self.next).cloned() else {
            return Err(raise(
                cx.p,
                Kind::Invalid,
                "`fallback` of no functions",
                self.labels,
                cx.loc,
            ));
        };
        self.next += 1;
        Ok(TaskStep::Invoke(f, CallArgs::none()))
    }
}

pub(super) fn fallback(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let fs = arg(cx, args, 0)?;
    let items = fs.elements().ok_or_else(|| {
        raise(
            cx.p,
            Kind::Invalid,
            "`fallback` takes a list of functions",
            fs.labels,
            cx.loc,
        )
    })?;
    let mut labels = fs.labels;
    let on = match opt(args, 1) {
        Some(list) => {
            labels |= list.quick();
            list.elements()
                .unwrap_or_default()
                .iter()
                .filter_map(|k| variant_name_of(cx.p, k))
                .collect()
        }
        None => [
            "ModelFailed",
            "RateLimited",
            "Timeout",
            "SchemaMismatch",
            "Unsupported",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
    };
    Ok(Box::new(FallbackTask {
        fs: items,
        next: 0,
        on,
        labels,
    }))
}

// ---- formal ----

/// `formal.eval`: the program's own formal object over its operands, by the local evaluator
/// (`crate::formal`). Its steps are its own (chapter 06, "Budgets and step charges"): each part
/// is paid, or refused with `Budget`, before the work it pays for.
pub(super) fn formal_eval(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (kind, object, operands) = (arg(cx, args, 0)?, arg(cx, args, 1)?, arg(cx, args, 2)?);
    crate::formal::eval(cx, kind, object, operands, opt(args, 3))
}
