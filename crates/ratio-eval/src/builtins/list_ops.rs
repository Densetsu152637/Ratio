//! The `list` built-ins of the first stages, and the tasks that call back over a list.

use std::fmt::Debug;

use crate::error::{Kind, RtError, raise};
use crate::heap::{Charge, cost};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::{cmp_natural, eq};
use crate::plist::{Cursor, List};
use crate::value::{Fault, Repr, Value};

use super::builtin::Args;
use super::call::{CallArgs, Resume, Task, TaskStep};
use super::helpers::{arg, int, list, new_list, opt};
use super::util;

// ---- list ----

pub(super) fn list_len(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let xs = arg(cx, args, 0)?;
    let n = i64::try_from(list(cx, xs)?.len()).unwrap_or(i64::MAX);
    Ok(Value::int(n).with_labels(xs.labels))
}

pub(super) fn list_get(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (xs, i) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let l = list(cx, xs)?;
    let labels = xs.labels | i.labels;
    let idx = int(cx, i)?;
    let len = i64::try_from(l.len()).unwrap_or(i64::MAX);
    let at = if idx < 0 {
        len.checked_add(idx)
    } else {
        Some(idx)
    };
    Ok(
        match at
            .and_then(|a| u64::try_from(a).ok())
            .and_then(|a| l.get(a))
        {
            Some(v) => v.clone().with_labels(labels),
            None => Value::none().with_labels(labels),
        },
    )
}

pub(super) fn list_first(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let xs = arg(cx, args, 0)?;
    Ok(match list(cx, xs)?.get(0) {
        Some(v) => v.clone().with_labels(xs.labels),
        None => Value::none().with_labels(xs.labels),
    })
}

pub(super) fn list_push(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (xs, x) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let l = list(cx, xs)?
        .push(cx.heap, x.clone())
        .map_err(|f| cx.fault(f, xs.labels))?;
    Ok(Value::new_list(l).with_labels(xs.labels))
}

/// Read by leaves, stopping at the first equal element: the charge was debited before,
/// whatever the outcome, and the labels are every element's whether or not it was reached.
pub(super) fn list_contains(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (xs, x) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let found = list(cx, xs)?
        .leaves()
        .any(|leaf| leaf.iter().any(|v| eq(v, x)));
    Ok(Value::bool(found).with_labels(xs.quick() | x.quick()))
}

pub(super) fn list_take(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (xs, n) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let count = u64::try_from(int(cx, n)?).unwrap_or(0);
    let labels = xs.labels | n.labels;
    let l = list(cx, xs)?
        .slice(cx.heap, 0, count)
        .map_err(|f| cx.fault(f, labels))?;
    Ok(Value::new_list(l).with_labels(labels))
}

pub(super) fn list_sum(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let xs = arg(cx, args, 0)?;
    let labels = xs.quick();
    let zero = match cx
        .type_args
        .first()
        .and_then(|t| cx.p.types.get(*t as usize))
    {
        Some(ratio_ir::Type::Float) => Value::float(0.0),
        Some(ratio_ir::Type::Duration) => Value::duration(0),
        Some(ratio_ir::Type::Money) => Value::money(0),
        _ => Value::int(0),
    };
    match sum_of(list(cx, xs)?, zero) {
        Ok(acc) => Ok(acc.with_labels(labels)),
        Err(e) => Err(raise(
            cx.p,
            Kind::Invalid,
            &e.message(ratio_ir::BinOp::Add),
            labels,
            cx.loc,
        )),
    }
}

/// A running sum (`list.sum`): an `Int` or a `Float` in a machine word while the elements are
/// of its type, anything else (`Duration`, `Money`, a mixed list) as a value.
enum Sum {
    Int(i64),
    Float(f64),
    Other(Value),
}

impl Sum {
    fn of(v: Value) -> Sum {
        match v.repr {
            Repr::Int(i) => Sum::Int(i),
            Repr::Float(f) => Sum::Float(f),
            _ => Sum::Other(v),
        }
    }

    fn value(self) -> Value {
        match self {
            Sum::Int(i) => Value::int(i),
            Sum::Float(f) => Value::float(f),
            Sum::Other(v) => v,
        }
    }
}

