//! What the `think` tasks share: argument readers, limits, the round record and the stop rule.

use std::fmt::Debug;

use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::{Cx, fault_pub};
use crate::model::util::rec;
use crate::value::{Fault, Value};

/// The most samples `self_consistency` and `best_of` take.
pub const MAX_SAMPLES: i64 = 256;
/// The most rounds a loop without `max_rounds` runs.
pub const MAX_ROUNDS: i64 = 10_000;
/// The most rounds of a debate.
pub const MAX_DEBATE_ROUNDS: i64 = 20;

pub(super) type Args = [Option<Value>];

pub(super) fn at(args: &Args, i: usize) -> Option<Value> {
    args.get(i).cloned().flatten()
}

pub(super) fn bad(cx: &Cx<'_>, msg: &str, labels: Labels) -> RtError {
    raise(cx.p, Kind::Invalid, msg, labels, cx.loc)
}

pub(super) fn fault(cx: &Cx<'_>, f: Fault) -> RtError {
    fault_pub(cx.p, f, Labels::NONE, cx.loc)
}

pub(super) fn int_arg(
    cx: &Cx<'_>,
    args: &Args,
    i: usize,
    default: i64,
    lo: i64,
    hi: i64,
    name: &str,
) -> Result<i64, RtError> {
    match at(args, i) {
        None => Ok(default),
        Some(v) if v.is_none() => Ok(default),
        Some(v) => match v.as_int() {
            Some(x) if (lo..=hi).contains(&x) => Ok(x),
            _ => Err(bad(
                cx,
                &format!("`{name}` must be from {lo} to {hi}"),
                v.quick(),
            )),
        },
    }
}

pub(super) fn bool_arg(args: &Args, i: usize, default: bool) -> bool {
    at(args, i).and_then(|v| v.as_bool()).unwrap_or(default)
}

pub(super) fn float_of(v: &Value) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "a score")]
    v.as_float().or_else(|| v.as_int().map(|i| i as f64))
}

pub(super) fn list(cx: &Cx<'_>, items: Vec<Value>, labels: Labels) -> Result<Value, RtError> {
    Value::list(items)
        .map(|l| l.with_labels(labels))
        .map_err(|f| fault(cx, f))
}

pub(super) fn round(cx: &Cx<'_>, round: i64, score: Option<f64>) -> Result<Value, RtError> {
    rec(
        cx.heap,
        vec![
            ("round", Value::int(round)),
            ("score", score.map_or_else(Value::none, Value::float)),
        ],
    )
    .map_err(|f| fault(cx, f))
}

/// A `Stop` record's fields.
#[derive(Debug, Clone)]
pub(super) struct Stopping {
    pub(super) max_rounds: i64,
    pub(super) until: Option<Value>,
    pub(super) no_progress: Option<i64>,
    pub(super) converged: Option<f64>,
}

pub(super) fn stopping(
    cx: &Cx<'_>,
    stop: Option<&Value>,
    default_max: i64,
) -> Result<Stopping, RtError> {
    let f = |n: &str| stop.and_then(|s| s.field(n)).filter(|v| !v.is_none());
    let max_rounds = match f("max_rounds") {
        Some(m) => match m.as_int() {
            Some(x) if (1..=MAX_ROUNDS).contains(&x) => x,
            _ => {
                return Err(bad(
                    cx,
                    &format!("`max_rounds` must be from 1 to {MAX_ROUNDS}"),
                    m.quick(),
                ));
            }
        },
        None => default_max,
    };
    Ok(Stopping {
        max_rounds,
        until: f("until"),
        no_progress: f("no_progress").and_then(|v| v.as_int()),
        converged: f("converged").and_then(|v| float_of(&v)),
    })
}

/// The nodes of a search, addressed by the ids [`Arena::push`] issued.
///
/// Nodes are only ever added, so an id the arena issued stays valid for its whole life, and
/// every id a search holds came from the arena; that invariant is the one place indexing is
/// allowed.
#[derive(Debug)]
pub(super) struct Arena<T>(Vec<T>);

impl<T> Arena<T> {
    /// An arena holding its root, id 0.
    pub(super) fn new(root: T) -> Self {
        Self(vec![root])
    }

    /// Adds a node and returns its id.
    pub(super) fn push(&mut self, node: T) -> usize {
        self.0.push(node);
        self.0.len() - 1
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, T> {
        self.0.iter()
    }
}

impl<T> std::ops::Index<usize> for Arena<T> {
    type Output = T;

    #[allow(
        clippy::indexing_slicing,
        reason = "ids come from `push`; see the type"
    )]
    fn index(&self, id: usize) -> &T {
        &self.0[id]
    }
}

impl<T> std::ops::IndexMut<usize> for Arena<T> {
    #[allow(
        clippy::indexing_slicing,
        reason = "ids come from `push`; see the type"
    )]
    fn index_mut(&mut self, id: usize) -> &mut T {
        &mut self.0[id]
    }
}
