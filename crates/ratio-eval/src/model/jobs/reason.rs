//! The jobs of the `think` built-ins that ask the model: steps, plans, critiques and verification.

use std::fmt::Write as _;

use super::many::Steps;
use super::request::{draft, lowering, prompt_arg, rerr, schema, ty, typed};
use super::simple::Shape::{Count, Critique, Plain, Plan, Replan, Verify};
use crate::error::{Kind, RtError, raise};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::model::ask::{Ctx, Decode, Job, Req};
use crate::model::quote::{self, Evidence};
use crate::model::util::{self, Prompt, arg, invalid, text_of};

/// `think.steps`: an answer reached through the given steps.
pub(super) fn steps_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let steps = arg(c, "steps")
        .and_then(|s| s.elements())
        .unwrap_or_default();
    if steps.is_empty() || steps.len() > 12 {
        return Err(invalid(
            c,
            "`think.steps` takes 1 to 12 steps",
            Labels::NONE,
        ));
    }
    let a = ty(c, 0)?;
    // A `Quote` in the answer is checked against the prompt's `data` sections, never the
    // notes or a draft, and only under `two_call`.
    let two_call = lowering(c, quote::holds_quote(&c.p, a))?;
    let p = prompt_arg(c, "p")?;
    let evidence = match two_call {
        Some(_) => Evidence::Prompt(&p),
        None => Evidence::Refused,
    };
    let quotes = quote::plan(c, heap, a, &evidence)?;
    let (answer_schema, w) = schema(c, a)?;
    let mut schema = String::from("{\"type\":\"object\",\"properties\":{");
    for i in 0..steps.len() {
        let _ = write!(schema, "\"step_{}\":{{\"type\":\"string\"}},", i + 1);
    }
    schema.push_str("\"answer\":");
    schema.push_str(&answer_schema);
    schema.push_str("},\"required\":[");
    for i in 0..steps.len() {
        let _ = write!(schema, "\"step_{}\",", i + 1);
    }
    schema.push_str("\"answer\"],\"additionalProperties\":false}");
    let mut pr = rerr(c, Prompt::from_prompt(&c.p, &c.builtin, &p))?;
    rerr(c, pr.part("instruct", &[], Labels::NONE))?;
    let mut list = String::from(ratio_ir::prompts::STEPS_HEAD);
    for (i, s) in steps.iter().enumerate() {
        let _ = write!(list, "\n{}. {}", i + 1, text_of(&c.p, s));
    }
    let sl = steps.iter().fold(Labels::NONE, |l, s| l | s.quick());
    rerr(c, pr.trusted(list.clone(), sl))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::Custom);
    req.work += w;
    if let Some(tokens) = two_call {
        let mut free = rerr(c, Prompt::free_from_prompt(&c.p, &c.builtin, &p))?;
        rerr(c, free.part("instruct", &[], Labels::NONE))?;
        rerr(c, free.trusted(list, sl))?;
        req.draft = Some(draft(c, free, tokens)?);
    }
    Ok(Box::new(Steps {
        req: Some(req),
        names: steps.iter().map(|s| text_of(&c.p, s)).collect(),
        answer: a,
        heap: heap.clone(),
        repairs: util::repairs(c, 2)?,
        quotes,
        trace: None,
    }))
}

/// `think.plan`: a plan of at most `max_steps` steps for the goal.
pub(super) fn plan_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let max = util::int_in(c, "max_steps", 8, 1, 100)?;
    let goal = arg(c, "goal").unwrap_or_default();
    let context = arg(c, "context").filter(|x| !x.is_none());
    let ms = max.to_string();
    typed(
        c,
        Plan(usize::try_from(max).unwrap_or(8)),
        util::repairs(c, 2)?,
        |pr| {
            pr.part("instruct", &[("max_steps", &ms)], Labels::NONE)?;
            pr.data("goal", &goal)?;
            if let Some(x) = &context {
                pr.context(x)?;
            }
            Ok(())
        },
    )
}

