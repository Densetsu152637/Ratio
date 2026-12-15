//! `uncertainty` and the consensus job: how far samples agree.

use std::fmt::Debug;

use super::common::{Args, at, bad};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Decode, Job, Next, Reply, Req};
use crate::model::util::{self, Prompt, arg, invalid, rec, variant_of};
use crate::value::Value;

/// `think.uncertainty(keys)`: the entropy of the keys' distribution over `ln(n)`, 0 when all
/// are equal and 1 when all differ.
pub(crate) fn uncertainty(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let xs = at(args, 0).unwrap_or_default();
    let items = xs.elements().unwrap_or_default();
    if items.is_empty() {
        return Err(bad(cx, "`think.uncertainty` needs keys", xs.quick()));
    }
    let labels = items.iter().fold(xs.quick(), |l, k| l | k.quick());
    let mut groups: Vec<(Value, u64)> = Vec::new();
    for k in &items {
        cx.work += k.weight() * (groups.len() as u64 + 1);
        match groups.iter_mut().find(|(g, _)| crate::ops::eq(g, k)) {
            Some(g) => g.1 += 1,
            None => groups.push((k.clone(), 1)),
        }
    }
    #[allow(clippy::cast_precision_loss, reason = "counts")]
    let n = items.len() as f64;
    let h: f64 = groups
        .iter()
        .map(|(_, c)| {
            #[allow(clippy::cast_precision_loss, reason = "counts")]
            let p = *c as f64 / n;
            -p * p.ln()
        })
        .sum();
    // Grouping compared each key with each group's.
    cx.debit = cx.debit.saturating_add(cx.work.div_ceil(64));
    let u = if groups.len() < 2 {
        0.0
    } else if groups.len() == items.len() {
        1.0
    } else {
        (h / n.ln()).clamp(0.0, 1.0)
    };
    Ok(Value::float(u).with_labels(labels))
}

// ---- think.consensus, think.confidence (model-asking) ----

/// `think.consensus(answers, method, show, opts)`: `majority` and `unanimous` group the
/// answers by their `show` texts; `judge` asks a model to pick one.
#[derive(Debug)]
pub(crate) struct Consensus {
    answers: Vec<Value>,
    shown: Vec<Value>,
    show: Value,
    method: String,
    heap: Heap,
    /// The grouping's comparisons.
    work: u64,
}

impl Consensus {
    /// Reads the call's answers and grouping method; a malformed call raises before any model call.
    pub(crate) fn new(c: &Ctx, heap: Heap) -> Result<Consensus, RtError> {
        let answers = arg(c, "answers")
            .and_then(|a| a.elements())
            .unwrap_or_default();
        if answers.is_empty() {
            return Err(invalid(c, "`think.consensus` needs answers", Labels::NONE));
        }
        let method = arg(c, "method")
            .and_then(|m| variant_of(&c.p, &m).map(|v| v.1))
            .unwrap_or_else(|| "majority".to_owned());
        Ok(Consensus {
            answers,
            shown: Vec::new(),
            show: arg(c, "show").unwrap_or_default(),
            method,
            heap,
            work: 0,
        })
    }

    fn result(
        &self,
        c: &Ctx,
        value: Option<usize>,
        agreed: bool,
        members: &[bool],
    ) -> Result<Next, RtError> {
        let dissent: Vec<Value> = self
            .answers
            .iter()
            .zip(members)
            .filter(|(_, m)| !**m)
            .map(|(a, _)| a.clone())
            .collect();
        let labels = self.shown.iter().fold(Labels::NONE, |l, s| l | s.quick());
        let r = rec(
            &self.heap,
            vec![
                (
                    "value",
                    value.map_or_else(Value::none, |i| self.answers[i].clone()),
                ),
                ("agreed", Value::bool(agreed).with_labels(labels)),
                (
                    "dissent",
                    Value::list(dissent)
                        .map_err(|f| util::fault(c, f, labels))?
                        .with_labels(labels),
                ),
            ],
        )
        .map_err(|f| util::fault(c, f, labels))?;
        Ok(Next::Done(r.with_labels(labels)))
    }
}

impl Job for Consensus {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        if self.show.is_none() || matches!(self.show.repr, crate::value::Repr::Unit) {
            // The default `show` is `text.show`.
            self.shown = self
                .answers
                .iter()
                .map(|a| Value::text(&util::text_of(&c.p, a)).with_labels(a.quick()))
                .collect();
            return self.after(c);
        }
        Ok(Next::Call(self.show.clone(), vec![self.answers[0].clone()]))
    }

    fn called(&mut self, _: &mut Cx<'_>, c: &Ctx, v: Value) -> Result<Next, RtError> {
        self.shown.push(v);
        if self.shown.len() < self.answers.len() {
            return Ok(Next::Call(
                self.show.clone(),
                vec![self.answers[self.shown.len()].clone()],
            ));
        }
        self.after(c)
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        Ok(j.clone())
    }

    fn extra_steps(&self) -> u64 {
        self.work
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let n = self.answers.len();
        let i = crate::model::jobs::json_int(&r.value)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| (1..=n).contains(i))
            .ok_or_else(|| {
                util::mismatch(
                    c,
                    &[format!("/: an answer number from 1 to {n}")],
                    r.value.quick(),
                )
            })?;
        let members: Vec<bool> = (0..n).map(|k| k == i - 1).collect();
        self.result(c, Some(i - 1), true, &members)
    }
}

impl Consensus {
    fn after(&mut self, c: &Ctx) -> Result<Next, RtError> {
        let n = self.answers.len();
        if self.method == "judge" {
            let schema = "{\"type\":\"integer\"}".to_owned();
            let mut pr = Prompt::new(&c.p, &c.builtin)
                .map_err(|e| util::render_error(c, e, Labels::NONE))?;
            let r = (|| {
                pr.part("instruct", &[], Labels::NONE)?;
                for (i, s) in self.shown.iter().enumerate() {
                    pr.data(&format!("answer {}", i + 1), s)?;
                }
                pr.schema(&schema)?;
                pr.finish()
            })()
            .map_err(|e| util::render_error(c, e, Labels::NONE))?;
            return Ok(Next::Ask(Req::json(r, schema, Decode::Custom)));
        }
        // Group by shown text; the largest group (the first on ties). Each text is compared
        // with every other.
        let w: u64 = self.shown.iter().map(Value::weight).sum();
        self.work = w.saturating_mul(n as u64).div_ceil(64);
        let mut best: (usize, usize) = (0, 0);
        for i in 0..n {
            let count = self
                .shown
                .iter()
                .filter(|s| crate::ops::eq(s, &self.shown[i]))
                .count();
            if count > best.1 {
                best = (i, count);
            }
        }
        let members: Vec<bool> = self
            .shown
            .iter()
            .map(|s| crate::ops::eq(s, &self.shown[best.0]))
            .collect();
        let agreed = if self.method == "unanimous" {
            best.1 == n
        } else {
            best.1 * 2 > n
        };
        self.result(c, agreed.then_some(best.0), agreed, &members)
    }
}
