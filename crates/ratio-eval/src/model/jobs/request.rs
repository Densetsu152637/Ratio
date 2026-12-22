//! Building the requests of the model-asking built-ins.

use std::fmt::Write as _;
use std::sync::Arc;

use super::simple::Shape::Plain;
use super::simple::{Shape, Simple};
use crate::error::RtError;
use crate::labels::Labels;
use crate::model::ask::{Ctx, Decode, Draft, Job, Out, Req};
use crate::model::quote::Plan as QuotePlan;
use crate::model::util::{self, Prompt, arg, invalid, text_of};
use crate::prompt::RenderError;
use crate::value::Value;

pub(super) fn rerr<T>(c: &Ctx, r: Result<T, RenderError>) -> Result<T, RtError> {
    r.map_err(|e| util::render_error(c, e, util::args_labels(&c.args)))
}

pub(super) fn prompt_arg(c: &Ctx, name: &str) -> Result<Value, RtError> {
    arg(c, name).ok_or_else(|| invalid(c, "a model call without its prompt", Labels::NONE))
}

pub(super) fn render_value(c: &Ctx, p: &Value) -> Result<(crate::prompt::Rendered, u64), RtError> {
    rerr(c, crate::prompt::render::render(&c.p, p))
}

pub(super) fn builtin_prompt(c: &Ctx) -> Result<Prompt<'_>, RtError> {
    rerr(c, Prompt::new(&c.p, &c.builtin))
}

/// The `i`th type argument.
pub(super) fn ty(c: &Ctx, i: usize) -> Result<u32, RtError> {
    c.type_args
        .get(i)
        .copied()
        .ok_or_else(|| invalid(c, "a typed model call without its type", Labels::NONE))
}

/// The call's result type (the lowering appends it last).
fn result_ty(c: &Ctx) -> Result<u32, RtError> {
    c.type_args.last().copied().ok_or_else(|| {
        invalid(
            c,
            "a typed model call without its result type",
            Labels::NONE,
        )
    })
}

/// A type's JSON Schema, and the work its derivation did.
pub(crate) fn schema(c: &Ctx, t: u32) -> Result<(String, u64), RtError> {
    let (s, w) = crate::schema::schema_text(&c.p, t);
    s.map(|s| (s, w))
        .map_err(|f| util::fault(c, f, Labels::NONE))
}

/// The instruction `model.extract` adds when its result holds a `Quote`.
pub(super) fn quote_part(pr: &mut Prompt<'_>) -> Result<(), RenderError> {
    let text = ratio_ir::prompts::of("quote").map_or("", |b| b.text("extract"));
    pr.trusted(text.to_owned(), Labels::NONE)
}

pub(super) fn set_bare(req: &mut Req) {
    if let Out::Json { bare, .. } = &mut req.out {
        *bare = true;
    }
}

/// A job over one request rendered from a prompt value (with the schema of `typed`'s type,
/// when given).
pub(super) fn simple(
    c: &Ctx,
    kind: Shape,
    repairs: u32,
    build: impl FnOnce(&mut crate::prompt::render::Renderer<'_>) -> Result<(), RenderError>,
    typed: Option<(u32, Decode)>,
    quotes: Option<Arc<QuotePlan>>,
) -> Result<Box<dyn Job>, RtError> {
    let mut r = crate::prompt::render::Renderer::new(&c.p);
    rerr(c, build(&mut r))?;
    let req =
        match typed {
            None => Req::text(rerr(c, r.finish())?),
            Some((t, decode)) => {
                let (schema, w) = schema(c, t)?;
                rerr(c, r.format(&schema))?;
                let mut req = Req::json(rerr(c, r.finish())?, schema, decode);
                req.work += w;
                if c.p.types.get(t as usize).is_some_and(|x| {
                    matches!(x, ratio_ir::Type::Str | ratio_ir::Type::UntrustedStr)
                }) {
                    set_bare(&mut req);
                }
                req
            }
        };
    let mut job = Simple::new(req, kind, repairs);
    job.quotes = quotes;
    Ok(Box::new(job))
}

/// A job over a built-in prompt whose reply is decoded at the call's result type.
pub(super) fn typed(
    c: &Ctx,
    kind: Shape,
    repairs: u32,
    build: impl Fn(&mut Prompt<'_>) -> Result<(), RenderError>,
) -> Result<Box<dyn Job>, RtError> {
    let t = result_ty(c)?;
    let (schema, w) = schema(c, t)?;
    let mut pr = builtin_prompt(c)?;
    rerr(c, build(&mut pr))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::At(t));
    req.work += w;
    if let Some(tokens) = lowering(c, false)? {
        let mut free = builtin_prompt(c)?.without_formats();
        rerr(c, build(&mut free))?;
        req.draft = Some(draft(c, free, tokens)?);
    }
    Ok(Box::new(Simple::new(req, kind, repairs)))
}

/// The free call of a `two_call` lowering, from its prompt without the schema.
pub(super) fn draft(c: &Ctx, pr: Prompt<'_>, tokens: u64) -> Result<Box<Draft>, RtError> {
    let (rendered, work) = rerr(c, pr.finish())?;
    Ok(Box::new(Draft {
        rendered,
        work,
        tokens,
    }))
}

/// The bound of a draft when `tokens` is not written.
const DRAFT_TOKENS: u64 = 1024;
/// The largest bound `tokens` may set.
const MAX_DRAFT_TOKENS: u64 = 65_536;

/// How the call lowers: `Some` draft bound for `two_call`, `None` for `single`. `quoted` says
/// the answer holds a `Quote`, which lowers as `two_call` when `lower` is not written and is
/// refused as `single`.
pub(super) fn lowering(c: &Ctx, quoted: bool) -> Result<Option<u64>, RtError> {
    // Only the `think` built-ins take `lower`; another built-in's `tokens` is not a draft's.
    if !c.builtin.starts_with("think.") {
        return Ok(None);
    }
    let refused = |m: &str| invalid(c, m, util::args_labels(&c.args));
    let two_call = match arg(c, "lower") {
        None => quoted,
        Some(v) => match util::variant_of(&c.p, &v) {
            Some((_, name, _)) if name == "two_call" => true,
            Some((_, name, _)) if name == "single" && !quoted => false,
            _ if quoted => return Err(refused("`lower: single` cannot check a `Quote`")),
            _ => return Err(refused("`lower` is `single` or `two_call`")),
        },
    };
    let tokens = arg(c, "tokens").filter(|t| !t.is_none());
    match (two_call, tokens) {
        (false, None) => Ok(None),
        (false, Some(_)) => Err(refused(
            "`tokens` bounds the draft of `lower: two_call` only",
        )),
        (true, None) => Ok(Some(DRAFT_TOKENS)),
        (true, Some(t)) => t
            .as_int()
            .and_then(|n| u64::try_from(n).ok())
            .filter(|n| (1..=MAX_DRAFT_TOKENS).contains(n))
            .map(Some)
            .ok_or_else(|| refused("`tokens` must be an integer from 1 to 65536")),
    }
}

/// The text-reply built-ins with a built-in prompt.
pub(super) fn text_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let mut pr = builtin_prompt(c)?;
    text_parts(c, &mut pr)?;
    Ok(Box::new(Simple::new(
        Req::text(rerr(c, pr.finish())?),
        Plain,
        0,
    )))
}

