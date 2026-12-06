//! What each model-asking built-in asks, and what it makes of the replies.

use std::fmt::Write as _;
use std::sync::Arc;

use super::ask::{self, Ctx, Decode, Job, Next, Out, Reply, Req};
use super::quote::{self, Evidence, Plan as QuotePlan};
use super::util::{self, Prompt, arg, invalid, rec, text_of, unit, variant_of};
use super::{Fork, NativeKind};
use crate::error::{Kind, RtError, raise};
use crate::fork::ForkKind;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::prompt::RenderError;
use crate::value::Value;

/// The job of `c`'s built-in, or `None` when it is a plain host call.
///
/// # Errors
///
/// A malformed call, before any model call.
pub(crate) fn job_for(c: &Ctx, heap: &Heap) -> Result<Option<Box<dyn Job>>, RtError> {
    let b = &*c.builtin;
    let job: Box<dyn Job> = match b {
        "model.generate" => {
            let p = prompt_arg(c, "p")?;
            simple(c, Plain, 0, |r| r.prompt(&p), None, None)?
        }
        "model.generate_as" => {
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
            )?
        }
        "model.generate_rated" => rated_job(c, heap, None)?,
        "model.complete" => {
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
            Box::new(Simple::new(req, Plain, 0))
        }
        "model.logprobs" => {
            let p = prompt_arg(c, "p")?;
            let mut req = Req::text(render_value(c, &p)?);
            req.out = Out::Tokens;
            Box::new(Simple::new(req, Tokens, 0))
        }
        "model.generate_n" => {
            let n = util::int_in(c, "n", 1, 1, 64)?;
            let p = prompt_arg(c, "p")?;
            let mut req = Req::text(render_value(c, &p)?);
            req.temperature = Some(0.8);
            Box::new(GenerateN {
                n: usize::try_from(n).unwrap_or(1),
                req: Some(req),
                heap: heap.clone(),
            })
        }
        // A structured reply on a conversation (slice D): the instructions are rendered here,
        // with the `format` part, and sent as the chat request's `instructions` (no host renders
        // a prompt); the host appends them and the reply to the conversation.
        "model.chat_as" => {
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
            )?
        }
        "model.loop" => {
            return Err(raise(
                &c.p,
                Kind::Unsupported,
                &format!(
                    "`{b}` needs the engine's conversations and tool loop (stage 13's seams); \
                     use `model.chat` and `tools.dispatch_all`"
                ),
                Labels::NONE,
                c.loc,
            ));
        }
        "model.classify" => {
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
            Box::new(Classify {
                logprobs: req.logprobs,
                req: Some(req),
                ty: e,
            })
        }
        "model.choose" => {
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
            Box::new(Choose {
                logprobs: req.logprobs,
                req: Some(req),
                options: opts,
                heap: heap.clone(),
            })
        }
        "model.extract" => {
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
            Box::new(job)
        }
        "model.summarize" => {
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
            Box::new(Summarize {
                req: Some(Req::text(base.clone())),
                base: base.0,
                max: u64::try_from(max).unwrap_or(1),
                retried: false,
            })
        }
        "model.rewrite" | "model.translate" | "think.step_back" | "think.reconcile"
        | "think.revise" => text_job(c)?,
        "model.judge" => {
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
            })?
        }
        "model.score" => {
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
                    pr.trusted(lines, criteria.quick())?;
                    pr.data("candidate", &cand)
                },
            )?
        }
        "model.compare" => {
            let swap = arg(c, "swap").and_then(|s| s.as_bool()).unwrap_or(true);
            let first = compare_req(c, false)?;
            let second = if swap {
                Some(compare_req(c, true)?)
            } else {
                None
            };
            Box::new(Compare {
                first: Some(first),
                second,
                got: None,
                heap: heap.clone(),
            })
        }
        "model.rank" => {
            let items = arg(c, "items")
                .and_then(|i| i.elements())
                .unwrap_or_default();
            if items.is_empty() {
                return Err(invalid(c, "`model.rank` needs items", Labels::NONE));
            }
            let method = arg(c, "method")
                .and_then(|m| variant_of(&c.p, &m).map(|v| v.1))
                .unwrap_or_else(|| "listwise".to_owned());
            Box::new(Rank::new(c, items, &method, heap.clone()))
        }
        "think.steps" => {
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
            // The steps' notes are no evidence: a `Quote` in the answer is refused.
            quote::plan(c, heap, a, &Evidence::Refused)?;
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
            let p = prompt_arg(c, "p")?;
            let mut pr = rerr(c, Prompt::from_prompt(&c.p, &c.builtin, &p))?;
            rerr(c, pr.part("instruct", &[], Labels::NONE))?;
            let mut list = String::from(ratio_ir::prompts::STEPS_HEAD);
            for (i, s) in steps.iter().enumerate() {
                let _ = write!(list, "\n{}. {}", i + 1, text_of(&c.p, s));
            }
            let sl = steps.iter().fold(Labels::NONE, |l, s| l | s.quick());
            rerr(c, pr.trusted(list, sl))?;
            rerr(c, pr.schema(&schema))?;
            let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::Custom);
            req.work += w;
            Box::new(Steps {
                req: Some(req),
                names: steps.iter().map(|s| text_of(&c.p, s)).collect(),
                answer: a,
                heap: heap.clone(),
                repairs: util::repairs(c, 2)?,
            })
        }
        "think.plan" => {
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
            )?
        }
        "think.replan" => {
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
            })?
        }
        "think.decompose" => {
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
            )?
        }
        "think.hypothesize" => {
            let n = util::int_in(c, "n", 3, 1, 50)?;
            let obs = arg(c, "observations").unwrap_or_default();
            let ns = n.to_string();
            typed(c, Count(usize::try_from(n).unwrap_or(3), true), 0, |pr| {
                pr.part("instruct", &[("n", &ns)], Labels::NONE)?;
                pr.data("observations", &obs)
            })?
        }
        "think.reflect" => {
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
            })?
        }
        "think.rubric" => {
            let n = util::int_in(c, "n", 5, 1, 50)?;
            let task = arg(c, "task").unwrap_or_default();
            let ns = n.to_string();
            typed(c, Count(usize::try_from(n).unwrap_or(5), true), 0, |pr| {
                pr.part("instruct", &[("n", &ns)], Labels::NONE)?;
                pr.data("task", &task)
            })?
        }
        "think.critique" => {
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
            })?
        }
        "think.verify" => {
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
            )?
        }
        "think.counterexample" => {
            let claim = arg(c, "claim").unwrap_or_default();
            let context = arg(c, "context").filter(|x| !x.is_none());
            typed(c, Plain, 0, |pr| {
                pr.part("instruct", &[], Labels::NONE)?;
                pr.data("claim", &claim)?;
                if let Some(x) = &context {
                    pr.context(x)?;
                }
                Ok(())
            })?
        }
        "think.consensus" => Box::new(super::think::Consensus::new(c, heap.clone())?),
        "think.confidence" => Box::new(super::think::Confidence::new(c, heap.clone())?),
        "think.needs_lookup" => Box::new(super::think::NeedsLookup::new(c, heap.clone())?),
        _ => return Ok(None),
    };
    Ok(Some(job))
}

