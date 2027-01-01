//! `think.answer_from` (chapter 06, `think`, "Answering from evidence"): a question answered
//! from numbered passages, with the excerpts that show the answer checked against them.
//!
//! The call is a task of its own that drives smaller ones (as `model.fit` drives its summary):
//!
//! 1. **Prompt.** The instruction, the question (priority 9) and each passage as a `data`
//!    section labelled `passage 1`, `passage 2`, … in list order (priority 8 for the first,
//!    falling to 2 for the last, so the last is cut or dropped first). A passage's `id` and
//!    `source` are never read: nothing of them reaches a model.
//! 2. **Fit.** With `tokens`, the prompt goes through `model.fit` with `truncate: true`; the
//!    passages that survive (cut ones included) are the ones the model is shown. A question that
//!    did not survive whole is `Invalid`.
//! 3. **Ask.** One request with a fixed schema (a status, an answer, up to eight excerpts as
//!    plain strings, and what is missing). The caller's `opts.repairs` (default 1) is the budget
//!    for every repair, a schema's and the excerpts'.
//! 4. **Abstention first.** A reply that says the passages do not answer is
//!    `Insufficient { model_abstained }`, its excerpts never looked at.
//! 5. **Check.** The excerpts of an answered reply are resolved against the shown passages by
//!    the same resolver `Quote` fields use. When none is found and a repair remains, one repair
//!    call asks again with the problems; when none is found after that, the answer is dropped
//!    (`no_quote`).
//! 6. **Derive.** `cites` are the passages that contain a verified excerpt, found by the
//!    interpreter and never claimed by the model. With `verify`, one `think.verify` call over the
//!    excerpts alone decides whether they support the answer.

use std::sync::Arc;

use ratio_ir::SectionKind;

use super::ask::{Ctx, Decode, Job, ModelTask, Next, Reply, Req};
use super::quote::{self, Hay, Miss, Plan};
use super::util::{self, Prompt, arg, invalid, rec, unit, with_payload};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{Repr, Section, Value};

/// The most passages a call may be given.
pub(crate) const MAX_PASSAGES: usize = 64;
/// The most excerpts a reply may hold (and `max_quotes` may ask to keep).
pub(crate) const MAX_ASKED: i64 = 8;
/// The priority of the question: it goes last.
const QUESTION_PRIORITY: u8 = 9;

/// The reply's fixed schema: `{ status, answer?, quotes, missing? }`.
const ANSWER_SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"status":{"type":"string","enum":["answered","insufficient"]},"#,
    r#""answer":{"type":"string","description":"Your answer, from the passages only"},"#,
    r#""quotes":{"type":"array","items":{"type":"string"},"minItems":0,"maxItems":8,"#,
    r#""description":"Up to 8 excerpts, copied exactly from the passages, that show the answer"},"#,
    r#""missing":{"type":"string","description":"What the passages lack, when they do not answer"}},"#,
    r#""required":["status","quotes"],"additionalProperties":false}"#
);

/// `think.verify`'s schema.
const VERIFY_SCHEMA: &str = concat!(
    r#"{"type":"object","properties":{"status":{"type":"string","enum":["supported","refuted","unknown"]},"#,
    r#""citations":{"type":"array","items":{"type":"integer"}},"reasons":{"type":"string"}},"#,
    r#""required":["status","citations","reasons"],"additionalProperties":false}"#
);

/// The priority of passage `i` of `n` (best first): `8 - min(6, ⌊6i / (n - 1)⌋)`, 8 for one.
fn rank_priority(i: usize, n: usize) -> u8 {
    if n <= 1 {
        return 8;
    }
    let drop = (6 * i / (n - 1)).min(6);
    8 - u8::try_from(drop).unwrap_or(6)
}

/// What the task is waiting for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum St {
    Begin,
    Fitting,
    Answering,
    /// The check's charge is paid, then the resolver is called.
    Charging,
    Resolving,
    Repairing,
    Verifying,
    Over,
}

/// A decoded reply.
#[derive(Debug)]
struct Said {
    answered: bool,
    answer: String,
    quotes: Vec<Value>,
    missing: Option<Value>,
}

