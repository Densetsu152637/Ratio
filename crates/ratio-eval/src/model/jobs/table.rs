//! The job of each model-asking built-in: one arm per built-in, mapping its call to its job.

use super::generate::{
    chat_as_job, complete_job, generate_as_job, generate_job, generate_n_job, logprobs_job,
};
use super::judge::{
    choose_job, classify_job, compare_job, extract_job, judge_job, rank_job, score_job,
    summarize_job,
};
use super::rated::rated_job;
use super::reason::{
    counterexample_job, critique_job, decompose_job, hypothesize_job, plan_job, reflect_job,
    replan_job, rubric_job, steps_job, verify_job,
};
use super::refinement::refinement_job;
use super::request::text_job;
use super::watched::watched_job;
use crate::error::RtError;
use crate::heap::Heap;
use crate::model::ask::{Ctx, Job};

/// The job of `c`'s built-in, or `None` when it is a plain host call.
///
/// # Errors
///
/// A malformed call, before any model call.
pub(crate) fn job_for(c: &Ctx, heap: &Heap) -> Result<Option<Box<dyn Job>>, RtError> {
    let job: Box<dyn Job> = match &*c.builtin {
        "model.generate" => generate_job(c)?,
        "model.generate_as" => generate_as_job(c, heap)?,
        "model.generate_refined" => refinement_job(c)?,
        "model.generate_rated" => rated_job(c, heap, None)?,
        "model.generate_watched" => watched_job(c, heap)?,
        "model.complete" => complete_job(c)?,
        "model.logprobs" => logprobs_job(c)?,
        "model.generate_n" => generate_n_job(c, heap)?,
        "model.chat_as" => chat_as_job(c, heap)?,
        "model.classify" => classify_job(c)?,
        "model.choose" => choose_job(c, heap)?,
        "model.extract" => extract_job(c, heap)?,
        "model.summarize" => summarize_job(c)?,
        "model.rewrite" | "model.translate" | "think.step_back" | "think.reconcile"
        | "think.revise" => text_job(c)?,
        "model.judge" => judge_job(c)?,
        "model.score" => score_job(c, heap)?,
        "model.compare" => compare_job(c, heap)?,
        "model.rank" => rank_job(c, heap)?,
        "think.steps" => steps_job(c, heap)?,
        "think.plan" => plan_job(c)?,
        "think.replan" => replan_job(c)?,
        "think.decompose" => decompose_job(c)?,
        "think.hypothesize" => hypothesize_job(c)?,
        "think.reflect" => reflect_job(c)?,
        "think.rubric" => rubric_job(c)?,
        "think.critique" => critique_job(c)?,
        "think.verify" => verify_job(c, heap)?,
        "think.counterexample" => counterexample_job(c)?,
        "think.consensus" => Box::new(crate::model::think::Consensus::new(c, heap.clone())?),
        "think.confidence" => Box::new(crate::model::think::Confidence::new(c, heap.clone())?),
        _ => return Ok(None),
    };
    Ok(Some(job))
}