// ---- building requests ----

fn rerr<T>(c: &Ctx, r: Result<T, RenderError>) -> Result<T, RtError> {
    r.map_err(|e| util::render_error(c, e, util::args_labels(&c.args)))
}

fn prompt_arg(c: &Ctx, name: &str) -> Result<Value, RtError> {
    arg(c, name).ok_or_else(|| invalid(c, "a model call without its prompt", Labels::NONE))
}

fn render_value(c: &Ctx, p: &Value) -> Result<(crate::prompt::Rendered, u64), RtError> {
    rerr(c, crate::prompt::render::render(&c.p, p))
}

fn builtin_prompt(c: &Ctx) -> Result<Prompt<'_>, RtError> {
    rerr(c, Prompt::new(&c.p, &c.builtin))
}

/// The `i`th type argument.
fn ty(c: &Ctx, i: usize) -> Result<u32, RtError> {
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
fn quote_part(pr: &mut Prompt<'_>) -> Result<(), RenderError> {
    let text = ratio_ir::prompts::of("quote").map_or("", |b| b.text("extract"));
    pr.trusted(text.to_owned(), Labels::NONE)
}

fn set_bare(req: &mut Req) {
    if let Out::Json { bare, .. } = &mut req.out {
        *bare = true;
    }
}

/// A job over one request rendered from a prompt value (with the schema of `typed`'s type,
/// when given).
fn simple(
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
fn typed(
    c: &Ctx,
    kind: Shape,
    repairs: u32,
    build: impl FnOnce(&mut Prompt<'_>) -> Result<(), RenderError>,
) -> Result<Box<dyn Job>, RtError> {
    let t = result_ty(c)?;
    let (schema, w) = schema(c, t)?;
    let mut pr = builtin_prompt(c)?;
    rerr(c, build(&mut pr))?;
    rerr(c, pr.schema(&schema))?;
    let mut req = Req::json(rerr(c, pr.finish())?, schema, Decode::At(t));
    req.work += w;
    Ok(Box::new(Simple::new(req, kind, repairs)))
}

/// The text-reply built-ins with a built-in prompt.
fn text_job(c: &Ctx) -> Result<Box<dyn Job>, RtError> {
    let mut pr = builtin_prompt(c)?;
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
    Ok(Box::new(Simple::new(
        Req::text(rerr(c, pr.finish())?),
        Plain,
        0,
    )))
}

/// A criterion list as trusted lines: `- name (weight w): description`.
fn criteria_lines(p: &crate::prepare::Prepared, items: &[Value]) -> String {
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

fn compare_req(c: &Ctx, swapped: bool) -> Result<Req, RtError> {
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

// ---- jobs ----

/// What a [`Simple`] job checks and makes of its reply.
#[derive(Debug)]
enum Shape {
    Plain,
    Tokens,
    Judge,
    Critique,
    Verify {
        n: usize,
        heap: Heap,
    },
    Plan(usize),
    Replan(Value),
    /// A list of at most (or, `true`, exactly) this many.
    Count(usize, bool),
    Score {
        criteria: Vec<(String, f64)>,
        heap: Heap,
    },
}

use Shape::{Count, Critique, Judge, Plain, Plan, Replan, Score, Tokens, Verify};

/// One request; its reply, checked and shaped.
#[derive(Debug)]
struct Simple {
    req: Option<Req>,
    shape: Shape,
    repairs: u32,
    /// What the reply's quotes are checked against, when its type holds a `Quote`.
    quotes: Option<Arc<QuotePlan>>,
}

impl Simple {
    fn new(req: Req, shape: Shape, repairs: u32) -> Simple {
        Simple {
            req: Some(req),
            shape,
            repairs,
            quotes: None,
        }
    }
}

fn float(v: &Value, name: &str) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "a score")]
    v.field(name)
        .and_then(|x| x.as_float().or_else(|| x.as_int().map(|i| i as f64)))
}

fn in_unit(x: Option<f64>) -> bool {
    x.is_some_and(|x| (0.0..=1.0).contains(&x))
}

impl Job for Simple {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "a job started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn quotes(&self) -> Option<Arc<QuotePlan>> {
        self.quotes.clone()
    }

    fn check(&self, c: &Ctx, v: &Value) -> Vec<String> {
        let mut out = Vec::new();
        match &self.shape {
            Judge => {
                if !in_unit(float(v, "score")) {
                    out.push("/score: must be from 0 to 1".to_owned());
                }
            }
            Critique => {
                let blocker = v
                    .field("issues")
                    .and_then(|i| i.elements())
                    .unwrap_or_default()
                    .iter()
                    .any(|i| {
                        i.field("severity")
                            .and_then(|s| variant_of(&c.p, &s))
                            .is_some_and(|s| s.1 == "blocker")
                    });
                if blocker && v.field("pass").and_then(|p| p.as_bool()) == Some(true) {
                    out.push("/pass: must be false when an issue is a blocker".to_owned());
                }
            }
            Verify { n, .. } => {
                for x in v
                    .field("citations")
                    .and_then(|x| x.elements())
                    .unwrap_or_default()
                {
                    if !x
                        .as_int()
                        .is_some_and(|i| i >= 1 && usize::try_from(i).is_ok_and(|i| i <= *n))
                    {
                        out.push(format!("/citations: each must be the number of a piece of evidence, from 1 to {n}"));
                        break;
                    }
                }
            }
            Plan(max) => {
                let steps = v
                    .field("steps")
                    .and_then(|s| s.elements())
                    .unwrap_or_default();
                if steps.len() > *max {
                    out.push(format!("/steps: at most {max} steps"));
                }
                let mut earlier: Vec<String> = Vec::new();
                for (i, s) in steps.iter().enumerate() {
                    for d in s
                        .field("depends_on")
                        .and_then(|d| d.elements())
                        .unwrap_or_default()
                    {
                        let d = text_of(&c.p, &d);
                        if !earlier.contains(&d) {
                            out.push(format!(
                                "/steps/{i}/depends_on: `{d}` is not an earlier step"
                            ));
                        }
                    }
                    earlier.push(
                        s.field("title")
                            .map(|t| text_of(&c.p, &t))
                            .unwrap_or_default(),
                    );
                }
            }
            Replan(old) => {
                let new = v
                    .field("steps")
                    .and_then(|s| s.elements())
                    .unwrap_or_default();
                for s in old
                    .field("steps")
                    .and_then(|s| s.elements())
                    .unwrap_or_default()
                {
                    let done = s
                        .field("status")
                        .and_then(|x| variant_of(&c.p, &x))
                        .is_some_and(|x| x.1 == "done");
                    if done && !new.iter().any(|n| crate::ops::eq(n, &s)) {
                        let t = s
                            .field("title")
                            .map(|t| text_of(&c.p, &t))
                            .unwrap_or_default();
                        out.push(format!(
                            "/steps: the done step `{t}` must be kept unchanged"
                        ));
                    }
                }
            }
            Count(n, exact) => {
                let len = v.elements().map_or(0, |l| l.len());
                if (*exact && len != *n) || len > *n {
                    out.push(format!(
                        "/: {} {n} items",
                        if *exact { "exactly" } else { "at most" }
                    ));
                }
            }
            Score { criteria, .. } => {
                let scores = v
                    .field("scores")
                    .and_then(|s| s.elements())
                    .unwrap_or_default();
                let names: Vec<String> = scores
                    .iter()
                    .map(|s| {
                        s.field("name")
                            .map(|n| text_of(&c.p, &n))
                            .unwrap_or_default()
                    })
                    .collect();
                for (name, _) in criteria {
                    if names.iter().filter(|n| *n == name).count() != 1 {
                        out.push(format!("/scores: `{name}` must be scored once"));
                    }
                }
                if names.len() != criteria.len() {
                    out.push("/scores: one score per criterion, and no others".to_owned());
                }
                if !scores.iter().all(|s| in_unit(float(s, "score"))) {
                    out.push("/scores: every score must be from 0 to 1".to_owned());
                }
            }
            Plain | Tokens => {}
        }
        out
    }

    fn reply(&mut self, cx: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let labels = r.value.quick();
        let fault = |f| util::fault(c, f, labels);
        Ok(Next::Done(match &self.shape {
            Tokens => {
                let tokens = r.tokens.unwrap_or_default();
                rec(cx.heap, vec![("text", r.text), ("tokens", tokens)]).map_err(fault)?
            }
            // A `supported` with no citations is `unknown` (chapter 06, `think.verify`).
            Verify { heap, .. } => {
                let supported = r
                    .value
                    .field("status")
                    .and_then(|s| variant_of(&c.p, &s))
                    .is_some_and(|s| s.1 == "supported");
                let cited = r
                    .value
                    .field("citations")
                    .and_then(|x| x.elements())
                    .is_some_and(|x| !x.is_empty());
                if supported && !cited {
                    replace(
                        heap,
                        &r.value,
                        "status",
                        unit(&c.p, "VerificationStatus", "unknown").map_err(fault)?,
                    )
                    .map_err(fault)?
                } else {
                    r.value
                }
            }
            // The total is the weighted mean of the scores, computed here.
            Score { criteria, heap } => {
                let scores = r
                    .value
                    .field("scores")
                    .and_then(|s| s.elements())
                    .unwrap_or_default();
                let (mut sum, mut weights) = (0.0, 0.0);
                for s in &scores {
                    let name = s
                        .field("name")
                        .map(|n| text_of(&c.p, &n))
                        .unwrap_or_default();
                    let w = criteria
                        .iter()
                        .find(|(n, _)| *n == name)
                        .map_or(0.0, |x| x.1);
                    sum += w * float(s, "score").unwrap_or(0.0);
                    weights += w;
                }
                let total = if weights > 0.0 { sum / weights } else { 0.0 };
                replace(
                    heap,
                    &r.value,
                    "total",
                    Value::float(total).with_labels(labels),
                )
                .map_err(fault)?
            }
            _ => r.value,
        }))
    }
}

/// `rec` with field `name` replaced by `v` (the record's other fields kept).
#[allow(
    clippy::needless_pass_by_value,
    reason = "callers build the value for it"
)]
pub(crate) fn replace(
    heap: &Heap,
    record: &Value,
    name: &str,
    v: Value,
) -> Result<Value, crate::value::Fault> {
    let crate::value::Repr::Record(r) = &record.repr else {
        return Ok(record.clone());
    };
    let fields: Vec<(&str, Value)> = r
        .layout
        .names
        .iter()
        .zip(r.items.iter())
        .map(|(n, x)| (&**n, if &**n == name { &v } else { x }.clone()))
        .collect();
    Ok(rec(heap, fields)?.with_labels(record.labels()))
}