/// See the module documentation.
#[derive(Debug)]
pub(crate) struct AnswerFrom {
    c: Ctx,
    heap: Heap,
    labels: Labels,
    st: St,
    passages: Vec<Value>,
    question: Value,
    tokens: Option<Value>,
    max_quotes: usize,
    verify: bool,
    /// `opts.repairs` (1 when absent): the budget of every repair.
    repairs: u32,
    fit: Option<Box<dyn Task>>,
    inner: Option<ModelTask>,
    /// The passages the model was shown (indexes into `passages`), ascending, and the plan that
    /// checks excerpts against their text.
    shown: Vec<usize>,
    plan: Option<Arc<Plan>>,
    req: Option<Req>,
    /// The model calls made so far for the answer, and the last reply's text.
    calls: u32,
    text: Option<Value>,
    said: Option<Said>,
    /// Whether the repair for excerpts was made.
    repaired: bool,
    /// An answer waiting for its verification: the answer, its cites and its excerpts.
    pending: Option<(Value, Vec<usize>, Vec<Value>)>,
}

/// Starts `think.answer_from`: its arguments checked before any call.
///
/// # Errors
///
/// `Invalid`: more than 64 passages, a passage with no text, `max_quotes` outside 1..=8, a
/// question that is not text, `opts.repairs` out of range.
pub(crate) fn start(c: Ctx, heap: &Heap) -> Result<Box<dyn Task>, RtError> {
    let labels = util::args_labels(&c.args);
    let bad = |m: &str| invalid(&c, m, labels);
    let passages: Vec<Value> = arg(&c, "passages")
        .and_then(|p| p.elements())
        .ok_or_else(|| bad("`think.answer_from` takes a list of passages"))?;
    if passages.len() > MAX_PASSAGES {
        return Err(bad(&format!(
            "`think.answer_from` takes at most {MAX_PASSAGES} passages, not {}",
            passages.len()
        )));
    }
    let mut texts = Vec::with_capacity(passages.len());
    for (i, p) in passages.iter().enumerate() {
        match p.field("text").filter(|t| t.as_text().is_some()) {
            Some(t) => texts.push(t),
            None => return Err(bad(&format!("passage {} has no text", i + 1))),
        }
    }
    let question = arg(&c, "question")
        .filter(|q| q.as_text().is_some())
        .ok_or_else(|| bad("`think.answer_from` takes a question"))?;
    let max_quotes = util::int_in(&c, "max_quotes", 3, 1, MAX_ASKED)?;
    let verify = arg(&c, "verify").and_then(|v| v.as_bool()).unwrap_or(false);
    let repairs = util::repairs(&c, 1)?;
    let tokens = arg(&c, "tokens").filter(|t| !t.is_none());
    Ok(Box::new(AnswerFrom {
        heap: heap.clone(),
        labels,
        st: St::Begin,
        passages: texts,
        question,
        tokens,
        max_quotes: usize::try_from(max_quotes).unwrap_or(3),
        verify,
        repairs,
        fit: None,
        inner: None,
        shown: Vec::new(),
        plan: None,
        req: None,
        calls: 0,
        text: None,
        said: None,
        repaired: false,
        pending: None,
        c,
    }))
}

impl AnswerFrom {
    fn fault(&self, f: crate::value::Fault) -> RtError {
        util::fault(&self.c, f, self.labels)
    }

    fn invalid(&self, m: &str) -> RtError {
        invalid(&self.c, m, self.labels)
    }

    // ---- the prompt and its fit ----

