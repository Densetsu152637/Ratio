//! The confidence job: a stated confidence, read from the model's answer or its log probabilities.

use std::fmt::Debug;

use crate::error::{Kind, RtError, raise};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Decode, Job, Next, Reply, Req};
use crate::model::util::{self, Prompt, arg, invalid, rec, unit, variant_of};
use crate::value::Value;

/// `think.confidence(question, answer, method, n, opts)`.
#[derive(Debug)]
pub(crate) struct Confidence {
    method: String,
    n: usize,
    answers: Vec<String>,
    heap: Heap,
    req: Option<Req>,
}

impl Confidence {
    /// Reads the call's question, answer and method, and renders its requests; a malformed call
    /// raises before any model call.
    pub(crate) fn new(c: &Ctx, heap: Heap) -> Result<Confidence, RtError> {
        let method = arg(c, "method")
            .and_then(|m| variant_of(&c.p, &m).map(|v| v.1))
            .unwrap_or_else(|| "self_report".to_owned());
        let n = util::int_in(c, "n", 5, 1, 64)?;
        let q = arg(c, "question").unwrap_or_default();
        let a = arg(c, "answer").unwrap_or_default();
        let render = |samples: bool| -> Result<(crate::prompt::Rendered, u64), RenderErrorFor> {
            let mut pr = Prompt::new(&c.p, &c.builtin)?;
            if !samples {
                pr.part("instruct", &[], Labels::NONE)?;
            }
            pr.data("question", &q)?;
            if !samples {
                pr.data("answer", &a)?;
            }
            pr.finish()
        };
        let req = match method.as_str() {
            "samples" => {
                let mut r =
                    Req::text(render(true).map_err(|e| util::render_error(c, e, Labels::NONE))?);
                r.temperature = Some(0.8);
                r
            }
            "logprob" => {
                let mut r =
                    Req::text(render(false).map_err(|e| util::render_error(c, e, Labels::NONE))?);
                r.out = crate::model::ask::Out::Tokens;
                r
            }
            _ => Req::json(
                render(false).map_err(|e| util::render_error(c, e, Labels::NONE))?,
                "{\"type\":\"number\",\"minimum\":0,\"maximum\":1}".to_owned(),
                Decode::Custom,
            ),
        };
        Ok(Confidence {
            method,
            n: usize::try_from(n).unwrap_or(5),
            answers: Vec::new(),
            heap,
            req: Some(req),
        })
    }

    fn done(&self, c: &Ctx, value: f64, labels: Labels) -> Result<Next, RtError> {
        let m =
            unit(&c.p, "ConfidenceMethod", &self.method).map_err(|f| util::fault(c, f, labels))?;
        let r = rec(
            &self.heap,
            vec![
                (
                    "value",
                    Value::float(value.clamp(0.0, 1.0)).with_labels(labels),
                ),
                ("method", m),
            ],
        )
        .map_err(|f| util::fault(c, f, labels))?;
        Ok(Next::Done(r))
    }
}

pub(super) type RenderErrorFor = crate::prompt::RenderError;

pub(super) fn normal(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Job for Confidence {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .clone()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        match crate::model::jobs::json_num(j) {
            Some(x) if (0.0..=1.0).contains(&x) => Ok(Value::float(x).with_labels(j.quick())),
            _ => Err(vec!["/: a number from 0 to 1".to_owned()]),
        }
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let labels = r.text.quick();
        match self.method.as_str() {
            "samples" => {
                self.answers
                    .push(normal(r.text.as_text().unwrap_or_default()));
                if self.answers.len() < self.n {
                    return self
                        .req
                        .clone()
                        .map(Next::Ask)
                        .ok_or_else(|| invalid(c, "lost", labels));
                }
                let want = normal(
                    arg(c, "answer")
                        .and_then(|a| a.as_text().map(str::to_owned))
                        .as_deref()
                        .unwrap_or(""),
                );
                #[allow(clippy::cast_precision_loss, reason = "a share")]
                let share =
                    self.answers.iter().filter(|a| **a == want).count() as f64 / self.n as f64;
                self.done(c, share, labels)
            }
            "logprob" => {
                let tokens = r.tokens.and_then(|t| t.elements()).unwrap_or_default();
                if tokens.is_empty() {
                    return Err(raise(
                        &c.p,
                        Kind::Unsupported,
                        "no token log probabilities",
                        labels,
                        c.loc,
                    ));
                }
                #[allow(clippy::cast_precision_loss, reason = "a mean")]
                let mean = tokens
                    .iter()
                    .map(|t| {
                        t.field("logprob")
                            .and_then(|l| l.as_float())
                            .unwrap_or(f64::NEG_INFINITY)
                            .exp()
                    })
                    .sum::<f64>()
                    / tokens.len() as f64;
                self.done(c, mean, labels)
            }
            _ => self.done(c, r.value.as_float().unwrap_or(0.0), labels),
        }
    }
}