/// Whether `opts.sampling.logprobs` asks for log probabilities (any value from 1). It is
/// opt-in, so a request without it, its digest and its tape are as before.
fn wants_logprobs(c: &Ctx) -> bool {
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
fn label_conf(c: &Ctx, r: &Reply, label: &str, asked: bool) -> (Option<f64>, Option<String>) {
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
fn with_confidence(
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

/// `model.classify`: the reply is one of the enum's variant names.
#[derive(Debug)]
struct Classify {
    req: Option<Req>,
    ty: u32,
    /// `opts.sampling.logprobs` asked for log probabilities.
    logprobs: bool,
}

impl Job for Classify {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn decode(&self, cx: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let label = match crate::json::decode(cx.p, cx.heap, j, self.ty) {
            Ok(Ok(v)) => v,
            Ok(Err(v)) => return Err(v),
            Err(_) => return Err(vec!["the reply could not be decoded".to_owned()]),
        };
        let none = Value::none();
        rec(cx.heap, vec![("label", label), ("confidence", none)])
            .map_err(|_| vec!["the result could not be built".to_owned()])
    }

    fn reply(&mut self, cx: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let name = r
            .value
            .field("label")
            .and_then(|l| variant_of(&c.p, &l))
            .map(|x| x.1)
            .unwrap_or_default();
        let (conf, warn) = label_conf(c, &r, &name, self.logprobs);
        with_confidence(cx.heap, c, r.value, conf, warn)
    }
}

/// `model.choose`: the reply is one of the options; the result names its index.
#[derive(Debug)]
struct Choose {
    req: Option<Req>,
    options: Vec<String>,
    heap: Heap,
    /// `opts.sampling.logprobs` asked for log probabilities.
    logprobs: bool,
}

impl Job for Choose {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let s = match &j.repr {
            crate::value::Repr::Json(d) => match &d.node {
                crate::value::Json::Str(s) => s.as_str().to_owned(),
                _ => {
                    return Err(vec![
                        "/: must be one of the options, as a string".to_owned(),
                    ]);
                }
            },
            _ => {
                return Err(vec![
                    "/: must be one of the options, as a string".to_owned(),
                ]);
            }
        };
        let Some(i) = self.options.iter().position(|o| *o == s) else {
            return Err(vec!["/: must be exactly one of the options".to_owned()]);
        };
        let labels = j.quick();
        rec(
            &self.heap,
            vec![
                (
                    "index",
                    Value::int(i64::try_from(i).unwrap_or(0)).with_labels(labels),
                ),
                ("label", Value::text(&s).with_labels(labels)),
                ("confidence", Value::none()),
            ],
        )
        .map_err(|_| vec!["the result could not be built".to_owned()])
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let label = r
            .value
            .field("label")
            .and_then(|l| l.as_text().map(str::to_owned))
            .unwrap_or_default();
        let (conf, warn) = label_conf(c, &r, &label, self.logprobs);
        with_confidence(&self.heap, c, r.value, conf, warn)
    }
}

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
struct Summarize {
    req: Option<Req>,
    base: crate::prompt::Rendered,
    max: u64,
    retried: bool,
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

/// `model.compare`: with `swap`, a second request with the answers reversed; disagreeing
/// winners make a tie.
#[derive(Debug)]
struct Compare {
    first: Option<Req>,
    second: Option<Req>,
    got: Option<Value>,
    heap: Heap,
}

impl Job for Compare {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.first
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let Some(first) = self.got.take() else {
            if let Some(second) = self.second.take() {
                self.got = Some(r.value);
                return Ok(Next::Ask(second));
            }
            return Ok(Next::Done(r.value));
        };
        let winner = |v: &Value| {
            v.field("winner")
                .and_then(|w| variant_of(&c.p, &w))
                .map(|w| w.1)
                .unwrap_or_default()
        };
        let (a, b) = (winner(&first), winner(&r.value));
        // In the second request `a` was answer b.
        let b = match b.as_str() {
            "a" => "b".to_owned(),
            "b" => "a".to_owned(),
            x => x.to_owned(),
        };
        let labels = first.quick() | r.value.quick();
        let fault = |f| util::fault(c, f, labels);
        let margin = f64::midpoint(
            float(&first, "margin").unwrap_or(0.0),
            float(&r.value, "margin").unwrap_or(0.0),
        );
        let mut v = replace(&self.heap, &first, "margin", Value::float(margin)).map_err(fault)?;
        if a != b {
            v = replace(
                &self.heap,
                &v,
                "winner",
                unit(&c.p, "Winner", "tie").map_err(fault)?,
            )
            .map_err(fault)?;
        }
        Ok(Next::Done(v.with_labels(labels)))
    }
}

/// `model.generate_n`: `n` samples, in parallel within the frame's width.
#[derive(Debug)]
struct GenerateN {
    n: usize,
    req: Option<Req>,
    heap: Heap,
}

impl Job for GenerateN {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        let req = self
            .req
            .take()
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))?;
        let template = Arc::new(super::native::AskTemplate {
            ctx: c.clone(),
            req,
        });
        let mut thunks = Vec::with_capacity(self.n);
        for i in 0..self.n {
            let v = Value::new_native(
                &self.heap,
                NativeKind::Ask(Arc::clone(&template), u32::try_from(i).unwrap_or(0)),
                Vec::new(),
            )
            .map_err(|f| util::fault(c, f, Labels::NONE))?;
            thunks.push(v);
        }
        Ok(Next::Fork(Fork {
            node: c.node,
            kind: ForkKind::All,
            thunks,
            limit: None,
            own: Labels::NONE,
            fold: None,
        }))
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, _: Reply) -> Result<Next, RtError> {
        Err(invalid(
            c,
            "generate_n asks through its branches",
            Labels::NONE,
        ))
    }

    fn called(&mut self, _: &mut Cx<'_>, _: &Ctx, v: Value) -> Result<Next, RtError> {
        Ok(Next::Done(v))
    }
}