    /// The prompt the model is shown, as a value `model.fit` can trim: the instruction, the
    /// question, the passages, and the format as the last (required) section.
    fn build(&self) -> Result<Value, RtError> {
        let heap = &self.heap;
        let instruct =
            ratio_ir::prompts::of("think.answer_from").map_or("", |b| b.text("instruct"));
        let text = |s: &str| Value::new_text(heap, s.to_owned());
        let mut sections: Vec<Section> = Vec::with_capacity(self.passages.len() + 3);
        let mut push = |s: Result<Section, crate::value::Fault>| -> Result<(), RtError> {
            sections.push(s.map_err(|f| self.fault(f))?);
            Ok(())
        };
        push(Section::new(
            heap,
            SectionKind::Instruct,
            None,
            vec![text(instruct).map_err(|f| self.fault(f))?].into_boxed_slice(),
        ))?;
        push(
            Section::new(
                heap,
                SectionKind::Data,
                None,
                vec![
                    self.question.clone(),
                    text("question").map_err(|f| self.fault(f))?,
                ]
                .into_boxed_slice(),
            )
            .map(|s| s.with_priority(Some(QUESTION_PRIORITY))),
        )?;
        let n = self.passages.len();
        for (i, t) in self.passages.iter().enumerate() {
            let label = text(&format!("passage {}", i + 1)).map_err(|f| self.fault(f))?;
            push(
                Section::new(
                    heap,
                    SectionKind::Data,
                    None,
                    vec![t.clone(), label].into_boxed_slice(),
                )
                .map(|s| s.with_priority(Some(rank_priority(i, n)))),
            )?;
        }
        // The format counts toward the budget as the text it renders as; it is rendered for
        // real, as a `format` part, once the passages are chosen.
        let format = crate::prompt::render::format_text(ANSWER_SCHEMA);
        push(Section::new(
            heap,
            SectionKind::Instruct,
            None,
            vec![text(&format).map_err(|f| self.fault(f))?].into_boxed_slice(),
        ))?;
        Value::new_prompt(heap, sections, false).map_err(|f| self.fault(f))
    }

    fn begin(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.passages.is_empty() {
            return self.insufficient("no_passages", None);
        }
        let prompt = self.build()?;
        let Some(tokens) = self.tokens.clone() else {
            return self.chosen(cx, &prompt);
        };
        let fit_ctx = Ctx {
            builtin: Arc::from("model.fit"),
            args: vec![
                Some(prompt),
                Some(tokens),
                None,
                None,
                None,
                Some(Value::bool(true)),
            ],
            type_args: Vec::new(),
            ..self.c.clone()
        };
        self.fit = Some(super::fit::start(fit_ctx, &self.heap).map_err(|e| self.relabel(e))?);
        self.st = St::Fitting;
        self.drive_fit(cx, Resume::Start)
    }

    fn drive_fit(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let Some(fit) = self.fit.as_mut() else {
            return Err(self.invalid("a fit without its task"));
        };
        match fit.resume(cx, input)? {
            TaskStep::Done(v) => {
                self.fit = None;
                self.labels |= v.quick();
                let fitted = v.field("fitted").unwrap_or_default();
                self.chosen(cx, &fitted)
            }
            step => Ok(step),
        }
    }

    /// Reads the fitted prompt's data sections: the question if it was kept whole, and the
    /// passages as the model sees them (each with its index among the asked passages).
    fn scan(&self, sections: &[Section]) -> Result<Scanned, RtError> {
        let mut out = Scanned::default();
        for s in sections.iter().filter(|s| s.kind == SectionKind::Data) {
            let (Some(x), Some(label)) =
                (s.values.first(), s.values.get(1).and_then(Value::as_text))
            else {
                continue;
            };
            if label == "question" {
                // A question that was cut is no longer the question asked.
                if s.kept.is_none() {
                    out.question = Some(x.clone());
                }
                continue;
            }
            let Some(k) = label
                .strip_prefix("passage ")
                .and_then(|n| n.parse::<usize>().ok())
                .filter(|k| (1..=self.passages.len()).contains(k))
            else {
                continue;
            };
            let full = x.as_text().unwrap_or_default();
            let kept = match s.kept {
                Some(k) if k <= full.len() && full.is_char_boundary(k) => &full[..k],
                _ => full,
            };
            let value = Value::new_text(&self.heap, kept.to_owned())
                .map_err(|f| self.fault(f))?
                .with_labels(x.quick());
            out.hays.push(Hay {
                label: label.to_owned(),
                text: value,
            });
            out.shown.push((k - 1, x.clone()));
        }
        Ok(out)
    }