/// `zero` plus every element of `l` in index order with plain `+` (E-1): the operations
/// [`crate::ops::arith`] does, read by leaves, stopping at the first that fails.
fn sum_of(l: &List, zero: Value) -> Result<Value, crate::ops::ArithError> {
    let mut acc = Sum::of(zero);
    for leaf in l.leaves() {
        for v in leaf {
            acc = match (acc, &v.repr) {
                (Sum::Int(a), Repr::Int(b)) => {
                    Sum::Int(a.checked_add(*b).ok_or(crate::ops::ArithError::Overflow)?)
                }
                (Sum::Float(a), Repr::Float(b)) => Sum::Float(a + b),
                (acc, _) => Sum::of(crate::ops::arith(ratio_ir::BinOp::Add, &acc.value(), v)?),
            };
        }
    }
    Ok(acc.value())
}

/// Shared state of the tasks that walk a list calling `f` on each element.
#[derive(Debug)]
pub(super) struct Walk {
    pub(super) items: Cursor,
    pub(super) f: Value,
    /// The list's own labels: added to every element read.
    pub(super) own: Labels,
}

impl Walk {
    pub(super) fn new(cx: &Cx<'_>, args: &Args) -> Result<Walk, RtError> {
        let xs = arg(cx, args, 0)?;
        let f = arg(cx, args, 1)?.clone();
        Ok(Walk {
            items: list(cx, xs)?.cursor(),
            f,
            own: xs.labels,
        })
    }

    pub(super) fn next(&mut self) -> Option<Value> {
        self.items.next().map(|v| v.with_labels(self.own))
    }
}

/// A result being gathered by a built-in, charged to the heap as it grows (one slot per
/// element) and given back when dropped.
#[derive(Debug)]
struct Buf {
    items: Vec<Value>,
    charge: Charge,
}

impl Buf {
    fn new() -> Buf {
        Buf {
            items: Vec::new(),
            charge: Charge::none(),
        }
    }

    fn push(&mut self, cx: &Cx<'_>, v: Value) -> Result<(), RtError> {
        self.charge
            .grow(cx.heap, cost::SLOT)
            .map_err(|_| cx.fault(Fault::Heap, Labels::NONE))?;
        self.items.push(v);
        Ok(())
    }

    fn take(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.items)
    }
}

#[derive(Debug)]
struct MapTask {
    walk: Walk,
    out: Buf,
}

impl Task for MapTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        if let Resume::Value(v) = input {
            self.out.push(cx, v)?;
        }
        match self.walk.next() {
            Some(x) => Ok(TaskStep::Invoke(self.walk.f.clone(), CallArgs::one(x))),
            None => Ok(TaskStep::Done(new_list(
                cx,
                self.out.take(),
                self.walk.own,
            )?)),
        }
    }
}

pub(super) fn list_map(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(MapTask {
        walk: Walk::new(cx, args)?,
        out: Buf::new(),
    }))
}

/// `filter` and `filter_map`: which elements survive depends on the callback's results, so
/// their labels become the result list's own labels.
#[derive(Debug)]
struct FilterTask {
    walk: Walk,
    out: Buf,
    current: Option<Value>,
    decided: Labels,
    keep_result: bool,
}

impl Task for FilterTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        if let Resume::Value(v) = input {
            self.decided |= v.labels;
            let item = self.current.take();
            if self.keep_result {
                if !v.is_none() {
                    self.out.push(cx, v)?;
                }
            } else if v.as_bool() == Some(true)
                && let Some(item) = item
            {
                self.out.push(cx, item)?;
            }
        }
        match self.walk.next() {
            Some(x) => {
                self.current = Some(x.clone());
                Ok(TaskStep::Invoke(self.walk.f.clone(), CallArgs::one(x)))
            }
            None => Ok(TaskStep::Done(new_list(
                cx,
                self.out.take(),
                self.walk.own | self.decided,
            )?)),
        }
    }
}

pub(super) fn list_filter(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(FilterTask {
        walk: Walk::new(cx, args)?,
        out: Buf::new(),
        current: None,
        decided: Labels::NONE,
        keep_result: false,
    }))
}