/// `think.steps`: one note per step and the answer, in one structured reply.
#[derive(Debug)]
struct Steps {
    req: Option<Req>,
    names: Vec<String>,
    answer: u32,
    heap: Heap,
    repairs: u32,
}

impl Job for Steps {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn decode(&self, cx: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let bad = |m: String| vec![m];
        let mut trace = Vec::with_capacity(self.names.len());
        for (i, s) in self.names.iter().enumerate() {
            let key = format!("step_{}", i + 1);
            let note = crate::json::get(j, &format!("/{key}"))
                .ok()
                .filter(|n| !n.is_none())
                .ok_or_else(|| bad(format!("/{key}: missing")))?;
            let text = match &note.repr {
                crate::value::Repr::Json(d) => match &d.node {
                    crate::value::Json::Str(t) => t.as_str().to_owned(),
                    _ => return Err(bad(format!("/{key}: must be a string"))),
                },
                _ => return Err(bad(format!("/{key}: must be a string"))),
            };
            let labels = note.quick();
            let n = rec(
                cx.heap,
                vec![
                    ("step", Value::text(s)),
                    ("note", Value::text(&text).with_labels(labels)),
                ],
            )
            .map_err(|_| bad("the trace could not be built".to_owned()))?;
            trace.push(n);
        }
        let a = crate::json::get(j, "/answer").map_err(|_| bad("/answer: missing".to_owned()))?;
        let answer = match crate::json::decode(cx.p, cx.heap, &a, self.answer) {
            Ok(Ok(v)) => v,
            Ok(Err(v)) => return Err(v.into_iter().map(|x| format!("/answer{x}")).collect()),
            Err(_) => return Err(bad("/answer: could not be decoded".to_owned())),
        };
        let trace = Value::list(trace).map_err(|_| bad("too many steps".to_owned()))?;
        rec(&self.heap, vec![("answer", answer), ("trace", trace)])
            .map_err(|_| bad("the result could not be built".to_owned()))
    }