    /// The passages the model sees are known: checks the question, plans the check of excerpts
    /// and asks.
    fn chosen(&mut self, cx: &mut Cx<'_>, prompt: &Value) -> Result<TaskStep, RtError> {
        let Repr::Prompt(pd) = &prompt.repr else {
            return Err(self.invalid("a fitted prompt is not a prompt"));
        };
        let Scanned {
            question,
            shown,
            hays,
        } = self.scan(&pd.sections)?;
        let Some(question) = question else {
            return Err(self.invalid(
                "`tokens` is too small to hold the question: an answer without its question is \
                 no answer",
            ));
        };
        self.shown = shown.iter().map(|(i, _)| *i).collect();
        let plan = quote::plan_of(&self.c, hays)?;
        // The request: the instruction, the question and the passages as they were kept, the
        // format.
        let rendered = render_request(&self.c, &question, &shown)
            .map_err(|e| util::render_error(&self.c, e, self.labels))?;
        let req = Req::json(rendered, ANSWER_SCHEMA.to_owned(), Decode::Custom);
        self.plan = Some(plan);
        self.req = Some(req.clone());
        let job = AnswerJob {
            req: Some(req),
            repairs: self.repairs,
        };
        self.inner = Some(ModelTask::new(self.c.clone(), Box::new(job)));
        self.st = St::Answering;
        self.drive_answer(cx, Resume::Start)
    }

    // ---- the answer, its excerpts and the repair ----

    /// Drives the answer request, or the repair of it.
    fn drive_answer(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let Some(t) = self.inner.as_mut() else {
            return Err(self.invalid("a request without its task"));
        };
        let r = t.resume(cx, input);
        self.labels |= t.labels();
        match r? {
            TaskStep::Done(v) => {
                self.calls = t.next_attempt();
                self.text = t.last_text();
                self.inner = None;
                self.replied(cx, &v)
            }
            step => Ok(step),
        }
    }

    /// A reply is in.
    fn replied(&mut self, cx: &mut Cx<'_>, v: &Value) -> Result<TaskStep, RtError> {
        let said = Said::of(v);
        let Some(said) = said else {
            return Err(self.invalid("a malformed answer"));
        };
        if !said.answered {
            let missing = said.missing.clone();
            return self.insufficient("model_abstained", missing);
        }
        self.said = Some(said);
        self.check(cx)
    }

    /// Charges the check of the reply's excerpts, then calls the resolver.
    fn check(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        let (Some(plan), Some(said)) = (self.plan.as_ref(), self.said.as_ref()) else {
            return Err(self.invalid("excerpts without a plan"));
        };
        if said.quotes.is_empty() {
            let problems = vec!["/quotes: no excerpt was given".to_owned()];
            return self.none_found(cx, &problems);
        }
        let steps = plan
            .attempt_steps(&said.quotes)
            .saturating_add(quote::normalise_steps(plan.bytes));
        self.st = St::Charging;
        Ok(TaskStep::Charge(steps))
    }

    fn resolve(&mut self) -> Result<TaskStep, RtError> {
        let (Some(plan), Some(said)) = (self.plan.as_ref(), self.said.as_ref()) else {
            return Err(self.invalid("excerpts without a plan"));
        };
        let args = plan
            .call_args(&self.heap, &said.quotes)
            .map_err(|f| self.fault(f))?;
        let f = Value::builtin(plan.resolver);
        self.st = St::Resolving;
        Ok(TaskStep::Call(f, args))
    }

    /// The resolver's outcomes: a `Quote` for each excerpt found, else the code of why not.
    fn resolved(&mut self, cx: &mut Cx<'_>, outcomes: &Value) -> Result<TaskStep, RtError> {
        self.labels |= outcomes.quick();
        let (Some(plan), Some(said)) = (self.plan.clone(), self.said.as_ref()) else {
            return Err(self.invalid("excerpts without a plan"));
        };
        let list = outcomes
            .elements()
            .filter(|l| l.len() == said.quotes.len())
            .ok_or_else(|| self.invalid("a malformed quote check"))?;
        let mut hits: Vec<Value> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        for (i, (o, q)) in list.into_iter().zip(&said.quotes).enumerate() {
            match o.as_int().and_then(Miss::from_code) {
                Some(m) => problems.push(format!(
                    "/quotes/{i}: {}",
                    m.message(q.as_text().unwrap_or_default(), &plan.opts)
                )),
                None => hits.push(o),
            }
        }
        if hits.is_empty() {
            return self.none_found(cx, &problems);
        }
        self.found(cx, hits)
    }

