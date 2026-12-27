//! The jobs of the `model` built-ins that read, choose and judge: `classify`, `choose`, `extract`, `summarize`, `judge`, `score`, `compare` and `rank`.

use super::choice::{Choose, Classify};
use super::rank::{Compare, Rank};
use super::rated::wants_logprobs;
use super::request::{
    builtin_prompt, compare_req, criteria_lines, quote_part, rerr, schema, set_bare, ty, typed,
};
use super::simple::Shape::{Judge, Plain, Score};
use super::simple::Simple;
use super::summarize::Summarize;
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::model::ask::{Ctx, Decode, Job, Req};
use crate::model::quote::{self, Evidence};
use crate::model::util::{self, arg, invalid, text_of, variant_of};

/// `model.classify::<E>`: the label of a unit-only enum chosen for the input.
pub(super) fn classify_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let e = ty(c, 0)?;
    let unit_only = c.p.types.get(e as usize).is_some_and(|t| {
        matches!(t, ratio_ir::Type::Enum(i, _) if c.p.enums.get(*i as usize).is_some_and(|en| en.unit_only))
    });
    if !unit_only {
        return Err(invalid(
            c,
            "`model.classify` needs a unit-only enum",
            Labels::NONE,
        ));
    }
    let input = arg(c, "input").unwrap_or_default();
    let (schema, w) = schema(c, e)?;
    let mut pr = builtin_prompt(c)?;
    rerr(c, pr.part("instruct", &[], Labels::NONE))?;
    rerr(c, pr.data("input", &input))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::Custom);
    req.work += w;
    req.logprobs = wants_logprobs(c);
    set_bare(&mut req);
    Ok(Box::new(Classify {
        logprobs: req.logprobs,
        req: Some(req),
        ty: e,
    }))
}

/// `model.choose`: one of the distinct options chosen for the input.
pub(super) fn choose_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let options = arg(c, "options").unwrap_or_default();
    let opts: Vec<String> = options
        .elements()
        .unwrap_or_default()
        .iter()
        .map(|o| o.as_text().unwrap_or_default().to_owned())
        .collect();
    let mut seen = std::collections::HashSet::new();
    if opts.is_empty() || !opts.iter().all(|o| seen.insert(o.clone())) {
        return Err(invalid(
            c,
            "`model.choose` needs a non-empty list of distinct options",
            options.quick(),
        ));
    }
    let mut schema = String::from("{\"enum\":[");
    for (i, o) in opts.iter().enumerate() {
        if i > 0 {
            schema.push(',');
        }
        crate::json::quote(o, &mut schema);
    }
    schema.push_str("]}");
    let input = arg(c, "input").unwrap_or_default();
    let mut pr = builtin_prompt(c)?;
    rerr(c, pr.part("instruct", &[], Labels::NONE))?;
    rerr(c, pr.data("input", &input))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::Custom);
    req.logprobs = wants_logprobs(c);
    set_bare(&mut req);
    Ok(Box::new(Choose {
        logprobs: req.logprobs,
        req: Some(req),
        options: opts,
        heap: heap.clone(),
    }))
}

/// `model.extract::<T>`: a `T` read out of the input.
pub(super) fn extract_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let t = ty(c, 0)?;
    let input = arg(c, "input").unwrap_or_default();
    let what = arg(c, "what").filter(|w| !w.is_none());
    let (schema, w) = schema(c, t)?;
    let plan = quote::plan(c, heap, t, &Evidence::Input(&input))?;
    let mut pr = builtin_prompt(c)?;
    rerr(c, pr.part("instruct", &[], Labels::NONE))?;
    if plan.is_some() {
        rerr(c, quote_part(&mut pr))?;
    }
    if let Some(what) = &what {
        let wt = what.as_text().unwrap_or_default();
        rerr(c, pr.part("what", &[("what", wt)], what.quick()))?;
    }
    rerr(c, pr.data("input", &input))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::At(t));
    req.work += w;
    let mut job = Simple::new(req, Plain, util::repairs(c, 2)?);
    job.quotes = plan;
    Ok(Box::new(job))
}

/// `model.summarize`: the input in at most `max_words` words.
pub(super) fn summarize_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let max = util::int_in(c, "max_words", 150, 1, 100_000)?;
    let input = arg(c, "input").unwrap_or_default();
    let focus = arg(c, "focus").filter(|f| !f.is_none());
    let ms = max.to_string();
    let mut pr = builtin_prompt(c)?;
    rerr(c, pr.part("instruct", &[("max_words", &ms)], Labels::NONE))?;
    if let Some(f) = &focus {
        rerr(
            c,
            pr.part(
                "focus",
                &[("focus", f.as_text().unwrap_or_default())],
                f.quick(),
            ),
        )?;
    }
    rerr(c, pr.data("input", &input))?;
    let base = rerr(c, pr.finish())?;
    Ok(Box::new(Summarize {
        req: Some(Req::text(base.clone())),
        base: base.0,
        max: u64::try_from(max).unwrap_or(1),
        retried: false,
    }))
}

/// `model.judge`: a score of the candidate against the rubric.
pub(super) fn judge_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let rubric = arg(c, "rubric").unwrap_or_default();
    let cand = arg(c, "candidate").unwrap_or_default();
    typed(c, Judge, 0, |pr| {
        pr.part("instruct", &[], Labels::NONE)?;
        pr.part(
            "rubric",
            &[("rubric", rubric.as_text().unwrap_or_default())],
            rubric.quick(),
        )?;
        pr.data("candidate", &cand)
    })
}

/// `model.score`: the candidate scored on each criterion.
pub(super) fn score_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let criteria = arg(c, "criteria").unwrap_or_default();
    let items = criteria.elements().unwrap_or_default();
    if items.is_empty() {
        return Err(invalid(c, "`model.score` needs criteria", criteria.quick()));
    }
    let cand = arg(c, "candidate").unwrap_or_default();
    let lines = criteria_lines(&c.p, &items);
    let names: Vec<(String, f64)> = items
        .iter()
        .map(|i| {
            (
                i.field("name")
                    .map(|n| text_of(&c.p, &n))
                    .unwrap_or_default(),
                i.field("weight").and_then(|w| w.as_float()).unwrap_or(1.0),
            )
        })
        .collect();
    typed(
        c,
        Score {
            criteria: names,
            heap: heap.clone(),
        },
        0,
        |pr| {
            pr.part("instruct", &[], Labels::NONE)?;
            pr.part("criteria", &[], Labels::NONE)?;
            pr.trusted(lines.clone(), criteria.quick())?;
            pr.data("candidate", &cand)
        },
    )
}

/// `model.compare`: two candidates compared, in both orders unless `swap` is off.
pub(super) fn compare_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let swap = arg(c, "swap").and_then(|s| s.as_bool()).unwrap_or(true);
    let first = compare_req(c, false)?;
    let second = if swap {
        Some(compare_req(c, true)?)
    } else {
        None
    };
    Ok(Box::new(Compare {
        first: Some(first),
        second,
        got: None,
        heap: heap.clone(),
    }))
}

/// `model.rank`: the items ranked.
pub(super) fn rank_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let items = arg(c, "items")
        .and_then(|i| i.elements())
        .unwrap_or_default();
    if items.is_empty() {
        return Err(invalid(c, "`model.rank` needs items", Labels::NONE));
    }
    let method = arg(c, "method")
        .and_then(|m| variant_of(&c.p, &m).map(|v| v.1))
        .unwrap_or_else(|| "listwise".to_owned());
    Ok(Box::new(Rank::new(c, items, &method, heap.clone())))
}
