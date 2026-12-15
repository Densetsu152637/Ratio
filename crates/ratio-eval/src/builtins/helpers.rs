//! The argument readers and value builders the built-ins share.

use crate::error::{Kind, RtError, raise};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Repr, Value};
use ratio_ir::Loc;

use super::builtin::Args;

// ---- helpers ----

pub(super) fn arg<'a>(cx: &Cx<'_>, args: &'a Args, i: usize) -> Result<&'a Value, RtError> {
    args.get(i).and_then(Option::as_ref).ok_or_else(|| {
        raise(
            cx.p,
            Kind::Invalid,
            "a built-in was called without a required argument",
            Labels::NONE,
            cx.loc,
        )
    })
}

pub(super) fn opt(args: &Args, i: usize) -> Option<&Value> {
    args.get(i).and_then(Option::as_ref)
}

pub(super) fn text<'a>(cx: &Cx<'_>, v: &'a Value) -> Result<&'a str, RtError> {
    v.as_text()
        .ok_or_else(|| raise(cx.p, Kind::Invalid, "expected text", v.labels, cx.loc))
}

pub(super) fn int(cx: &Cx<'_>, v: &Value) -> Result<i64, RtError> {
    v.as_int()
        .ok_or_else(|| raise(cx.p, Kind::Invalid, "expected an Int", v.labels, cx.loc))
}

pub(super) fn list<'a>(cx: &Cx<'_>, v: &'a Value) -> Result<&'a List, RtError> {
    match &v.repr {
        Repr::List(l) => Ok(l),
        _ => Err(raise(
            cx.p,
            Kind::Invalid,
            "expected a list",
            v.labels,
            cx.loc,
        )),
    }
}

pub(super) fn map<'a>(cx: &Cx<'_>, v: &'a Value) -> Result<&'a crate::pmap::Map, RtError> {
    match &v.repr {
        Repr::Map(m) => Ok(m),
        _ => Err(raise(
            cx.p,
            Kind::Invalid,
            "expected a map",
            v.labels,
            cx.loc,
        )),
    }
}

pub(super) fn new_text(cx: &Cx<'_>, s: String, labels: Labels) -> Result<Value, RtError> {
    Value::new_text(cx.heap, s)
        .map(|v| v.with_labels(labels))
        .map_err(|f| cx.fault(f, labels))
}

pub(super) fn new_list(cx: &Cx<'_>, items: Vec<Value>, own: Labels) -> Result<Value, RtError> {
    List::from_vec(cx.heap, items)
        .map(|l| Value::new_list(l).with_labels(own))
        .map_err(|f| cx.fault(f, own))
}

/// `Result.Ok { value }` or `Result.Err { error }`.
pub(super) fn result_value(cx: &Cx<'_>, ok: bool, v: Value) -> Result<Value, RtError> {
    result_variant(cx.p, cx.heap, ok, v, cx.loc)
}

/// `Result.Ok { value }` or `Result.Err { error }`, charged to `heap`.
pub(crate) fn result_variant(
    p: &Prepared,
    heap: &Heap,
    ok: bool,
    v: Value,
    loc: Loc,
) -> Result<Value, RtError> {
    let e = p.rt.result;
    let index = p.enums[e as usize]
        .variant(if ok { "Ok" } else { "Err" })
        .unwrap_or(0);
    let layout = p.layout_of(e, index).cloned().ok_or_else(|| {
        raise(
            p,
            Kind::Invalid,
            "the prelude's Result has no payload",
            Labels::NONE,
            loc,
        )
    })?;
    let fault = |f| crate::machine::fault_pub(p, f, Labels::NONE, loc);
    let payload = Value::new_record(heap, layout, vec![v]).map_err(fault)?;
    Value::new_variant(heap, e, index, p.variant_weight(e, index), Some(payload)).map_err(fault)
}
