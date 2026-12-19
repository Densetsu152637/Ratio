//! `model.summarize`: a summary held to its word limit.

use super::request::rerr;
use super::simple::Shape::Plain;
use super::simple::Simple;
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Job, Next, Reply, Req};
use crate::model::util::{Prompt, invalid};
use crate::value::Value;

/// The job `model.fit` summarises its dropped `context` turns with: one request, the turns as
/// framed `data` sections (each `(label, text)`), and the reply read as text. The call is made
/// as `c`'s built-in, with the texts of `model.fit`.
pub(crate) fn fit_summary_job(
    c: &Ctx,
    turns: &[(String, Value)],
    max_words: i64,
) -> Result<Box<dyn Job>, RtError> {
    let mut pr = rerr(c, Prompt::new(&c.p, "model.fit"))?;
    rerr(
        c,
        pr.part(
            "instruct",
            &[("max_words", &max_words.to_string())],
            Labels::NONE,
        ),
    )?;
    for (label, text) in turns {
        rerr(c, pr.data(label, text))?;
    }
    Ok(Box::new(Simple::new(
        Req::text(rerr(c, pr.finish())?),
        Plain,
        0,
    )))
}

/// `model.summarize`: one retry when the summary is over the limit by more than 20 %.
#[derive(Debug)]
pub(super) struct Summarize {
    pub(super) req: Option<Req>,
    pub(super) base: crate::prompt::Rendered,
    pub(super) max: u64,
    pub(super) retried: bool,
}

impl Job for Summarize {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let words = r.text.as_text().map_or(0, |t| t.split_whitespace().count()) as u64;
        if self.retried || words.saturating_mul(5) <= self.max.saturating_mul(6) {
            return Ok(Next::Done(r.text));
        }
        self.retried = true;
        let mut pr = crate::prompt::render::Renderer::from_rendered(&c.p, self.base.clone());
        let bp = ratio_ir::prompts::of("model.summarize").map_or("", |b| b.text("retry"));
        let t = ratio_ir::prompts::fill(
            bp,
            &[
                ("words", &words.to_string()),
                ("max_words", &self.max.to_string()),
            ],
        );
        rerr(c, pr.user("instruct", t, true, Labels::NONE))?;
        Ok(Next::Ask(Req::text(rerr(c, pr.finish())?)))
    }
}