    fn reply(&mut self, _: &mut Cx<'_>, _: &Ctx, r: Reply) -> Result<Next, RtError> {
        Ok(Next::Done(r.value))
    }
}

/// `model.rank`: the items are shown (callbacks) first; then `listwise` (one request for up to
/// 20 items, else pointwise), `pointwise` (one score per item) or `pairwise` (a binary
/// insertion sort by comparisons, about n log n requests).
#[derive(Debug)]
struct Rank {
    items: Vec<Value>,
    shown: Vec<Value>,
    show: Value,
    method: String,
    criteria: Value,
    heap: Heap,
    /// Pointwise: the scores so far.
    scores: Vec<(f64, Value)>,
    /// Pairwise: the sorted indexes, the item being inserted and the search bounds.
    sorted: Vec<usize>,
    inserting: usize,
    lo: usize,
    hi: usize,
}

impl Rank {
    fn new(c: &Ctx, items: Vec<Value>, method: &str, heap: Heap) -> Rank {
        let method = if method == "listwise" && items.len() > 20 {
            "pointwise".to_owned()
        } else {
            method.to_owned()
        };
        Rank {
            items,
            shown: Vec::new(),
            show: arg(c, "show").unwrap_or_default(),
            method,
            criteria: arg(c, "criteria").unwrap_or_default(),
            heap,
            scores: Vec::new(),
            sorted: Vec::new(),
            inserting: 0,
            lo: 0,
            hi: 0,
        }
    }