    /// No excerpt was found: one repair when a call of the budget is left, else the answer is
    /// dropped.
    fn none_found(&mut self, cx: &mut Cx<'_>, problems: &[String]) -> Result<TaskStep, RtError> {
        let may = !self.repaired
            && self.plan.as_ref().is_some_and(|p| p.repair)
            && self.calls <= self.repairs;
        if !may {
            return self.insufficient("no_quote", None);
        }
        let (Some(req), Some(text)) = (self.req.clone(), self.text.clone()) else {
            return Err(self.invalid("a repair without its request"));
        };
        let instruction =
            ratio_ir::prompts::of("think.answer_from").map_or("", |b| b.text("repair"));
        let (rendered, work) =
            util::repair_with(&self.c.p, &req.rendered, &text, problems, instruction)
                .map_err(|e| util::render_error(&self.c, e, self.labels))?;
        let mut again = req;
        again.rendered = rendered;
        again.work = work;
        self.repaired = true;
        let job = AnswerJob {
            req: Some(again),
            // What is left of the budget once this call is counted.
            repairs: self.repairs.saturating_sub(self.calls),
        };
        let mut task = ModelTask::new(self.c.clone(), Box::new(job));
        task.set_attempt(self.calls);
        self.inner = Some(task);
        self.st = St::Repairing;
        self.drive_answer(cx, Resume::Start)
    }

    // ---- the answer ----

    /// At least one excerpt is verified: the cap, the cites, and the entailment pass.
    fn found(&mut self, cx: &mut Cx<'_>, mut hits: Vec<Value>) -> Result<TaskStep, RtError> {
        hits.truncate(self.max_quotes);
        let Some(said) = self.said.as_ref() else {
            return Err(self.invalid("an answer without its reply"));
        };
        if said.answer.trim().is_empty() {
            return self.insufficient("no_quote", None);
        }
        let mut cites: Vec<usize> = Vec::new();
        for q in &hits {
            for f in q
                .field("found")
                .and_then(|l| l.elements())
                .unwrap_or_default()
            {
                if let Some(i) = f
                    .as_int()
                    .and_then(|f| usize::try_from(f).ok())
                    .and_then(|f| self.shown.get(f).copied())
                {
                    cites.push(i);
                }
            }
        }
        cites.sort_unstable();
        cites.dedup();
        let answer = Value::new_text(&self.heap, said.answer.clone())
            .map_err(|f| self.fault(f))?
            .with_labels(self.labels);
        if !self.verify {
            return self.answered(&answer, &cites, hits);
        }
        // The verifier reads the excerpts alone, so it cannot lean on text the model did not
        // quote.
        let evidence: Vec<Value> = hits
            .iter()
            .map(|q| q.field("text").unwrap_or_default())
            .collect();
        let n = evidence.len();
        let list = Value::list(evidence)
            .map_err(|f| self.fault(f))?
            .with_labels(self.labels);
        let c = Ctx {
            builtin: Arc::from("think.verify"),
            args: vec![
                Some(answer.clone()),
                Some(list.clone()),
                arg(&self.c, "opts"),
            ],
            type_args: Vec::new(),
            ..self.c.clone()
        };
        let job = AnswerVerify::new(&c, &answer, &list, n)?;
        self.inner = Some(ModelTask::new(c, Box::new(job)));
        self.pending = Some((answer, cites, hits));
        self.st = St::Verifying;
        self.drive_verify(cx, Resume::Start)
    }