pub(super) fn list_filter_map(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(FilterTask {
        walk: Walk::new(cx, args)?,
        out: Buf::new(),
        current: None,
        decided: Labels::NONE,
        keep_result: true,
    }))
}

#[derive(Debug)]
struct FoldTask {
    items: Cursor,
    own: Labels,
    f: Value,
    acc: Option<Value>,
}

impl Task for FoldTask {
    fn resume(&mut self, _cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        if let Resume::Value(v) = input {
            self.acc = Some(v);
        }
        let acc = self.acc.take().unwrap_or_else(Value::unit);
        match self.items.next() {
            Some(x) => Ok(TaskStep::Invoke(
                self.f.clone(),
                CallArgs::two(acc, x.with_labels(self.own)),
            )),
            // How many steps were folded depends on the list's own labels.
            None => Ok(TaskStep::Done(acc.with_labels(self.own))),
        }
    }
}

pub(super) fn list_fold(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let xs = arg(cx, args, 0)?;
    Ok(Box::new(FoldTask {
        items: list(cx, xs)?.cursor(),
        own: xs.labels,
        acc: Some(arg(cx, args, 1)?.clone()),
        f: arg(cx, args, 2)?.clone(),
    }))
}

#[derive(Debug)]
struct SortTask {
    items: Vec<Value>,
    /// The heap charge of `items`.
    _items_charge: Charge,
    keys: Buf,
    f: Value,
    descending: bool,
    own: Labels,
    /// Whether the comparisons' charge was debited.
    charged: bool,
}

impl Task for SortTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        if let Resume::Value(k) = input {
            self.keys.push(cx, k)?;
        }
        if let Some(x) = self.items.get(self.keys.items.len()) {
            return Ok(TaskStep::Invoke(self.f.clone(), CallArgs::one(x.clone())));
        }
        if !self.charged {
            // Comparing keys walks them: on top of the class's `n * log2(n + 1)`, the keys'
            // weight times the comparisons each takes part in.
            self.charged = true;
            let n = self.items.len() as u64;
            let weight = self
                .keys
                .items
                .iter()
                .fold(0u64, |w, k| w.saturating_add(k.weight()));
            return Ok(TaskStep::Charge(
                weight.saturating_mul(crate::ops::log_work(n)).div_ceil(64),
            ));
        }
        let keys = &self.keys.items;
        let descending = self.descending;
        let order = util::merge_sort(cx, self.items.len(), &|i| keys[i].weight(), &mut |a, b| {
            if descending {
                cmp_natural(&keys[b], &keys[a])
            } else {
                cmp_natural(&keys[a], &keys[b])
            }
        })?;
        // The order depends on every key.
        let decided = self.keys.items.iter().fold(self.own, |l, k| l | k.quick());
        let mut out = util::Gather::with_capacity(cx, order.indexes.len() as u64, decided)?;
        for &i in &order.indexes {
            out.push(cx, self.items[i].clone())?;
        }
        Ok(TaskStep::Done(out.finish(cx, decided)?))
    }
}

pub(super) fn list_sort_by(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let xs = arg(cx, args, 0)?;
    let own = xs.labels;
    let source = list(cx, xs)?;
    // The copy the sort works on is charged before it is made.
    let mut items_charge = Charge::none();
    items_charge
        .grow(cx.heap, cost::SLOT.saturating_mul(source.len()))
        .map_err(|_| cx.fault(Fault::Heap, Labels::NONE))?;
    // Read by leaves, each element given the list's own labels as it is copied.
    let mut items: Vec<Value> = Vec::with_capacity(usize::try_from(source.len()).unwrap_or(0));
    for leaf in source.leaves() {
        items.extend(leaf.iter().map(|v| v.clone().with_labels(own)));
    }
    let descending = opt(args, 2).and_then(Value::as_bool).unwrap_or(false);
    Ok(Box::new(SortTask {
        keys: Buf::new(),
        items,
        _items_charge: items_charge,
        f: arg(cx, args, 1)?.clone(),
        descending,
        own: own | opt(args, 2).map_or(Labels::NONE, |d| d.labels),
        charged: false,
    }))
}
