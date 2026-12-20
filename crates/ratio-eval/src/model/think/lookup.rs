//! The lookup job: an answer that may need a lookup, and the abstain rule.

use std::fmt::Debug;

use super::confidence::{RenderErrorFor, normal};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Job, Next, Reply, Req};
use crate::model::util::{self, Prompt, arg, invalid, rec, unit};
use crate::value::Value;

/// The key of a closed-book answer that says the model does not know.
const ABSTAIN: &str = "unknown";

/// A closed-book answer's key: its text with whitespace runs made one space, trimmed,
/// lower-cased, and one trailing full stop dropped.
fn lookup_key(s: &str) -> String {
    let mut k = normal(s);
    if k.ends_with('.') {
        k.pop();
        k.truncate(k.trim_end().len());
    }
    k
}

/// A closed-book answer: its key, its text, and its confidence (`exp(mean logprob)` over its
/// tokens), when log probabilities were asked for and its tokens spell it.
#[derive(Debug)]
struct Closed {
    key: String,
    text: String,
    confidence: Option<f64>,
}

/// `think.needs_lookup(question, n, max_uncertainty, min_confidence, opts)`: `n` closed-book
/// answers to the question, one call each at temperature 0.8, grouped by key; the lookup is
/// needed when the most common answer is the abstention, when the keys' normalised entropy
/// (`think.uncertainty`'s) is above `max_uncertainty`, or, with `min_confidence`, when that
/// answer's confidence is missing or below it.
#[derive(Debug)]
pub(crate) struct NeedsLookup {
    n: usize,
    max_uncertainty: f64,
    min_confidence: Option<f64>,
    answers: Vec<Closed>,
    labels: Labels,
    heap: Heap,
    req: Option<Req>,
    /// Steps for the job's own work: the tokens read and the grouping.
    work: u64,
    /// The samples cannot differ (temperature 0 or a fixed seed): warned once, before the
    /// first call.
    fixed: bool,
}

/// Whether the probe's samples are fixed: the effective temperature (`opts.sampling` over the
/// frame's `sampling`, field by field, else the probe's 0.8) is 0 or below, or a seed is set.
fn fixed_sampling(c: &Ctx, frame: Option<&Value>) -> bool {
    let set = |s: Option<Value>, name: &str| {
        s.filter(|s| !s.is_none())
            .and_then(|s| s.field(name))
            .filter(|x| !x.is_none())
    };
    let opts = arg(c, "opts").and_then(|o| o.field("sampling"));
    let pick = |name: &str| set(opts.clone(), name).or_else(|| set(frame.cloned(), name));
    let temperature = pick("temperature")
        .and_then(|t| t.as_float())
        .unwrap_or(0.8);
    temperature <= 0.0 || pick("seed").is_some()
}

impl NeedsLookup {
    /// Reads the call's arguments and renders its question; `frame_sampling` is the sampling the
    /// frame sets, which decides whether the samples are fixed. A malformed call raises before any
    /// model call.
    pub(crate) fn new(
        c: &Ctx,
        heap: Heap,
        frame_sampling: Option<&Value>,
    ) -> Result<NeedsLookup, RtError> {
        let n = util::int_in(c, "n", 5, 2, 64)?;
        let unit_interval = |name: &str| -> Result<Option<f64>, RtError> {
            match arg(c, name).filter(|v| !v.is_none()) {
                None => Ok(None),
                Some(v) => match v.as_float() {
                    Some(x) if (0.0..=1.0).contains(&x) => Ok(Some(x)),
                    _ => Err(invalid(
                        c,
                        &format!("`{name}` must be from 0 to 1"),
                        v.quick(),
                    )),
                },
            }
        };
        let max_uncertainty = unit_interval("max_uncertainty")?.unwrap_or(0.5);
        let min_confidence = unit_interval("min_confidence")?;
        let q = arg(c, "question").unwrap_or_default();
        let render = || -> Result<(crate::prompt::Rendered, u64), RenderErrorFor> {
            let mut pr = Prompt::new(&c.p, &c.builtin)?;
            pr.part("instruct", &[], Labels::NONE)?;
            pr.data("question", &q)?;
            pr.finish()
        };
        let mut req = Req::text(render().map_err(|e| util::render_error(c, e, Labels::NONE))?);
        req.temperature = Some(0.8);
        req.logprobs = min_confidence.is_some();
        Ok(NeedsLookup {
            n: usize::try_from(n).unwrap_or(5),
            max_uncertainty,
            min_confidence,
            answers: Vec::new(),
            labels: q.quick(),
            heap,
            req: Some(req),
            work: 0,
            fixed: fixed_sampling(c, frame_sampling),
        })
    }

    /// The answers' keys grouped in answer order as (first answer, count), and the work of the
    /// grouping. Each key is compared with each group's, as `think.uncertainty` compares them.
    fn group_answers(&self) -> (Vec<(usize, usize)>, u64) {
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut work = 0u64;
        for (i, a) in self.answers.iter().enumerate() {
            work = work
                .saturating_add((a.key.len() as u64 + 1).saturating_mul(groups.len() as u64 + 1));
            match groups.iter_mut().find(|g| self.answers[g.0].key == a.key) {
                Some(g) => g.1 += 1,
                None => groups.push((i, 1)),
            }
        }
        (groups, work)
    }