    fn drive_verify(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let Some(t) = self.inner.as_mut() else {
            return Err(self.invalid("a verification without its task"));
        };
        let r = t.resume(cx, input);
        self.labels |= t.labels();
        match r? {
            TaskStep::Done(v) => {
                self.inner = None;
                let Some((answer, cites, hits)) = self.pending.take() else {
                    return Err(self.invalid("a verification without its answer"));
                };
                if v.as_bool() == Some(true) {
                    self.answered(&answer, &cites, hits)
                } else {
                    self.insufficient("unverified", None)
                }
            }
            step => Ok(step),
        }
    }

    // ---- results ----

    fn shown_list(&self) -> Result<Value, RtError> {
        ints(&self.shown).map_err(|f| self.fault(f))
    }

    fn done(&mut self, v: Value) -> TaskStep {
        self.st = St::Over;
        TaskStep::Done(v.with_labels(self.labels))
    }

    fn insufficient(&mut self, why: &str, missing: Option<Value>) -> Result<TaskStep, RtError> {
        let why = unit(&self.c.p, "InsufficientWhy", why).map_err(|f| self.fault(f))?;
        let shown = self.shown_list()?;
        let v = with_payload(
            &self.c.p,
            &self.heap,
            "PassageAnswer",
            "Insufficient",
            // The payload's fields in name order.
            vec![missing.unwrap_or_else(Value::none), shown, why],
        )
        .map_err(|f| self.fault(f))?;
        Ok(self.done(v))
    }

    fn answered(
        &mut self,
        answer: &Value,
        cites: &[usize],
        quotes: Vec<Value>,
    ) -> Result<TaskStep, RtError> {
        let cites = ints(cites).map_err(|f| self.fault(f))?;
        let quotes = Value::list(quotes).map_err(|f| self.fault(f))?;
        let shown = self.shown_list()?;
        let v = with_payload(
            &self.c.p,
            &self.heap,
            "PassageAnswer",
            "Answered",
            vec![answer.clone(), cites, quotes, shown],
        )
        .map_err(|f| self.fault(f))?;
        Ok(self.done(v))
    }

    fn relabel(&self, mut e: RtError) -> RtError {
        e.value = e.value.with_labels(self.labels);
        e
    }
}

/// A list of integers.
fn ints(items: &[usize]) -> Result<Value, crate::value::Fault> {
    Value::list(
        items
            .iter()
            .map(|i| Value::int(i64::try_from(*i).unwrap_or(i64::MAX)))
            .collect(),
    )
}

impl Said {
    /// The decoded reply of [`AnswerJob::decode`].
    fn of(v: &Value) -> Option<Said> {
        let status = v.field("status")?;
        let answered = status.as_text()? == "answered";
        let answer = v
            .field("answer")
            .and_then(|a| a.as_text().map(str::to_owned))
            .unwrap_or_default();
        let quotes = v.field("quotes")?.elements()?;
        let missing = v.field("missing").filter(|m| !m.is_none());
        Some(Said {
            answered,
            answer,
            quotes,
            missing,
        })
    }
}

