//! Split generation into a free projection and a host-attested locked projection.

mod projection;

use std::sync::Arc;

use super::request::rerr;
use crate::builtins::HostStep;
use crate::commitments::refinement::{
    Answer, BEGIN, COMMIT, FieldSpec, Locked, VerifiedBegin, begin_args, commit_args,
};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Decode, Job, Next, Out, Reply, Req, over_bound};
use crate::model::{quote, util};
use crate::prompt::Rendered;
use crate::prompt::render::Renderer;
use crate::value::Value;

#[cfg(test)]
mod tests;

#[derive(Debug)]
enum Stage {
    Ready,
    Free,
    Begin(Option<Value>),
    Locked {
        free: Option<Value>,
        started: VerifiedBegin,
    },
    Commit(Value),
    Done,
}

#[derive(Debug)]
struct Refinement {
    prompt: Value,
    fields: Vec<FieldSpec>,
    stage: Stage,
}

/// Prepare a refinement job from the checked call's types and selectors.
pub(super) fn refinement_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let labels = util::args_labels(&c.args);
    let ([base, _], [Some(prompt), opts, Some(_)]) = (c.type_args.as_slice(), c.args.as_slice())
    else {
        return Err(util::invalid(
            c,
            "invalid refinement call arguments",
            labels,
        ));
    };
    let quote_options = opts.as_ref().and_then(|opts| opts.field("quote"));
    if quote::holds_quote(&c.p, *base) || quote_options.is_some_and(|value| !value.is_none()) {
        return Err(util::invalid(
            c,
            "commitment refinement does not support Quote fields or quote options",
            labels,
        ));
    }
    Ok(Box::new(Refinement {
        prompt: prompt.clone(),
        fields: projection::fields(c)?,
        stage: Stage::Ready,
    }))
}

impl Refinement {
    fn begin(&mut self, site: u32, free: Option<Value>) -> Next {
        self.stage = Stage::Begin(free);
        host_step(BEGIN, begin_args(&self.fields), site)
    }

    fn finish(
        &mut self,
        site: u32,
        receipt: &str,
        answer: &Answer,
        result: Value,
        labels: Labels,
    ) -> Next {
        if !answer
            .values()
            .any(|field| matches!(field, Locked::Superseded { .. }))
        {
            return Next::Done(result);
        }

        let mut args = commit_args(receipt, answer);
        // The receipt is host-authored. Secrecy of the model's answer follows the row list.
        if let Some(Some(rows)) = args.get_mut(1) {
            *rows = std::mem::take(rows).with_labels(labels);
        }
        self.stage = Stage::Commit(result);
        host_step(COMMIT, args, site)
    }
}

impl Job for Refinement {
    fn start(&mut self, _cx: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        if !matches!(self.stage, Stage::Ready) {
            return Err(wrong_stage(c));
        }
        let Some((schema, work)) = projection::free(c, &self.fields)? else {
            return Ok(self.begin(c.site, None));
        };
        let mut req = Req::json(render(c, &self.prompt, &schema)?, schema, Decode::Custom);
        req.work = req.work.saturating_add(work);
        self.stage = Stage::Free;
        Ok(Next::Ask(req))
    }

    fn decode_checked(
        &self,
        cx: &mut Cx<'_>,
        c: &Ctx,
        json: &Value,
    ) -> Result<Result<Value, Vec<String>>, RtError> {
        if !matches!(self.stage, Stage::Free) {
            return Err(wrong_stage(c));
        }
        projection::decode_free(cx, c, &self.fields, json)
    }

    fn began(
        &mut self,
        _cx: &mut Cx<'_>,
        c: &Ctx,
        started: VerifiedBegin,
    ) -> Result<Next, RtError> {
        let Stage::Begin(free) = std::mem::replace(&mut self.stage, Stage::Done) else {
            return Err(wrong_stage(c));
        };
        let labels = util::args_labels(&c.args);
        let schema = started
            .snapshot
            .object_schema()
            .map_err(|error| util::invalid(c, &error, labels))?;
        if over_bound(&schema) {
            return Err(util::invalid(
                c,
                "the locked refinement schema exceeds the model schema limits",
                labels,
            ));
        }

        let mut req = Req::text(render(c, &self.prompt, &schema)?);
        req.out = Out::Locked {
            schema,
            digest: started.snapshot.request_digest(),
        };
        self.stage = Stage::Locked { free, started };
        Ok(Next::Ask(req))
    }

    fn reply(&mut self, cx: &mut Cx<'_>, c: &Ctx, reply: Reply) -> Result<Next, RtError> {
        match std::mem::replace(&mut self.stage, Stage::Done) {
            Stage::Free => Ok(self.begin(c.site, Some(reply.value))),
            Stage::Locked { free, started } => {
                let labels = reply.text.quick();
                let text = reply.text.as_text().ok_or_else(|| wrong_stage(c))?;
                let answer = started
                    .snapshot
                    .decode(text)
                    .map_err(|error| util::mismatch(c, &[error], labels))?;
                let result = projection::assemble(cx, c, free.as_ref(), &answer, labels)?;
                Ok(self.finish(c.site, &started.receipt, &answer, result, labels))
            }
            _ => Err(wrong_stage(c)),
        }
    }

    fn called(&mut self, _cx: &mut Cx<'_>, c: &Ctx, _receipt: Value) -> Result<Next, RtError> {
        let Stage::Commit(result) = std::mem::replace(&mut self.stage, Stage::Done) else {
            return Err(wrong_stage(c));
        };
        Ok(Next::Done(result))
    }
}

fn render(c: &Ctx, prompt: &Value, schema: &str) -> Result<(Rendered, u64), RtError> {
    let mut renderer = Renderer::new(&c.p).without_formats();
    rerr(c, renderer.prompt(prompt))?;
    rerr(c, renderer.format(schema))?;
    rerr(c, renderer.finish())
}

fn host_step(builtin: &str, args: Vec<Option<Value>>, site: u32) -> Next {
    Next::Host(HostStep {
        builtin: Arc::from(builtin),
        args,
        site,
    })
}

fn wrong_stage(c: &Ctx) -> RtError {
    util::invalid(
        c,
        "unexpected commitment refinement stage",
        util::args_labels(&c.args),
    )
}