/// The parts and data of the text-reply built-in's prompt.
fn text_parts(c: &Ctx, pr: &mut Prompt) -> Result<(), RtError> {
    match &*c.builtin {
        "model.rewrite" => {
            let ins = arg(c, "instruction").unwrap_or_default();
            rerr(c, pr.part("instruct", &[], Labels::NONE))?;
            rerr(
                c,
                pr.part(
                    "instruction",
                    &[("instruction", ins.as_text().unwrap_or_default())],
                    ins.quick(),
                ),
            )?;
            rerr(c, pr.data("input", &arg(c, "input").unwrap_or_default()))?;
        }
        "model.translate" => {
            let to = arg(c, "to").unwrap_or_default();
            rerr(
                c,
                pr.part(
                    "instruct",
                    &[("to", to.as_text().unwrap_or_default())],
                    to.quick(),
                ),
            )?;
            rerr(c, pr.data("input", &arg(c, "input").unwrap_or_default()))?;
        }
        "think.step_back" => {
            rerr(c, pr.part("instruct", &[], Labels::NONE))?;
            rerr(
                c,
                pr.data("question", &arg(c, "question").unwrap_or_default()),
            )?;
        }
        "think.reconcile" => {
            rerr(c, pr.part("instruct", &[], Labels::NONE))?;
            rerr(
                c,
                pr.data("question", &arg(c, "question").unwrap_or_default()),
            )?;
            for (i, a) in arg(c, "answers")
                .and_then(|a| a.elements())
                .unwrap_or_default()
                .iter()
                .enumerate()
            {
                rerr(c, pr.data(&format!("answer {}", i + 1), a))?;
            }
        }
        _ => {
            // think.revise
            rerr(c, pr.part("instruct", &[], Labels::NONE))?;
            rerr(c, pr.data("work", &arg(c, "work").unwrap_or_default()))?;
            rerr(
                c,
                pr.data("critique", &arg(c, "critique").unwrap_or_default()),
            )?;
        }
    }
    Ok(())
}

/// A criterion list as trusted lines: `- name (weight w): description`.
pub(super) fn criteria_lines(p: &crate::prepare::Prepared, items: &[Value]) -> String {
    let mut s = String::new();
    for i in items {
        let name = i.field("name").map(|n| text_of(p, &n)).unwrap_or_default();
        let desc = i
            .field("description")
            .map(|n| text_of(p, &n))
            .unwrap_or_default();
        let w = i.field("weight").and_then(|w| w.as_float()).unwrap_or(1.0);
        if !s.is_empty() {
            s.push('\n');
        }
        let _ = write!(s, "- {name} (weight {w}): {desc}");
    }
    s
}

pub(super) fn compare_req(c: &Ctx, swapped: bool) -> Result<Req, RtError> {
    let t = result_ty(c)?;
    let (schema, w) = schema(c, t)?;
    let crit = arg(c, "criteria").unwrap_or_default();
    let (a, b) = (
        arg(c, "a").unwrap_or_default(),
        arg(c, "b").unwrap_or_default(),
    );
    let (first, second) = if swapped { (b, a) } else { (a, b) };
    let mut pr = builtin_prompt(c)?;
    rerr(c, pr.part("instruct", &[], Labels::NONE))?;
    rerr(
        c,
        pr.part(
            "criteria",
            &[("criteria", crit.as_text().unwrap_or_default())],
            crit.quick(),
        ),
    )?;
    rerr(c, pr.data("answer a", &first))?;
    rerr(c, pr.data("answer b", &second))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::At(t));
    req.work += w;
    Ok(req)
}