impl Task for AnswerFrom {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match (self.st, input) {
            (St::Begin, Resume::Start) => self.begin(cx),
            (St::Fitting, input) => self.drive_fit(cx, input),
            (St::Answering | St::Repairing, input) => self.drive_answer(cx, input),
            (St::Verifying, input) => self.drive_verify(cx, input),
            (St::Charging, Resume::Charged) => self.resolve(),
            (St::Resolving, Resume::Value(v)) => self.resolved(cx, &v),
            (_, Resume::Raised(e)) => Err(self.relabel(e)),
            _ => Err(self.invalid("`think.answer_from` resumed out of order")),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

// ---- the jobs of the requests ----

/// The answer request and its repair: the reply decoded against [`ANSWER_SCHEMA`].
#[derive(Debug)]
struct AnswerJob {
    req: Option<Req>,
    repairs: u32,
}

impl Job for AnswerJob {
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
        let labels = j.quick();
        let mut violations = unknown_fields(j)?;
        let get = |name: &str| {
            crate::json::get(j, &format!("/{name}"))
                .ok()
                .filter(|v| !v.is_none())
        };
        let text = |name: &str, violations: &mut Vec<String>| -> Option<String> {
            let v = get(name)?;
            let s = super::jobs::json_str(&v);
            if s.is_none() {
                violations.push(format!("/{name}: must be a string"));
            }
            s
        };
        let status = match get("status").and_then(|s| super::jobs::json_str(&s)) {
            Some(s) if s == "answered" || s == "insufficient" => s,
            _ => {
                violations.push("/status: must be \"answered\" or \"insufficient\"".to_owned());
                String::new()
            }
        };
        let answer = text("answer", &mut violations);
        let missing = text("missing", &mut violations);
        let quotes = get("quotes").and_then(|q| q.elements());
        let quotes = read_quotes(quotes.as_deref(), &mut violations);
        if !violations.is_empty() {
            return Err(violations);
        }
        let built = |f: crate::value::Fault| vec![format!("the reply could not be held: {f:?}")];
        let list = quotes
            .iter()
            .map(|q| {
                Ok(Value::new_text(cx.heap, q.clone())
                    .map_err(built)?
                    .with_labels(labels))
            })
            .collect::<Result<Vec<_>, Vec<String>>>()?;
        let optional = |s: Option<String>| -> Result<Value, Vec<String>> {
            match s {
                Some(s) => Ok(Value::new_text(cx.heap, s)
                    .map_err(built)?
                    .with_labels(labels)),
                None => Ok(Value::none()),
            }
        };
        rec(
            cx.heap,
            vec![
                ("status", Value::text(&status)),
                ("answer", optional(answer)?),
                (
                    "quotes",
                    Value::list(list).map_err(built)?.with_labels(labels),
                ),
                ("missing", optional(missing)?),
            ],
        )
        .map_err(built)
    }

    fn reply(&mut self, _: &mut Cx<'_>, _: &Ctx, r: Reply) -> Result<Next, RtError> {
        Ok(Next::Done(r.value))
    }
}

/// `think.verify` over the excerpts alone: its prompt, its citations checked, and a verdict of
/// "supported with at least one citation" as a `Bool`.
#[derive(Debug)]
struct AnswerVerify {
    req: Option<Req>,
    n: usize,
    repairs: u32,
}

impl AnswerVerify {
    fn new(c: &Ctx, claim: &Value, evidence: &Value, n: usize) -> Result<AnswerVerify, RtError> {
        let render = || -> Result<(crate::prompt::Rendered, u64), crate::prompt::RenderError> {
            let mut pr = Prompt::new(&c.p, "think.verify")?;
            pr.part("instruct", &[], Labels::NONE)?;
            pr.data("claim", claim)?;
            for (i, e) in evidence.elements().unwrap_or_default().iter().enumerate() {
                pr.data(&format!("evidence {}", i + 1), e)?;
            }
            pr.schema(VERIFY_SCHEMA)?;
            pr.finish()
        };
        let rendered =
            render().map_err(|e| util::render_error(c, e, util::args_labels(&c.args)))?;
        Ok(AnswerVerify {
            req: Some(Req::json(
                rendered,
                VERIFY_SCHEMA.to_owned(),
                Decode::Custom,
            )),
            n,
            repairs: util::repairs(c, 1)?.min(1),
        })
    }
}

impl Job for AnswerVerify {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let mut violations: Vec<String> = Vec::new();
        let get = |name: &str| {
            crate::json::get(j, &format!("/{name}"))
                .ok()
                .filter(|v| !v.is_none())
        };
        let status = get("status").and_then(|s| super::jobs::json_str(&s));
        if !matches!(status.as_deref(), Some("supported" | "refuted" | "unknown")) {
            violations.push("/status: must be supported, refuted or unknown".to_owned());
        }
        if get("reasons")
            .and_then(|r| super::jobs::json_str(&r))
            .is_none()
        {
            violations.push("/reasons: must be a string".to_owned());
        }
        let mut cited = 0usize;
        match get("citations").and_then(|c| c.elements()) {
            None => violations.push("/citations: must be a list of integers".to_owned()),
            Some(items) => {
                cited = items.len();
                let ok = |x: &Value| {
                    super::jobs::json_int(x)
                        .is_some_and(|i| i >= 1 && usize::try_from(i).is_ok_and(|i| i <= self.n))
                };
                if !items.iter().all(ok) {
                    violations.push(format!(
                        "/citations: each must be the number of a piece of evidence, from 1 to {}",
                        self.n
                    ));
                }
            }
        }
        if !violations.is_empty() {
            return Err(violations);
        }
        // A `supported` that cites nothing is `unknown` (chapter 06, `think.verify`).
        Ok(Value::bool(status.as_deref() == Some("supported") && cited > 0).with_labels(j.quick()))
    }

