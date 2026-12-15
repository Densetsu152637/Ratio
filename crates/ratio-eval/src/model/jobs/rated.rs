//! `model.generate_rated` and the attempts of a cascade: answers with their usage and confidence.

use std::sync::Arc;

use super::request::{prompt_arg, rerr, schema, set_bare, ty};
use super::simple::replace;
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{self, Ctx, Decode, Job, Next, Reply, Req};
use crate::model::quote::{self, Evidence, Plan as QuotePlan};
use crate::model::util::{self, arg, invalid, rec, variant_of};
use crate::value::Value;

/// Whether `opts.sampling.logprobs` asks for log probabilities (any value from 1). It is
/// opt-in, so a request without it, its digest and its tape are as before.
pub(super) fn wants_logprobs(c: &Ctx) -> bool {
    arg(c, "opts")
        .and_then(|o| o.field("sampling"))
        .and_then(|s| s.field("logprobs"))
        .and_then(|l| l.as_int())
        .is_some_and(|n| n >= 1)
}

/// The warning a reply without usable log probabilities gives (once per site).
fn no_tokens(c: &Ctx) -> String {
    format!(
        "`{}` at {}:{}: the model gave no token log probabilities that spell its reply, so its \
         confidence is `none`",
        c.builtin, c.loc.line, c.loc.col
    )
}

/// The confidence a reply's label gets, and the warning when log probabilities were
/// asked for and the reply's tokens are missing or do not spell it.
pub(super) fn label_conf(
    c: &Ctx,
    r: &Reply,
    label: &str,
    asked: bool,
) -> (Option<f64>, Option<String>) {
    if !asked {
        return (None, None);
    }
    let text = r.text.as_text().unwrap_or_default();
    let Some(spans) = r.tokens.as_ref().and_then(|t| ask::token_spans(t, text)) else {
        return (None, Some(no_tokens(c)));
    };
    let conf = r
        .span
        .and_then(|span| ask::label_confidence(&spans, text, span, label));
    (conf, None)
}

/// `v` with its `confidence` field set to `conf` (carrying the reply's labels), then the
/// warning, if any.
pub(super) fn with_confidence(
    heap: &Heap,
    c: &Ctx,
    v: Value,
    conf: Option<f64>,
    warn: Option<String>,
) -> Result<Next, RtError> {
    let labels = v.quick();
    let v = match conf {
        Some(x) => replace(heap, &v, "confidence", Value::float(x).with_labels(labels))
            .map_err(|f| util::fault(c, f, labels))?,
        None => v,
    };
    Ok(match warn {
        Some(w) => Next::Warn(w, Box::new(Next::Done(v))),
        None => Next::Done(v),
    })
}

/// `model.generate_rated::<T>`, and each attempt of a cascade (with `carried`, a
/// rejected candidate's reply framed as data): `model.generate_as::<T>` with log
/// probabilities asked, each answer carrying its usage and model.
pub(crate) fn rated_job(
    c: &Ctx,
    heap: &Heap,
    carried: Option<&Value>,
) -> Result<Box<dyn Job>, RtError> {
    let p = prompt_arg(c, "p")?;
    let t = ty(c, 0)?;
    let repairs = util::repairs(c, 2)?;
    let quotes = quote::plan(c, heap, t, &Evidence::Prompt(&p))?;
    let (schema, w) = schema(c, t)?;
    let mut r = crate::prompt::render::Renderer::new(&c.p);
    rerr(c, r.prompt(&p))?;
    if let Some(x) = carried {
        rerr(c, r.data_value("an earlier attempt (rejected)", x))?;
    }
    rerr(c, r.format(&schema))?;
    let mut req = Req::json(rerr(c, r.finish())?, schema, Decode::At(t));
    req.work += w;
    req.logprobs = true;
    req.rated = true;
    let types = &c.p.types;
    if types
        .get(t as usize)
        .is_some_and(|x| matches!(x, ratio_ir::Type::Str | ratio_ir::Type::UntrustedStr))
    {
        set_bare(&mut req);
    }
    let label = types.get(t as usize).is_some_and(|x| {
        matches!(x, ratio_ir::Type::Enum(i, _) if c.p.enums.get(*i as usize).is_some_and(|en| en.unit_only))
    });
    Ok(Box::new(Rated {
        req: Some(req),
        repairs,
        label,
        heap: heap.clone(),
        quotes,
    }))
}

/// See [`rated_job`].
#[derive(Debug)]
struct Rated {
    req: Option<Req>,
    repairs: u32,
    /// `T` is a unit-only enum: the confidence is the label confidence.
    label: bool,
    heap: Heap,
    /// What the reply's quotes are checked against, when `T` holds a `Quote`.
    quotes: Option<Arc<QuotePlan>>,
}

impl Job for Rated {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn quotes(&self) -> Option<Arc<QuotePlan>> {
        self.quotes.clone()
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let labels = r.value.quick();
        let fault = |f| util::fault(c, f, labels);
        let text = r.text.as_text().unwrap_or_default();
        let spans = r.tokens.as_ref().and_then(|t| ask::token_spans(t, text));
        let warn = spans.is_none().then(|| no_tokens(c));
        let conf = spans.as_ref().and_then(|spans| {
            if self.label {
                let name = variant_of(&c.p, &r.value)?.1;
                ask::label_confidence(spans, text, r.span?, &name)
            } else {
                ask::mean_confidence(spans)
            }
        });
        let model = r.model.clone().unwrap_or_else(|| Value::text(""));
        let usage = usage_value(&self.heap, r.usage, &model).map_err(fault)?;
        // The mechanism the host reported for the reply that validated: a claim, kept for
        // reporting, never for validation.
        let mechanism = match r.mechanism {
            Some(m) => util::unit(&c.p, "Mechanism", m.name()).map_err(fault)?,
            None => Value::none(),
        };
        // What the reply's quotes came to: present when `T` holds a `Quote`.
        let quotes = match r.quotes {
            Some(q) => {
                let n = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
                rec(
                    &self.heap,
                    vec![
                        ("checked", n(q.checked)),
                        ("missed", n(q.missed)),
                        ("repairs", n(q.repairs)),
                    ],
                )
                .map_err(fault)?
                .with_labels(labels)
            }
            None => Value::none(),
        };
        let v = rec(
            &self.heap,
            vec![
                ("value", r.value),
                (
                    "confidence",
                    conf.map_or_else(Value::none, |x| Value::float(x).with_labels(labels)),
                ),
                ("model", model),
                ("usage", usage),
                ("attempts", Value::int(i64::from(r.calls))),
                ("mechanism", mechanism),
                ("quotes", quotes),
            ],
        )
        .map_err(fault)?;
        Ok(match warn {
            Some(w) => Next::Warn(w, Box::new(Next::Done(v))),
            None => Next::Done(v),
        })
    }
}

/// A `Usage` record from what the calls used (`cached_tokens`, `reasoning_tokens` and
/// `duration` are not reported through the host's usage: 0, `none` and 0 s).
pub(crate) fn usage_value(
    heap: &Heap,
    u: ask::Totals,
    model: &Value,
) -> Result<Value, crate::value::Fault> {
    let int = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    rec(
        heap,
        vec![
            ("prompt_tokens", int(u.input)),
            ("completion_tokens", int(u.output)),
            ("cached_tokens", Value::int(0)),
            ("reasoning_tokens", Value::none()),
            (
                "cost",
                Value::money(i64::try_from(u.cost).unwrap_or(i64::MAX)),
            ),
            ("model", model.clone()),
            ("duration", Value::duration(0)),
        ],
    )
}
