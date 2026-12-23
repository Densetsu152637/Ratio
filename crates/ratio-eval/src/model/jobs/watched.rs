//! `model.generate_watched`: `model.generate_as` with the host watching the reasoning stream for
//! a loop (chapter 05, "The loop watch").

use std::sync::Arc;

use super::request::{prompt_arg, rerr, schema, ty};
use crate::error::RtError;
use crate::heap::Heap;
use crate::host::{LoopAction, LoopSignal, LoopWatch, Resample};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Decode, Job, Next, Reply, Req};
use crate::model::quote::{self, Evidence, Plan as QuotePlan};
use crate::model::util::{self, arg, invalid, rec, variant_of};
use crate::value::Value;

/// What the temperature of a resampled request is raised by when the call says nothing.
const TEMPERATURE_DELTA: f64 = 0.2;

#[derive(Debug)]
struct Watched {
    req: Option<Req>,
    /// The request a loop is answered with: none under `force_answer`, whose first reply is
    /// already the forced answer.
    retry: Option<Req>,
    repairs: u32,
    heap: Heap,
    quotes: Option<Arc<QuotePlan>>,
    /// The first loop found.
    found: Option<LoopSignal>,
}

impl Job for Watched {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn shares_repairs(&self) -> bool {
        true
    }

    fn quotes(&self) -> Option<Arc<QuotePlan>> {
        self.quotes.clone()
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        if let Some(signal) = r.signal
            && self.found.is_none()
        {
            self.found = Some(signal);
            // The policy is applied once: the retry's own watch forces an answer.
            if let Some(retry) = self.retry.take() {
                return Ok(Next::Ask(retry));
            }
        }
        let labels = r.value.quick();
        let fault = |f| util::fault(c, f, labels);
        let signal = match self.found {
            Some(s) => {
                let int = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
                rec(
                    &self.heap,
                    vec![("n", int(s.n)), ("repeats", int(s.repeats))],
                )
                .map_err(fault)?
            }
            None => Value::none(),
        };
        let v = rec(&self.heap, vec![("value", r.value), ("signal", signal)]).map_err(fault)?;
        Ok(Next::Done(v))
    }
}

/// The request for `p`, with `nudge` (the program's own text) after it when given.
fn request(
    c: &Ctx,
    p: &Value,
    t: u32,
    schema: &str,
    nudge: Option<&Value>,
) -> Result<Req, RtError> {
    let mut r = crate::prompt::render::Renderer::new(&c.p);
    rerr(c, r.prompt(p))?;
    if let Some(k) = nudge {
        let text = util::text_of(&c.p, k);
        rerr(c, r.user("instruct", text, true, k.quick()))?;
    }
    rerr(c, r.format(schema))?;
    Ok(Req::json(
        rerr(c, r.finish())?,
        schema.to_owned(),
        Decode::At(t),
    ))
}

pub(crate) fn watched_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let p = prompt_arg(c, "p")?;
    let t = ty(c, 0)?;
    let repairs = util::repairs(c, 2)?;
    let quotes = quote::plan(c, heap, t, &Evidence::Prompt(&p))?;
    let (schema, w) = schema(c, t)?;
    let policy = arg(c, "on_loop")
        .and_then(|v| variant_of(&c.p, &v))
        .map(|v| v.1)
        .ok_or_else(|| {
            invalid(
                c,
                "`model.generate_watched` takes a loop policy",
                Labels::NONE,
            )
        })?;
    let nudge = arg(c, "nudge").filter(|v| !v.is_none());
    if nudge.is_some() != (policy == "nudge") {
        return Err(invalid(
            c,
            "`nudge` is the text of the `nudge` policy: give it with that policy and no other",
            Labels::NONE,
        ));
    }
    let delta = arg(c, "temperature_delta")
        .and_then(|v| v.as_float())
        .unwrap_or(TEMPERATURE_DELTA);
    if !(0.0..=2.0).contains(&delta) {
        return Err(invalid(
            c,
            "`temperature_delta` must be from 0 to 2",
            Labels::NONE,
        ));
    }
    let force = LoopWatch {
        action: LoopAction::ForceAnswer,
        resample: None,
    };
    let stop = LoopWatch {
        action: LoopAction::Stop,
        resample: None,
    };
    let mut first = request(c, &p, t, &schema, None)?;
    first.work += w;
    let retry = match policy.as_str() {
        "force_answer" => {
            first.watch = Some(force);
            None
        }
        "resample" => {
            first.watch = Some(stop);
            let mut retry = first.clone();
            retry.watch = Some(LoopWatch {
                resample: Some(Resample {
                    seed_offset: 1,
                    temperature_delta: delta,
                }),
                ..force
            });
            Some(retry)
        }
        "nudge" => {
            first.watch = Some(stop);
            let mut retry = request(c, &p, t, &schema, nudge.as_ref())?;
            retry.watch = Some(force);
            Some(retry)
        }
        _ => return Err(invalid(c, "an unknown loop policy", Labels::NONE)),
    };
    Ok(Box::new(Watched {
        req: Some(first),
        retry,
        repairs,
        heap: heap.clone(),
        quotes,
        found: None,
    }))
}
