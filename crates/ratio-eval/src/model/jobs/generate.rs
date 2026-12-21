//! The jobs of the `model` built-ins that generate: `generate`, `complete`, `logprobs`, `generate_n` and `chat_as`.

use super::many::GenerateN;
use super::request::{prompt_arg, render_value, simple, ty};
use super::simple::Shape::{Plain, Tokens};
use super::simple::Simple;
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::model::ask::{Ctx, Decode, Job, Out, Req};
use crate::model::quote::{self, Evidence};
use crate::model::util::{self, arg};

/// `model.generate`: one request rendered from the prompt.
pub(super) fn generate_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let p = prompt_arg(c, "p")?;
    simple(c, Plain, 0, |r| r.prompt(&p), None, None)
}

/// `model.generate_as::<T>`: a reply decoded as `T`, repaired up to `repairs` times.
pub(super) fn generate_as_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let p = prompt_arg(c, "p")?;
    let t = ty(c, 0)?;
    let repairs = util::repairs(c, 2)?;
    let plan = quote::plan(c, heap, t, &Evidence::Prompt(&p))?;
    simple(
        c,
        Plain,
        repairs,
        |pr| pr.prompt(&p),
        Some((t, Decode::At(t))),
        plan,
    )
}

/// `model.complete`: a raw completion of the text.
pub(super) fn complete_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let text = arg(c, "text").unwrap_or_default();
    let mut r = crate::prompt::render::Renderer::new(&c.p);
    r.user(
        "instruct",
        text.as_text().unwrap_or_default().to_owned(),
        true,
        text.quick(),
    )
    .map_err(|e| util::render_error(c, e, text.quick()))?;
    let mut req = Req::text(
        r.finish()
            .map_err(|e| util::render_error(c, e, Labels::NONE))?,
    );
    req.raw = true;
    Ok(Box::new(Simple::new(req, Plain, 0)))
}

/// `model.logprobs`: the reply with its token log probabilities.
pub(super) fn logprobs_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let p = prompt_arg(c, "p")?;
    let mut req = Req::text(render_value(c, &p)?);
    req.out = Out::Tokens;
    Ok(Box::new(Simple::new(req, Tokens, 0)))
}

/// `model.generate_n`: `n` samples of one prompt.
pub(super) fn generate_n_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let n = util::int_in(c, "n", 1, 1, 64)?;
    let p = prompt_arg(c, "p")?;
    let mut req = Req::text(render_value(c, &p)?);
    req.temperature = Some(0.8);
    Ok(Box::new(GenerateN {
        n: usize::try_from(n).unwrap_or(1),
        req: Some(req),
        heap: heap.clone(),
    }))
}

/// `model.chat_as::<T>`: a structured reply on a conversation.
/// A structured reply on a conversation (slice D): the instructions are rendered here,
/// with the `format` part, and sent as the chat request's `instructions` (no host renders
/// a prompt); the host appends them and the reply to the conversation.
pub(super) fn chat_as_job(c: &Ctx, heap: &Heap) -> Result<Box<dyn Job>, RtError> {
    let instructions = arg(c, "instructions").filter(|i| !i.is_none());
    let t = ty(c, 0)?;
    let repairs = util::repairs(c, 2)?;
    // A conversation's messages are no evidence: a `Quote` in `T` is refused.
    quote::plan(c, heap, t, &Evidence::Refused)?;
    simple(
        c,
        Plain,
        repairs,
        |r| match &instructions {
            Some(i) => r.prompt(i),
            None => Ok(()),
        },
        Some((t, Decode::At(t))),
        None,
    )
}