/// `think.replan`: a plan revised after a failed step.
pub(super) fn replan_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let plan = arg(c, "plan").unwrap_or_default();
    let step = arg(c, "step").unwrap_or_default();
    let reason = arg(c, "reason").unwrap_or_default();
    let st = step.as_text().unwrap_or_default();
    let found = plan
        .field("steps")
        .and_then(|s| s.elements())
        .unwrap_or_default()
        .iter()
        .any(|s| s.field("title").and_then(|t| t.as_text().map(|x| x == st)) == Some(true));
    if !found {
        return Err(raise(
            &c.p,
            Kind::NotFound,
            "the plan has no step with that title",
            step.quick() | plan.quick(),
            c.loc,
        ));
    }
    typed(c, Replan(plan.clone()), util::repairs(c, 2)?, |pr| {
        pr.part("instruct", &[], Labels::NONE)?;
        pr.data("plan", &plan)?;
        pr.data("failed step", &step)?;
        pr.data("reason", &reason)
    })
}

/// `think.decompose`: the task split into at most `max_parts` parts.
pub(super) fn decompose_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let max = util::int_in(c, "max_parts", 6, 1, 100)?;
    let task = arg(c, "task").unwrap_or_default();
    let ms = max.to_string();
    typed(
        c,
        Count(usize::try_from(max).unwrap_or(6), false),
        util::repairs(c, 2)?,
        |pr| {
            pr.part("instruct", &[("max_parts", &ms)], Labels::NONE)?;
            pr.data("task", &task)
        },
    )
}

/// `think.hypothesize`: `n` hypotheses for the observations.
pub(super) fn hypothesize_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let n = util::int_in(c, "n", 3, 1, 50)?;
    let obs = arg(c, "observations").unwrap_or_default();
    let ns = n.to_string();
    typed(c, Count(usize::try_from(n).unwrap_or(3), true), 0, |pr| {
        pr.part("instruct", &[("n", &ns)], Labels::NONE)?;
        pr.data("observations", &obs)
    })
}

/// `think.reflect`: lessons from a trace and its outcome.
pub(super) fn reflect_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let trace = arg(c, "trace").unwrap_or_default();
    let outcome = arg(c, "outcome").unwrap_or_default();
    typed(c, Plain, 0, |pr| {
        pr.part("instruct", &[], Labels::NONE)?;
        pr.part(
            "outcome",
            &[("outcome", outcome.as_text().unwrap_or_default())],
            outcome.quick(),
        )?;
        pr.data("trace", &trace)
    })
}

/// `think.rubric`: `n` criteria for judging the task.
pub(super) fn rubric_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let n = util::int_in(c, "n", 5, 1, 50)?;
    let task = arg(c, "task").unwrap_or_default();
    let ns = n.to_string();
    typed(c, Count(usize::try_from(n).unwrap_or(5), true), 0, |pr| {
        pr.part("instruct", &[("n", &ns)], Labels::NONE)?;
        pr.data("task", &task)
    })
}

/// `think.critique`: the work's issues against the rubric.
pub(super) fn critique_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let work = arg(c, "work").unwrap_or_default();
    let rubric = arg(c, "rubric").unwrap_or_default();
    typed(c, Critique, util::repairs(c, 2)?, |pr| {
        pr.part("instruct", &[], Labels::NONE)?;
        pr.part(
            "rubric",
            &[("rubric", rubric.as_text().unwrap_or_default())],
            rubric.quick(),
        )?;
        pr.data("work", &work)
    })
}

/// `think.verify`: whether the evidence supports the claim.
pub(super) fn verify_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let claim = arg(c, "claim").unwrap_or_default();
    let evidence = arg(c, "evidence")
        .and_then(|e| e.elements())
        .unwrap_or_default();
    let n = evidence.len();
    typed(
        c,
        Verify {
            n,
            heap: heap.clone(),
        },
        util::repairs(c, 1)?,
        |pr| {
            pr.part("instruct", &[], Labels::NONE)?;
            pr.data("claim", &claim)?;
            for (i, e) in evidence.iter().enumerate() {
                pr.data(&format!("evidence {}", i + 1), e)?;
            }
            Ok(())
        },
    )
}

/// `think.counterexample`: a counterexample to the claim.
pub(super) fn counterexample_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let claim = arg(c, "claim").unwrap_or_default();
    let context = arg(c, "context").filter(|x| !x.is_none());
    typed(c, Plain, 0, |pr| {
        pr.part("instruct", &[], Labels::NONE)?;
        pr.data("claim", &claim)?;
        if let Some(x) = &context {
            pr.context(x)?;
        }
        Ok(())
    })
}