    fn crit_part(&self, c: &Ctx, pr: &mut Prompt<'_>) -> Result<(), RtError> {
        let t = self.criteria.as_text().unwrap_or_default();
        rerr(
            c,
            pr.part("criteria", &[("criteria", t)], self.criteria.quick()),
        )
    }

    fn listwise(&self, c: &Ctx) -> Result<Next, RtError> {
        let schema = "{\"type\":\"array\",\"items\":{\"type\":\"integer\"}}".to_owned();
        let mut pr = builtin_prompt(c)?;
        rerr(c, pr.part("instruct", &[], Labels::NONE))?;
        self.crit_part(c, &mut pr)?;
        for (i, s) in self.shown.iter().enumerate() {
            rerr(c, pr.data(&format!("item {}", i + 1), s))?;
        }
        rerr(c, pr.schema(&schema))?;
        Ok(Next::Ask(Req::json(
            rerr(c, pr.finish())?,
            schema,
            Decode::Custom,
        )))
    }

    fn point(&self, c: &Ctx, i: usize) -> Result<Next, RtError> {
        let schema = "{\"type\":\"object\",\"properties\":{\"score\":{\"type\":\"number\"},\"reasons\":{\"type\":\"string\"}},\"required\":[\"score\",\"reasons\"]}".to_owned();
        let mut pr = builtin_prompt(c)?;
        rerr(c, pr.part("point", &[], Labels::NONE))?;
        self.crit_part(c, &mut pr)?;
        rerr(c, pr.data("item", &self.shown[i]))?;
        rerr(c, pr.schema(&schema))?;
        Ok(Next::Ask(Req::json(
            rerr(c, pr.finish())?,
            schema,
            Decode::Custom,
        )))
    }