    /// Why a lookup is or is not needed: `unknown` when the model abstained, `disagree` past
    /// the uncertainty limit, `unconfident` under the confidence floor, else `known`.
    fn why(&self, abstained: bool, uncertainty: f64, confidence: Option<f64>) -> &'static str {
        if abstained {
            "unknown"
        } else if uncertainty > self.max_uncertainty {
            "disagree"
        } else if self
            .min_confidence
            .is_some_and(|m| confidence.is_none_or(|x| x < m))
        {
            "unconfident"
        } else {
            "known"
        }
    }

    /// The probe's result over every answer.
    fn decide(&mut self, c: &Ctx) -> Result<Next, RtError> {
        let labels = self.labels;
        let fault = |f| util::fault(c, f, labels);
        let (groups, work) = self.group_answers();
        self.work = self.work.saturating_add(work.div_ceil(64));
        let uncertainty = uncertainty_of(&groups, self.answers.len());
        // The most common answer, the earliest on ties.
        let modal = groups.iter().copied().fold(None, |best, g| match best {
            Some((b, k)) if k >= g.1 => Some((b, k)),
            _ => Some(g),
        });
        let Some((first, _)) = modal else {
            return Err(invalid(c, "no answers", labels));
        };
        let best = &self.answers[first];
        let abstained = best.key == ABSTAIN;
        let confidence = if abstained { None } else { best.confidence };
        let why = self.why(abstained, uncertainty, confidence);
        let answer = if abstained {
            Value::none()
        } else {
            Value::text(best.text.trim()).with_labels(labels)
        };
        // One warning per site: a fixed-sampling warning, given first, stands for both.
        let warn =
            !self.fixed && self.min_confidence.is_some() && !abstained && confidence.is_none();
        let r = rec(
            &self.heap,
            vec![
                ("needed", Value::bool(why != "known").with_labels(labels)),
                (
                    "why",
                    unit(&c.p, "LookupWhy", why)
                        .map_err(fault)?
                        .with_labels(labels),
                ),
                ("answer", answer),
                ("uncertainty", Value::float(uncertainty).with_labels(labels)),
                (
                    "confidence",
                    confidence.map_or_else(Value::none, |x| Value::float(x).with_labels(labels)),
                ),
            ],
        )
        .map_err(fault)?;
        let done = Next::Done(r.with_labels(labels));
        if warn {
            let msg = format!(
                "`{}` at {}:{}: the model gave no token log probabilities that spell its \
                 answer, so its confidence is `none`",
                c.builtin, c.loc.line, c.loc.col
            );
            return Ok(Next::Warn(msg, Box::new(done)));
        }
        Ok(done)
    }
}

/// The normalised entropy of the answer groups: 0 when one group, 1 when every answer differs.
#[allow(clippy::cast_precision_loss, reason = "counts of at most 64 answers")]
fn uncertainty_of(groups: &[(usize, usize)], total: usize) -> f64 {
    if groups.len() < 2 {
        0.0
    } else if groups.len() == total {
        1.0
    } else {
        let n = total as f64;
        let h: f64 = groups
            .iter()
            .map(|&(_, k)| {
                let p = k as f64 / n;
                -p * p.ln()
            })
            .sum();
        (h / n.ln()).clamp(0.0, 1.0)
    }
}

impl Job for NeedsLookup {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        let ask = self
            .req
            .clone()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))?;
        if self.fixed {
            // At temperature 0 or with a fixed seed the samples agree whatever the model knows,
            // so `known` would be no evidence.
            let msg = format!(
                "`{}` at {}:{}: its samples are taken at temperature 0 or with a fixed seed, so \
                 their agreement says nothing about what the model knows",
                c.builtin, c.loc.line, c.loc.col
            );
            return Ok(Next::Warn(msg, Box::new(ask)));
        }
        Ok(ask)
    }

    fn extra_steps(&self) -> u64 {
        self.work
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        self.labels |= r.text.quick();
        let text = r.text.as_text().unwrap_or_default().to_owned();
        // The answer's confidence, when asked for: its tokens are charged `⌈t / 64⌉` steps
        // (with the job's other work, before the result is given).
        let confidence = match (self.min_confidence, r.tokens.as_ref()) {
            (Some(_), Some(tokens)) => {
                let t = tokens.elements().map_or(0, |l| l.len() as u64);
                self.work = self.work.saturating_add(t.div_ceil(64));
                crate::model::ask::token_spans(tokens, &text)
                    .and_then(|spans| crate::model::ask::mean_confidence(&spans))
            }
            _ => None,
        };
        self.answers.push(Closed {
            key: lookup_key(&text),
            text,
            confidence,
        });
        if self.answers.len() < self.n {
            return self
                .req
                .clone()
                .map(Next::Ask)
                .ok_or_else(|| invalid(c, "lost", self.labels));
        }
        self.decide(c)
    }
}