    fn reply(&mut self, _: &mut Cx<'_>, _: &Ctx, r: Reply) -> Result<Next, RtError> {
        Ok(Next::Done(r.value))
    }
}

/// The violations of an answer's field names, or the one violation of a reply that is no
/// object.
fn unknown_fields(j: &Value) -> Result<Vec<String>, Vec<String>> {
    let Repr::Json(d) = &j.repr else {
        return Err(vec!["/: must be an object".to_owned()]);
    };
    let crate::value::Json::Object(pairs) = &d.node else {
        return Err(vec!["/: must be an object".to_owned()]);
    };
    Ok(pairs
        .iter()
        .map(|(k, _)| k.as_text().unwrap_or_default())
        .filter(|key| !["status", "answer", "quotes", "missing"].contains(key))
        .map(|key| format!("/{key}: not a field of the answer"))
        .collect())
}

/// The excerpts of an answer's `quotes` field, noting in `violations` what is wrong with them.
fn read_quotes(items: Option<&[Value]>, violations: &mut Vec<String>) -> Vec<String> {
    let Some(items) = items else {
        violations.push("/quotes: must be a list of strings".to_owned());
        return Vec::new();
    };
    if items.len() > usize::try_from(MAX_ASKED).unwrap_or(8) {
        violations.push(format!("/quotes: at most {MAX_ASKED} excerpts"));
    }
    let mut quotes = Vec::new();
    for (i, q) in items.iter().enumerate() {
        match super::jobs::json_str(q) {
            Some(s) => quotes.push(s),
            None => violations.push(format!("/quotes/{i}: must be a string")),
        }
    }
    quotes
}

/// What a fitted prompt shows: the question if kept whole, the passages with their indices,
/// and the excerpts to check against.
#[derive(Default)]
struct Scanned {
    question: Option<Value>,
    shown: Vec<(usize, Value)>,
    hays: Vec<Hay>,
}

/// The answer request: the instruction, the question, the passages as kept, the format.
fn render_request(
    c: &Ctx,
    question: &Value,
    shown: &[(usize, Value)],
) -> Result<(crate::prompt::Rendered, u64), crate::prompt::RenderError> {
    let mut pr = Prompt::new(&c.p, "think.answer_from")?;
    pr.part("instruct", &[], Labels::NONE)?;
    pr.data("question", question)?;
    for (i, v) in shown {
        pr.data(&format!("passage {}", i + 1), v)?;
    }
    pr.schema(ANSWER_SCHEMA)?;
    pr.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn priorities_fall_from_eight_to_two() {
        assert_eq!(rank_priority(0, 1), 8);
        assert_eq!(rank_priority(0, 2), 8);
        assert_eq!(rank_priority(1, 2), 2);
        assert_eq!(rank_priority(63, 64), 2);
        assert_eq!(rank_priority(0, 64), 8);
        // Six steps across seven passages: one priority each.
        let p: Vec<u8> = (0..7).map(|i| rank_priority(i, 7)).collect();
        assert_eq!(p, [8, 7, 6, 5, 4, 3, 2]);
    }

    #[test]
    fn the_schemas_are_json() {
        for s in [ANSWER_SCHEMA, VERIFY_SCHEMA] {
            let h = Heap::unmetered();
            assert!(crate::json::parse(&h, s, Labels::NONE).is_ok(), "{s}");
        }
    }
}