    fn pair(&self, c: &Ctx) -> Result<Next, RtError> {
        let mid = usize::midpoint(self.lo, self.hi);
        let other = self.sorted[mid];
        let schema = "{\"type\":\"object\",\"properties\":{\"winner\":{\"enum\":[\"a\",\"b\",\"tie\"]}},\"required\":[\"winner\"]}".to_owned();
        let mut pr = rerr(c, Prompt::new(&c.p, "model.compare"))?;
        rerr(c, pr.part("instruct", &[], Labels::NONE))?;
        let t = self.criteria.as_text().unwrap_or_default();
        rerr(
            c,
            pr.part("criteria", &[("criteria", t)], self.criteria.quick()),
        )?;
        rerr(c, pr.data("answer a", &self.shown[self.inserting]))?;
        rerr(c, pr.data("answer b", &self.shown[other]))?;
        rerr(c, pr.schema(&schema))?;
        Ok(Next::Ask(Req::json(
            rerr(c, pr.finish())?,
            schema,
            Decode::Custom,
        )))
    }

    fn done(&self, c: &Ctx, order: &[(usize, f64)]) -> Result<Next, RtError> {
        let mut out = Vec::with_capacity(order.len());
        for (i, s) in order {
            out.push(
                rec(
                    &self.heap,
                    vec![
                        ("value", self.items[*i].clone()),
                        ("score", Value::float(*s)),
                        ("reasons", Value::none()),
                    ],
                )
                .map_err(|f| util::fault(c, f, Labels::NONE))?,
            );
        }
        Ok(Next::Done(
            Value::list(out).map_err(|f| util::fault(c, f, Labels::NONE))?,
        ))
    }

    fn after_shown(&mut self, c: &Ctx) -> Result<Next, RtError> {
        match self.method.as_str() {
            "listwise" => self.listwise(c),
            "pairwise" => {
                self.sorted = vec![0];
                self.inserting = 1;
                if self.items.len() == 1 {
                    return self.done(c, &[(0, 1.0)]);
                }
                self.lo = 0;
                self.hi = 1;
                self.pair(c)
            }
            _ => self.point(c, 0),
        }
    }
}

