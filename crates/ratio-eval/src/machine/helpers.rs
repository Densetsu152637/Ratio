//! Free helpers of the walk: unary and field values, short-circuit and pair patterns, arms.

use ratio_ir::{ArgFrom, Loc, UnOp};

use crate::builtins::CallArgs;
use crate::error::{Kind, RtError, raise};
use crate::prepare::{NodeId, PCatch, PKind, PPat, PatId, Prepared};
use crate::value::{Repr, Value};

/// The value of a `Unary` node.
pub(super) fn unary_value(p: &Prepared, op: UnOp, v: &Value, loc: Loc) -> Result<Value, RtError> {
    let labels = v.labels;
    let r = match (op, &v.repr) {
        (UnOp::Not, Repr::Bool(b)) => Some(Value::bool(!b)),
        (UnOp::Neg, Repr::Int(i)) => i.checked_neg().map(Value::int),
        (UnOp::Neg, Repr::Float(f)) => Some(Value::float(-f)),
        (UnOp::Neg, Repr::Duration(d)) => d.checked_neg().map(Value::duration),
        (UnOp::Neg, Repr::Money(m)) => m.checked_neg().map(Value::money),
        _ => None,
    };
    r.map(|r| r.with_labels(labels))
        .ok_or_else(|| raise(p, Kind::Invalid, "negation overflowed", labels, loc))
}

/// The value of a `Field` node: a record's field (a missing optional field is `none`, with the
/// record's labels).
pub(super) fn field_value(p: &Prepared, v: &Value, name: &str, loc: Loc) -> Result<Value, RtError> {
    match &v.repr {
        Repr::Record(_) | Repr::Computed(_) | Repr::Quote(_) => Ok(v
            .field(name)
            .unwrap_or_else(|| Value::none().with_labels(v.labels))),
        _ => Err(raise(
            p,
            Kind::Invalid,
            "a field read on something that is not a record",
            v.labels,
            loc,
        )),
    }
}

/// `and`, `or` and `??`, which evaluate their right side only when the left one does not decide.
#[derive(Clone, Copy)]
pub(super) enum Short {
    And,
    Or,
    Coalesce,
}

impl Short {
    /// Whether the left side `v` is the value (the walk's `K::And`, `K::Or` and `K::Coalesce`,
    /// and the direct evaluation of simple callbacks).
    pub(super) fn decides(self, v: &Value) -> bool {
        match self {
            Short::And => v.as_bool() == Some(false),
            Short::Or => v.as_bool() == Some(true),
            Short::Coalesce => !v.is_none(),
        }
    }
}

/// A `for` loop's pattern of two parts, each a binding or `_`, and its body.
#[derive(Clone, Copy)]
pub(super) struct Pair {
    pub(super) key: PatId,
    pub(super) value: PatId,
    pub(super) body: NodeId,
}

/// The pattern of the `for` loop `pn` when it binds a map entry without needing the tuple,
/// with the fast paths on: a tuple pattern of two bindings or `_`.
pub(super) fn pair_pattern(p: &Prepared, pn: &crate::prepare::PNode) -> Option<Pair> {
    if !p.fast_paths() {
        return None;
    }
    let PKind::For(pat, _, body) = pn.kind else {
        return None;
    };
    let PPat::Tuple(parts) = p.pats.get(pat as usize)? else {
        return None;
    };
    let plain = |q: &PatId| {
        matches!(
            p.pats.get(*q as usize),
            Some(PPat::Wild | PPat::Bind(_, None))
        )
    };
    match &**parts {
        [key, value] if plain(key) && plain(value) => Some(Pair {
            key: *key,
            value: *value,
            body,
        }),
        _ => None,
    }
}

pub(super) fn arm_of(
    p: &Prepared,
    node: NodeId,
    arm: u32,
    catch: bool,
) -> Option<&crate::prepare::PArm> {
    match &p.node(node).kind {
        PKind::Match(_, arms) if !catch => arms.get(arm as usize),
        PKind::Try(_, PCatch::Arms(arms)) if catch => arms.get(arm as usize),
        _ => None,
    }
}

/// The arguments in parameter order (`None` for a default) from those written: up to three
/// inline.
pub(super) fn arrange(order: &[ArgFrom], written: Vec<Value>) -> CallArgs {
    let mut written: Vec<Option<Value>> = written.into_iter().map(Some).collect();
    let mut take = |o: &ArgFrom| match o {
        ArgFrom::Written(i) => written.get_mut(*i as usize).and_then(Option::take),
        ArgFrom::Default => None,
    };
    match order {
        [] => CallArgs::none(),
        [a] => CallArgs::Inline([take(a), None, None], 1),
        [a, b] => {
            let a = take(a);
            CallArgs::Inline([a, take(b), None], 2)
        }
        [a, b, c] => {
            let a = take(a);
            let b = take(b);
            CallArgs::Inline([a, b, take(c)], 3)
        }
        _ => CallArgs::Spilled(order.iter().map(take).collect()),
    }
}
