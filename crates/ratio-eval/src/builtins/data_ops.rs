//! The `map`, `json` and `math` built-ins of the first stages.

use crate::error::{Kind, RtError, raise, raise_with};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::cmp_natural;
use crate::plist::List;
use crate::value::{Fault, Json, Repr, Value};

use super::builtin::Args;
use super::helpers::{arg, map, new_list, text};

// ---- map ----

pub(super) fn map_get(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (m, k) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = m.labels | k.labels;
    Ok(match map(cx, m)?.get_entry(k) {
        Some((stored, v)) => v.clone().with_labels(labels | stored.quick() | k.quick()),
        // A miss depends on every key the probe was compared with.
        None => Value::none().with_labels(labels | m.quick()),
    })
}

pub(super) fn map_set(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (m, k, v) = (arg(cx, args, 0)?, arg(cx, args, 1)?, arg(cx, args, 2)?);
    // Whether the key set grew depends on the key, and on the keys it was compared with.
    let (_, path) = map(cx, m)?.probe(k);
    let labels = m.labels | k.labels | path;
    let out = map(cx, m)?
        .insert(cx.heap, k.clone(), v.clone())
        .map_err(|f| cx.fault(f, labels))?;
    Ok(Value::new_map(out).with_labels(labels))
}

pub(super) fn map_keys(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let m = arg(cx, args, 0)?;
    let mut keys = Vec::new();
    let mut own = m.labels;
    map(cx, m)?.for_each(&mut |k, _| {
        own |= k.quick();
        keys.push(k.clone().with_labels(m.labels));
    });
    new_list(cx, keys, own)
}

// ---- json ----

pub(super) fn json_parse(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let s = arg(cx, args, 0)?;
    crate::json::parse(cx.heap, text(cx, s)?, s.labels).map_err(|f| cx.fault(f, s.labels))
}

pub(super) fn json_encode(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let v = arg(cx, args, 0)?;
    let Some(&t) = cx.type_args.first() else {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "json.encode without a type",
            Labels::NONE,
            cx.loc,
        ));
    };
    crate::json::encode(cx.p, cx.heap, v, t, &[], 0).map_err(|f| cx.fault(f, v.quick()))
}

pub(super) fn json_decode(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let j = arg(cx, args, 0)?;
    let Some(&t) = cx.type_args.first() else {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "json.decode without a type",
            Labels::NONE,
            cx.loc,
        ));
    };
    match crate::json::decode(cx.p, cx.heap, j, t).map_err(|f| cx.fault(f, j.quick()))? {
        Ok(v) => Ok(v),
        Err(violations) => {
            let labels = j.quick();
            let items: Result<Vec<Value>, Fault> = violations
                .iter()
                .map(|v| {
                    let s = crate::value::Str::new(cx.heap, v.clone())?;
                    Ok(Value::new_json(cx.heap, Json::Str(s))?.with_labels(labels))
                })
                .collect();
            let items = items.map_err(|f| cx.fault(f, labels))?;
            let data = List::from_vec(cx.heap, items)
                .and_then(|l| Value::new_json(cx.heap, Json::Array(l)))
                .map_err(|f| cx.fault(f, labels))?
                .with_labels(labels);
            let message = Value::text(&format!(
                "the JSON does not match the type: {}",
                violations.join("; ")
            ))
            .with_labels(labels);
            Err(raise_with(
                cx.p,
                Kind::SchemaMismatch,
                message,
                Some(data),
                cx.loc,
            ))
        }
    }
}

pub(super) fn json_get(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (j, ptr) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    let labels = ptr.labels;
    // A hit or a miss: the pointer's labels reach it either way.
    Ok(crate::json::get(j, text(cx, ptr)?)
        .map_err(|f| cx.fault(f, labels))?
        .with_labels(labels))
}

// ---- math ----

pub(super) fn math_abs(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let x = arg(cx, args, 0)?;
    let v = match x.repr {
        Repr::Int(i) => i.checked_abs().map(Value::int),
        Repr::Float(f) => Some(Value::float(f.abs())),
        Repr::Duration(d) => d.checked_abs().map(Value::duration),
        Repr::Money(m) => m.checked_abs().map(Value::money),
        _ => None,
    };
    v.map(|v| v.with_labels(x.labels)).ok_or_else(|| {
        raise(
            cx.p,
            Kind::Invalid,
            "`math.abs` overflowed",
            x.labels,
            cx.loc,
        )
    })
}

fn min_max(cx: &Cx<'_>, args: &Args, max: bool) -> Result<Value, RtError> {
    let (a, b) = (arg(cx, args, 0)?, arg(cx, args, 1)?);
    // Which value is picked depends on all of both.
    let labels = a.quick() | b.quick();
    // IEEE 754 minNum / maxNum: a NaN operand gives the other.
    if let (Repr::Float(x), Repr::Float(y)) = (&a.repr, &b.repr) {
        return Ok(Value::float(if max { x.max(*y) } else { x.min(*y) }).with_labels(labels));
    }
    let pick_a = match cmp_natural(a, b) {
        std::cmp::Ordering::Less => !max,
        std::cmp::Ordering::Greater => max,
        std::cmp::Ordering::Equal => true,
    };
    Ok(if pick_a { a.clone() } else { b.clone() }.with_labels(labels))
}

pub(super) fn math_min(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    min_max(cx, args, false)
}

pub(super) fn math_max(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    min_max(cx, args, true)
}
