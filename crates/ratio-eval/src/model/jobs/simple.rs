//! The jobs of one request whose reply is checked and shaped.

use std::sync::Arc;

use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Job, Next, Reply, Req};
use crate::model::quote::Plan as QuotePlan;
use crate::model::util::{self, invalid, rec, text_of, unit, variant_of};
use crate::value::Value;

use super::checks;

/// What a [`Simple`] job checks and makes of its reply.
#[derive(Debug)]
pub(super) enum Shape {
    Plain,
    Tokens,
    Judge,
    Critique,
    Verify {
        n: usize,
        heap: Heap,
    },
    Plan(usize),
    Replan(Value),
    /// A list of at most (or, `true`, exactly) this many.
    Count(usize, bool),
    Score {
        criteria: Vec<(String, f64)>,
        heap: Heap,
    },
}

use Shape::{Count, Critique, Judge, Plain, Plan, Replan, Score, Tokens, Verify};

/// One request; its reply, checked and shaped.
#[derive(Debug)]
pub(super) struct Simple {
    req: Option<Req>,
    shape: Shape,
    repairs: u32,
    /// What the reply's quotes are checked against, when its type holds a `Quote`.
    pub(super) quotes: Option<Arc<QuotePlan>>,
}

impl Simple {
    pub(super) fn new(req: Req, shape: Shape, repairs: u32) -> Simple {
        Simple {
            req: Some(req),
            shape,
            repairs,
            quotes: None,
        }
    }
}

pub(super) fn float(v: &Value, name: &str) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "a score")]
    v.field(name)
        .and_then(|x| x.as_float().or_else(|| x.as_int().map(|i| i as f64)))
}

pub(super) fn in_unit(x: Option<f64>) -> bool {
    x.is_some_and(|x| (0.0..=1.0).contains(&x))
}

impl Job for Simple {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "a job started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn quotes(&self) -> Option<Arc<QuotePlan>> {
        self.quotes.clone()
    }

    fn check(&self, c: &Ctx, v: &Value) -> Vec<String> {
        let mut out = Vec::new();
        match &self.shape {
            Judge => checks::judge(v, &mut out),
            Critique => checks::critique(c, v, &mut out),
            Verify { n, .. } => checks::verify(v, *n, &mut out),
            Plan(max) => checks::plan(c, v, *max, &mut out),
            Replan(old) => checks::replan(c, v, old, &mut out),
            Count(n, exact) => checks::count(v, *n, *exact, &mut out),
            Score { criteria, .. } => checks::score(c, v, criteria, &mut out),
            Plain | Tokens => {}
        }
        out
    }

    fn reply(&mut self, cx: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let labels = r.value.quick();
        let fault = |f| util::fault(c, f, labels);
        Ok(Next::Done(match &self.shape {
            Tokens => {
                let tokens = r.tokens.unwrap_or_default();
                rec(cx.heap, vec![("text", r.text), ("tokens", tokens)]).map_err(fault)?
            }
            // A `supported` with no citations is `unknown` (chapter 06, `think.verify`).
            Verify { heap, .. } => {
                let supported = r
                    .value
                    .field("status")
                    .and_then(|s| variant_of(&c.p, &s))
                    .is_some_and(|s| s.1 == "supported");
                let cited = r
                    .value
                    .field("citations")
                    .and_then(|x| x.elements())
                    .is_some_and(|x| !x.is_empty());
                if supported && !cited {
                    replace(
                        heap,
                        &r.value,
                        "status",
                        unit(&c.p, "VerificationStatus", "unknown").map_err(fault)?,
                    )
                    .map_err(fault)?
                } else {
                    r.value
                }
            }
            // The total is the weighted mean of the scores, computed here.
            Score { criteria, heap } => {
                let scores = r
                    .value
                    .field("scores")
                    .and_then(|s| s.elements())
                    .unwrap_or_default();
                let (mut sum, mut weights) = (0.0, 0.0);
                for s in &scores {
                    let name = s
                        .field("name")
                        .map(|n| text_of(&c.p, &n))
                        .unwrap_or_default();
                    let w = criteria
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map_or(0.0, |x| x.1);
                    sum += w * float(s, "score").unwrap_or(0.0);
                    weights += w;
                }
                let total = if weights > 0.0 { sum / weights } else { 0.0 };
                replace(
                    heap,
                    &r.value,
                    "total",
                    Value::float(total).with_labels(labels),
                )
                .map_err(fault)?
            }
            _ => r.value,
        }))
    }
}

/// `rec` with field `name` replaced by `v` (the record's other fields kept).
#[allow(
    clippy::needless_pass_by_value,
    reason = "callers build the value for it"
)]
pub(crate) fn replace(
    heap: &Heap,
    record: &Value,
    name: &str,
    v: Value,
) -> Result<Value, crate::value::Fault> {
    let crate::value::Repr::Record(r) = &record.repr else {
        return Ok(record.clone());
    };
    let fields: Vec<(&str, Value)> = r
        .layout
        .names
        .iter()
        .zip(r.items.iter())
        .map(|(n, x)| (&**n, if &**n == name { &v } else { x }.clone()))
        .collect();
    Ok(rec(heap, fields)?.with_labels(record.labels()))
}