impl Job for Rank {
    fn start(&mut self, _: &mut Cx<'_>, _: &Ctx) -> Result<Next, RtError> {
        Ok(Next::Call(self.show.clone(), vec![self.items[0].clone()]))
    }

    fn called(&mut self, _: &mut Cx<'_>, c: &Ctx, v: Value) -> Result<Next, RtError> {
        self.shown.push(v);
        if self.shown.len() < self.items.len() {
            return Ok(Next::Call(
                self.show.clone(),
                vec![self.items[self.shown.len()].clone()],
            ));
        }
        self.after_shown(c)
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        // Validated in `reply`, from the JSON itself.
        Ok(j.clone())
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let n = self.items.len();
        let j = &r.value;
        match self.method.as_str() {
            "listwise" => {
                let order: Vec<usize> = (0..n)
                    .filter_map(|k| crate::json::get(j, &format!("/{k}")).ok())
                    .filter_map(|x| json_int(&x))
                    .filter_map(|i| usize::try_from(i).ok())
                    .collect();
                let mut seen = vec![false; n];
                let ok = order.len() == n
                    && order
                        .iter()
                        .all(|i| *i >= 1 && *i <= n && !std::mem::replace(&mut seen[*i - 1], true));
                if !ok {
                    return Err(util::mismatch(
                        c,
                        &["/: every item number from 1 exactly once".to_owned()],
                        r.value.quick(),
                    ));
                }
                #[allow(clippy::cast_precision_loss, reason = "positions of at most 20")]
                let scored: Vec<(usize, f64)> = order
                    .iter()
                    .enumerate()
                    .map(|(pos, i)| (*i - 1, (n - pos) as f64 / n as f64))
                    .collect();
                self.done(c, &scored)
            }
            "pairwise" => {
                let winner = crate::json::get(j, "/winner")
                    .ok()
                    .and_then(|w| json_str(&w))
                    .unwrap_or_default();
                let mid = usize::midpoint(self.lo, self.hi);
                // `a` is the item being inserted: better goes before.
                if winner == "a" {
                    self.hi = mid;
                } else {
                    self.lo = mid + 1;
                }
                if self.lo >= self.hi {
                    self.sorted.insert(self.lo, self.inserting);
                    self.inserting += 1;
                    if self.inserting == n {
                        #[allow(clippy::cast_precision_loss, reason = "positions")]
                        let scored: Vec<(usize, f64)> = self
                            .sorted
                            .iter()
                            .enumerate()
                            .map(|(pos, i)| (*i, (n - pos) as f64 / n as f64))
                            .collect();
                        return self.done(c, &scored);
                    }
                    self.lo = 0;
                    self.hi = self.sorted.len();
                }
                self.pair(c)
            }
            _ => {
                let s = crate::json::get(j, "/score")
                    .ok()
                    .and_then(|x| json_num(&x))
                    .filter(|x| (0.0..=1.0).contains(x));
                let Some(s) = s else {
                    return Err(util::mismatch(
                        c,
                        &["/score: must be from 0 to 1".to_owned()],
                        r.value.quick(),
                    ));
                };
                let i = self.scores.len();
                self.scores.push((s, Value::unit()));
                if i + 1 < n {
                    return self.point(c, i + 1);
                }
                let mut order: Vec<(usize, f64)> = self
                    .scores
                    .iter()
                    .enumerate()
                    .map(|(i, (s, _))| (i, *s))
                    .collect();
                // Best first; ties keep item order.
                order.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                self.done(c, &order)
            }
        }
    }
}

fn json_node(v: &Value) -> Option<&crate::value::Json> {
    match &v.repr {
        crate::value::Repr::Json(d) => Some(&d.node),
        _ => None,
    }
}

pub(crate) fn json_int(v: &Value) -> Option<i64> {
    match json_node(v)? {
        crate::value::Json::Int(i) => Some(*i),
        _ => None,
    }
}

pub(crate) fn json_num(v: &Value) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "a JSON number")]
    match json_node(v)? {
        crate::value::Json::Int(i) => Some(*i as f64),
        crate::value::Json::Float(f) => Some(*f),
        _ => None,
    }
}

pub(crate) fn json_str(v: &Value) -> Option<String> {
    match json_node(v)? {
        crate::value::Json::Str(s) => Some(s.as_str().to_owned()),
        _ => None,
    }
}
