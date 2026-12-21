//! `model.fit` (chapter 06, `model`; chapter 05, "Fitting a prompt"): a prompt fitted into a
//! token budget by a fixed rule, as a task.
//!
//! [`crate::prompt::fit`] holds the rule (units, priorities, removal order, truncation, the
//! prompt that is left); this task asks the host for the counts it needs and decides with them.
//!
//! 1. **Charge.** Rendering every unit once (the prompt's weight, and `1 + ⌈u / 64⌉` for
//!    ordering `u` units) is paid before anything else; a later re-rendering (a cut, a final
//!    check) is paid before it is counted.
//! 2. **Counts.** With `count: exact` each count is an effect at the call's own site, the host's
//!    typed count (a `count` entry on the tape, answered from it in replay): first the
//!    remainder's rendering, then each unit's text. With `count: estimate` no host is asked:
//!    `⌈bytes / 4⌉`, `method: estimated`.
//! 3. **Decision.** Units go in removal order until the counts fit. With `truncate` a text
//!    `data` section is cut when the excess is smaller than it (at most two recounts, then it is
//!    dropped). With `summarize`, the dropped `context` turns are summarised by one model call
//!    and the summary kept when it fits.
//! 4. **Final check.** The fitted prompt is counted once; when it is still over, the next unit
//!    in removal order goes and it is counted again, at most eight times.
//! 5. **The decision on the tape.** The units, the budget, what was trimmed and the final count
//!    are one `fit` event ([`TaskStep::Fit`]), which a replay compares with what it recomputed.
//!
//! **Labels.** The result carries the labels of the arguments and of the whole prompt, kept
//! units and dropped alike (which were dropped depended on their sizes), and of every count.

use std::sync::Arc;

use super::ask::{Ctx, ModelTask};
use super::util::{self, arg, invalid, rec};
use super::{CallKind, Effect, ModelSpec};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::heap::Heap;
use crate::host::{CountMethod, TokenCount};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::steps_for;
use crate::prompt::Rendered;
use crate::prompt::fit::{How, Plan};
use crate::prompt::framing;
use crate::prompt::render::Renderer;
use crate::tape::FitRec;
use crate::value::{Fault, Repr, Value};

/// The most words `summarize.max_words` may ask for.
pub const MAX_SUMMARY_WORDS: i64 = 10_000;

/// The most units the final check may remove one by one.
const FINAL_REMOVALS: u8 = 8;

/// `summarize`'s options.
#[derive(Debug)]
struct Sum {
    model: Option<Value>,
    max_words: i64,
    keep: usize,
}

/// A trim, in removal order.
#[derive(Debug)]
struct Trim {
    unit: usize,
    how: How,
    tokens: u64,
}

/// The kept summary of dropped turns.
#[derive(Debug)]
struct Summary {
    msg: Value,
}

/// What a step yields.
enum Out {
    Step(TaskStep),
    Again(Ev),
}

/// What a step is given.
enum Ev {
    Start,
    Charged,
    /// An action state's turn (after its charge).
    Go,
    Value(Value),
    Count(TokenCount),
}

/// What the task counts.
enum Want {
    Text(String, Labels),
    Rendered(Arc<Rendered>, Value),
}

#[derive(Debug)]
enum St {
    Begin,
    /// A charge is paid, then this state.
    Paying(Box<St>),
    CountRemainder,
    AwaitRemainder,
    AwaitUnit(usize),
    /// A cut's re-rendering, then its count.
    DoCut {
        unit: usize,
        tries: u8,
        raw: String,
        omitted: usize,
        text: String,
    },
    AwaitCut {
        unit: usize,
        tries: u8,
        raw: String,
        omitted: usize,
        text: String,
    },
    Summarising,
    AwaitSummary(Value),
    DoWhole,
    AskWhole(Arc<Rendered>),
    AwaitWhole,
    AwaitRecord,
    Over,
}

/// See the module documentation.
#[derive(Debug)]
pub(crate) struct Fit {
    c: Ctx,
    heap: Heap,
    p: Value,
    budget: u64,
    model: Option<Value>,
    exact: bool,
    sum: Option<Sum>,
    truncate: bool,
    plan: Plan,
    labels: Labels,
    method: CountMethod,
    st: St,
    inner: Option<ModelTask>,
    trims: Vec<Trim>,
    summary: Option<Summary>,
    candidate: Option<Value>,
    final_tokens: u64,
    extra: u8,
}

/// The `model` argument: none, or a value naming a model.
fn fit_model(c: &Ctx) -> Result<Option<Value>, RtError> {
    let model = arg(c, "model").filter(|m| !m.is_none());
    match &model {
        Some(m) if crate::host::bridge::model_name(m).is_none() => Err(invalid(
            c,
            "`model.fit`'s `model` must name a model (a name or `ModelRef.Named`)",
            m.quick(),
        )),
        _ => Ok(model),
    }
}

/// Whether `count` is `exact` (the default) rather than `estimate`.
fn counts_exactly(c: &Ctx) -> Result<bool, RtError> {
    match arg(c, "count").filter(|m| !m.is_none()) {
        None => Ok(true),
        Some(m) => match util::variant_of(&c.p, &m).map(|(_, n, _)| n).as_deref() {
            Some("exact") => Ok(true),
            Some("estimate") => Ok(false),
            _ => Err(invalid(c, "`count` is `exact` or `estimate`", m.quick())),
        },
    }
}

/// Starts `model.fit`: its arguments checked, and the prompt split into units, before any count.
///
/// # Errors
///
/// `Invalid`: `tokens` negative, `model` naming no model, a `count` that is neither `exact` nor
/// `estimate`, `summarize` with `max_words` outside 1..=10,000 or `keep_turns` outside 0..=512,
/// more than 512 units, an image under `estimate`; `Unsupported`: an `image` section, a `context`
/// section that is a conversation handle.
pub(crate) fn start(c: Ctx, heap: &Heap) -> Result<Box<dyn Task>, RtError> {
    let labels = util::args_labels(&c.args);
    let p = arg(&c, "p").ok_or_else(|| invalid(&c, "`model.fit` without its prompt", labels))?;
    if !matches!(p.repr, Repr::Prompt(_)) {
        return Err(invalid(&c, "`model.fit` takes a prompt", labels));
    }
    let budget = match arg(&c, "tokens").and_then(|t| t.as_int()) {
        Some(t) if t >= 0 => u64::try_from(t).unwrap_or(0),
        _ => {
            return Err(invalid(
                &c,
                "`model.fit`'s `tokens` must not be negative",
                labels,
            ));
        }
    };
    let model = fit_model(&c)?;
    let exact = counts_exactly(&c)?;
    let sum = match arg(&c, "summarize").filter(|s| !s.is_none()) {
        None => None,
        Some(s) => Some(summarize_of(&c, &s)?),
    };
    let truncate = arg(&c, "truncate")
        .and_then(|t| t.as_bool())
        .unwrap_or(false);
    let plan = Plan::new(&c.p, &p, sum.as_ref().map(|s| s.keep), !exact)
        .map_err(|e| util::render_error(&c, e, labels | p.quick()))?;
    Ok(Box::new(Fit {
        heap: heap.clone(),
        labels: labels | p.quick(),
        p,
        budget,
        model,
        exact,
        sum,
        truncate,
        plan,
        method: if exact {
            CountMethod::Exact
        } else {
            CountMethod::Estimated
        },
        st: St::Begin,
        inner: None,
        trims: Vec::new(),
        summary: None,
        candidate: None,
        final_tokens: 0,
        extra: 0,
        c,
    }))
}

/// `summarize`'s fields, checked.
fn summarize_of(c: &Ctx, s: &Value) -> Result<Sum, RtError> {
    let get = |n: &str| s.field(n).filter(|x| !x.is_none());
    let max_words = match get("max_words") {
        None => 150,
        Some(w) => match w.as_int() {
            Some(n) if (1..=MAX_SUMMARY_WORDS).contains(&n) => n,
            _ => {
                return Err(invalid(
                    c,
                    &format!("`summarize.max_words` must be from 1 to {MAX_SUMMARY_WORDS}"),
                    w.quick(),
                ));
            }
        },
    };
    let keep = match get("keep_turns") {
        None => 2,
        Some(k) => match k.as_int() {
            Some(n) if (0..=512).contains(&n) => usize::try_from(n).unwrap_or(0),
            _ => {
                return Err(invalid(
                    c,
                    "`summarize.keep_turns` must be from 0 to 512",
                    k.quick(),
                ));
            }
        },
    };
    let model = get("model");
    if let Some(m) = &model
        && crate::host::bridge::model_name(m).is_none()
    {
        return Err(invalid(
            c,
            "`summarize.model` must name a model (a name or `ModelRef.Named`)",
            m.quick(),
        ));
    }
    Ok(Sum {
        model,
        max_words,
        keep,
    })
}

/// How weak a counting method is (the result reports the weakest used).
fn rank(m: CountMethod) -> u8 {
    match m {
        CountMethod::Exact => 0,
        CountMethod::Calibrated => 1,
        CountMethod::Estimated => 2,
    }
}

impl Fit {
    fn fault(&self, f: Fault) -> RtError {
        util::fault(&self.c, f, self.labels)
    }

    fn raise(&self, mut e: RtError) -> RtError {
        e.value = e.value.with_labels(self.labels);
        e
    }

    fn invalid(&self, msg: &str) -> RtError {
        invalid(&self.c, msg, self.labels)
    }

    /// Pays `work`, then `next` runs.
    fn paying(&mut self, work: u64, next: St) -> Out {
        if work == 0 {
            self.st = next;
            return Out::Again(Ev::Go);
        }
        self.st = St::Paying(Box::new(next));
        Out::Step(TaskStep::Charge(steps_for(work)))
    }

    /// A count of `what`, awaited in `next`: an effect, or at once under `estimate`.
    fn want(&mut self, cx: &mut Cx<'_>, what: Want, next: St) -> Result<Out, RtError> {
        self.st = next;
        if !self.exact {
            let bytes = match &what {
                Want::Text(t, _) => t.len(),
                Want::Rendered(r, _) => r.len(),
            };
            return Ok(Out::Again(Ev::Count(TokenCount {
                tokens: (bytes as u64).div_ceil(4),
                method: CountMethod::Estimated,
            })));
        }
        let mut spec = ModelSpec::control(CallKind::Generate);
        let x = match what {
            Want::Text(t, labels) => Value::new_text(cx.heap, t)
                .map_err(|f| self.fault(f))?
                .with_labels(labels),
            Want::Rendered(r, x) => {
                let charge = cx
                    .heap
                    .alloc(r.len() as u64)
                    .map_err(|_| self.fault(Fault::Heap))?;
                spec.rendered = r;
                spec.charge = Some(charge);
                x
            }
        };
        Ok(Out::Step(TaskStep::Model(Box::new(Effect {
            builtin: Arc::from("model.count_tokens"),
            args: vec![Some(x), self.model.clone()],
            site: self.c.site,
            spec: Arc::new(spec),
        }))))
    }

    /// A count answered, as a [`TokenCount`] (its labels and method noted).
    fn counted(&mut self, ev: Ev) -> Result<TokenCount, RtError> {
        match ev {
            Ev::Count(c) => Ok(c),
            Ev::Value(v) => {
                self.labels |= v.quick();
                let Some(c) = crate::host::bridge::value_count(&v) else {
                    return Err(self.invalid("the host's count is not `{ method, tokens }`"));
                };
                if rank(c.method) > rank(self.method) {
                    self.method = c.method;
                }
                Ok(c)
            }
            _ => Err(self.invalid("`model.fit` resumed out of order")),
        }
    }

    fn step(&mut self, cx: &mut Cx<'_>, ev: Ev) -> Result<Out, RtError> {
        let st = std::mem::replace(&mut self.st, St::Over);
        match (st, ev) {
            (St::Begin, Ev::Start) => {
                let work = self
                    .plan
                    .work
                    .saturating_add(self.p.weight())
                    .saturating_add(1 + (self.plan.units.len() as u64).div_ceil(64));
                Ok(self.paying(work, St::CountRemainder))
            }
            (St::Paying(next), Ev::Charged) => {
                self.st = *next;
                Ok(Out::Again(Ev::Go))
            }
            (St::CountRemainder, Ev::Go) => {
                let r = Arc::new(self.plan.remainder.clone());
                self.want(cx, Want::Rendered(r, self.p.clone()), St::AwaitRemainder)
            }
            (St::AwaitRemainder, ev) => self.remainder_counted(cx, ev),
            (St::AwaitUnit(i), ev) => {
                let c = self.counted(ev)?;
                let u = &mut self.plan.units[i];
                u.tokens = c.tokens;
                u.tokens0 = c.tokens;
                self.count_unit(cx, i + 1)
            }
            (
                St::DoCut {
                    unit,
                    tries,
                    raw,
                    omitted,
                    text,
                },
                Ev::Go,
            ) => self.count_cut(cx, (unit, tries), (raw, omitted, text)),
            (
                St::AwaitCut {
                    unit,
                    tries,
                    raw,
                    omitted,
                    text,
                },
                ev,
            ) => self.cut_counted(cx, ev, (unit, tries), (raw, omitted, text)),
            (St::Summarising, ev) => self.summarising(cx, ev),
            (St::AwaitSummary(msg), ev) => self.summary_counted(ev, msg),
            (St::DoWhole, Ev::Go) => self.whole(),
            (St::AskWhole(r), Ev::Go) => {
                let x = self.candidate.clone().unwrap_or_default();
                self.want(cx, Want::Rendered(r, x), St::AwaitWhole)
            }
            (St::AwaitWhole, ev) => self.whole_counted(ev),
            (St::AwaitRecord, Ev::Charged) => self.finish().map(Out::Step),
            _ => Err(self.invalid("`model.fit` resumed out of order")),
        }
    }

    /// A cut unit's text is rendered: asks for its count.
    fn count_cut(
        &mut self,
        cx: &mut Cx<'_>,
        (unit, tries): (usize, u8),
        (raw, omitted, text): (String, usize, String),
    ) -> Result<Out, RtError> {
        let labels = self.plan.units[unit].labels;
        self.want(
            cx,
            Want::Text(text.clone(), labels),
            St::AwaitCut {
                unit,
                tries,
                raw,
                omitted,
                text,
            },
        )
    }

    /// The required sections are counted: they must fit alone, then the units are counted.
    fn remainder_counted(&mut self, cx: &mut Cx<'_>, ev: Ev) -> Result<Out, RtError> {
        let c = self.counted(ev)?;
        self.plan.remainder_tokens = c.tokens;
        if c.tokens > self.budget {
            return Err(self.invalid(&format!(
                "the required sections alone count {} tokens, over `tokens` ({}): `system`, `instruct`, `task`, `format`, `steps` and `note` sections are never trimmed",
                c.tokens, self.budget
            )));
        }
        self.count_unit(cx, 0)
    }

    /// A cut unit is counted: kept if the prompt fits now, cut again, or removed.
    fn cut_counted(
        &mut self,
        cx: &mut Cx<'_>,
        ev: Ev,
        (unit, tries): (usize, u8),
        (raw, omitted, text): (String, usize, String),
    ) -> Result<Out, RtError> {
        let c = self.counted(ev)?;
        self.plan.set_cut(unit, raw, omitted, text, c.tokens);
        let total = self.plan.total(0);
        if total <= self.budget {
            let saved = self.plan.units[unit].tokens0.saturating_sub(c.tokens);
            self.trims.push(Trim {
                unit,
                how: How::Truncated,
                tokens: saved,
            });
            self.plan.advance();
            return self.decide(cx);
        }
        let over = total - self.budget;
        if tries < 2
            && self.plan.may_cut(unit, over)
            && let Some((raw, omitted)) = self.plan.cut(unit, over)
        {
            return self.cut(unit, tries + 1, raw, omitted);
        }
        self.remove(unit);
        self.decide(cx)
    }

    /// The summary is counted: kept if it fits with the trimmed prompt.
    fn summary_counted(&mut self, ev: Ev, msg: Value) -> Result<Out, RtError> {
        let c = self.counted(ev)?;
        let total = self.plan.total(0);
        if total.saturating_add(c.tokens) <= self.budget {
            self.summary = Some(Summary { msg });
            for t in &mut self.trims {
                if t.how == How::Dropped && self.plan.units[t.unit].kind() == "context" {
                    t.how = How::Summarised;
                }
            }
        }
        Ok(self.paying(0, St::DoWhole))
    }

    /// The whole prompt is counted: recorded if it fits, else one more unit goes.
    fn whole_counted(&mut self, ev: Ev) -> Result<Out, RtError> {
        let c = self.counted(ev)?;
        if c.tokens <= self.budget {
            self.final_tokens = c.tokens;
            return Ok(self.record());
        }
        if self.extra >= FINAL_REMOVALS {
            return Err(self.invalid(&format!(
                "the fitted prompt still counts {} tokens, over `tokens` ({}), after {FINAL_REMOVALS} more removals",
                c.tokens, self.budget
            )));
        }
        let Some(u) = self.plan.peek() else {
            return Err(self.over_error(c.tokens));
        };
        self.extra += 1;
        self.remove(u);
        Ok(self.paying(0, St::DoWhole))
    }

    /// Counts unit `i`, or decides once every unit is counted.
    fn count_unit(&mut self, cx: &mut Cx<'_>, i: usize) -> Result<Out, RtError> {
        let Some(u) = self.plan.units.get(i) else {
            return self.decide(cx);
        };
        let (text, labels) = (u.text.clone(), u.labels);
        self.want(cx, Want::Text(text, labels), St::AwaitUnit(i))
    }

    fn over_error(&self, total: u64) -> RtError {
        self.invalid(&format!(
            "the prompt counts {total} tokens with every unit that may be removed gone, over \
             `tokens` ({})",
            self.budget
        ))
    }

    /// Drops unit `u` (the one at the cursor).
    fn remove(&mut self, u: usize) {
        let tokens = self.plan.units[u].tokens0;
        self.plan.drop_unit(u);
        self.plan.advance();
        self.trims.push(Trim {
            unit: u,
            how: How::Dropped,
            tokens,
        });
    }

    /// Removes units in order until the counts fit.
    fn decide(&mut self, cx: &mut Cx<'_>) -> Result<Out, RtError> {
        loop {
            let total = self.plan.total(0);
            if total <= self.budget {
                break;
            }
            let Some(u) = self.plan.peek() else {
                return Err(self.over_error(total));
            };
            let over = total - self.budget;
            if self.truncate
                && self.plan.may_cut(u, over)
                && let Some((raw, omitted)) = self.plan.cut(u, over)
            {
                return self.cut(u, 1, raw, omitted);
            }
            self.remove(u);
        }
        self.summarise(cx)
    }

    /// Renders the cut of `unit` (paid for), then counts it.
    fn cut(&mut self, unit: usize, tries: u8, raw: String, omitted: usize) -> Result<Out, RtError> {
        let (text, work) = self
            .plan
            .render_cut(&self.c.p, unit, &raw)
            .map_err(|e| util::render_error(&self.c, e, self.labels))?;
        Ok(self.paying(
            work,
            St::DoCut {
                unit,
                tries,
                raw,
                omitted,
                text,
            },
        ))
    }

    /// The summary of the dropped turns, when `summarize` is given and any were dropped.
    fn summarise(&mut self, cx: &mut Cx<'_>) -> Result<Out, RtError> {
        let dropped = self.plan.dropped_turns();
        let Some(sum) = &self.sum else {
            return Ok(self.paying(0, St::DoWhole));
        };
        if dropped.is_empty() {
            return Ok(self.paying(0, St::DoWhole));
        }
        let (max_words, model) = (sum.max_words, sum.model.clone().or(self.model.clone()));
        let mut turns: Vec<(String, Value)> = Vec::new();
        let mut labels = Labels::NONE;
        for (n, u) in dropped.iter().enumerate() {
            let (text, l) = self.turn_text(*u);
            labels |= l;
            let v = Value::new_text(cx.heap, text)
                .map_err(|f| self.fault(f))?
                .with_labels(l);
            turns.push((format!("turn {}", n + 1), v));
        }
        let opts = match model {
            Some(m) => Some(rec(cx.heap, vec![("model", m)]).map_err(|f| self.fault(f))?),
            None => None,
        };
        let c = Ctx {
            builtin: Arc::from("model.summarize"),
            args: vec![
                Some(Value::unit().with_labels(labels)),
                Some(Value::int(max_words)),
                None,
                opts,
            ],
            type_args: Vec::new(),
            ..self.c.clone()
        };
        let job = super::jobs::fit_summary_job(&c, &turns, max_words).map_err(|e| self.raise(e))?;
        self.labels |= labels;
        self.inner = Some(ModelTask::new(c, job));
        self.st = St::Summarising;
        self.summarising(cx, Ev::Start)
    }

    /// The text of the messages of dropped turn `u` (`role: text`, a line each), and its labels.
    fn turn_text(&self, u: usize) -> (String, Labels) {
        let unit = &self.plan.units[u];
        let crate::prompt::fit::Body::Turn { first, end } = &unit.body else {
            return (String::new(), Labels::NONE);
        };
        let Repr::Prompt(pd) = &self.p.repr else {
            return (String::new(), Labels::NONE);
        };
        let items = pd.sections[unit.section]
            .values
            .first()
            .and_then(Value::elements)
            .unwrap_or_default();
        let mut out = String::new();
        let mut labels = unit.labels;
        for m in &items[*first..*end] {
            let role = m
                .field("role")
                .and_then(|r| crate::prompt::render::variant_name(&self.c.p, &r))
                .unwrap_or_else(|| "user".to_owned());
            let text = m
                .field("text")
                .and_then(|t| t.as_text().map(str::to_owned))
                .unwrap_or_default();
            labels |= m.quick();
            out.push_str(&role);
            out.push_str(": ");
            out.push_str(&text);
            out.push('\n');
        }
        (out, labels)
    }

    /// Drives the summary call.
    fn summarising(&mut self, cx: &mut Cx<'_>, ev: Ev) -> Result<Out, RtError> {
        let input = match ev {
            Ev::Start => Resume::Start,
            Ev::Charged => Resume::Charged,
            Ev::Value(v) => Resume::Value(v),
            _ => return Err(self.invalid("`model.fit` resumed out of order")),
        };
        let Some(inner) = self.inner.as_mut() else {
            return Err(self.invalid("a summary without its call"));
        };
        let r = inner.resume(cx, input);
        self.labels |= inner.labels();
        match r {
            Err(e) => Err(self.raise(e)),
            Ok(TaskStep::Done(text)) => {
                self.inner = None;
                self.summarised(cx, &text)
            }
            Ok(step) => {
                self.st = St::Summarising;
                Ok(Out::Step(step))
            }
        }
    }

    /// The summary arrived: a prior user turn holding it framed as data, counted.
    fn summarised(&mut self, cx: &mut Cx<'_>, text: &Value) -> Result<Out, RtError> {
        let label = ratio_ir::prompts::of("model.fit").map_or("", |b| b.text("label"));
        let framed = framing::frame_data(label, text.as_text().unwrap_or_default());
        let labels = text.quick();
        self.labels |= labels;
        let role = util::unit(&self.c.p, "Role", "user").map_err(|f| self.fault(f))?;
        let empty = Value::list(Vec::new()).map_err(|f| self.fault(f))?;
        let body = Value::new_text(cx.heap, framed.clone())
            .map_err(|f| self.fault(f))?
            .with_labels(labels);
        let msg = rec(
            cx.heap,
            vec![
                ("role", role),
                ("text", body),
                ("images", empty.clone()),
                ("tool_calls", empty),
                ("tool_call_id", Value::none()),
            ],
        )
        .map_err(|f| self.fault(f))?;
        self.want(cx, Want::Text(framed, labels), St::AwaitSummary(msg))
    }

    /// The prompt as it is now, rendered (paid for) to be counted.
    fn whole(&mut self) -> Result<Out, RtError> {
        let sections = self
            .plan
            .build(&self.heap, &self.p, self.summary.as_ref().map(|s| &s.msg))
            .map_err(|f| self.fault(f))?;
        let cand = Value::new_prompt(&self.heap, sections)
            .map_err(|f| self.fault(f))?
            .with_labels(self.labels);
        let mut r = Renderer::new(&self.c.p);
        r.prompt(&cand)
            .map_err(|e| util::render_error(&self.c, e, self.labels))?;
        let work = r.work;
        self.candidate = Some(cand);
        Ok(self.paying(work, St::AskWhole(Arc::new(r.out))))
    }

    /// The decision, for the tape.
    fn record(&mut self) -> Out {
        let mut trims: Vec<(u32, String)> = self
            .trims
            .iter()
            .map(|t| {
                (
                    u32::try_from(t.unit).unwrap_or(u32::MAX),
                    t.how.name().to_owned(),
                )
            })
            .collect();
        trims.sort_by_key(|t| t.0);
        self.st = St::AwaitRecord;
        Out::Step(TaskStep::Fit(Box::new(crate::builtins::FitStep {
            site: self.c.site,
            rec: FitRec {
                units: u32::try_from(self.plan.units.len()).unwrap_or(u32::MAX),
                budget: self.budget,
                trims,
                tokens: self.final_tokens,
            },
        })))
    }

    /// `Fitted`.
    fn finish(&mut self) -> Result<TaskStep, RtError> {
        let heap = &self.heap;
        let mut items = Vec::with_capacity(self.trims.len());
        for t in &self.trims {
            let u = &self.plan.units[t.unit];
            let label = match &u.body {
                crate::prompt::fit::Body::Data { label, .. } => {
                    Value::new_text(heap, label.clone()).map_err(|f| self.fault(f))?
                }
                _ => Value::none(),
            };
            let how = util::unit(&self.c.p, "TrimHow", t.how.name()).map_err(|f| self.fault(f))?;
            let kind = Value::new_text(heap, u.kind().to_owned()).map_err(|f| self.fault(f))?;
            items.push(
                rec(
                    heap,
                    vec![
                        ("kind", kind),
                        ("label", label),
                        (
                            "index",
                            Value::int(i64::try_from(t.unit).unwrap_or(i64::MAX)),
                        ),
                        (
                            "tokens",
                            Value::int(i64::try_from(t.tokens).unwrap_or(i64::MAX)),
                        ),
                        ("how", how),
                    ],
                )
                .map_err(|f| self.fault(f))?,
            );
        }
        let trims =
            Value::new_list(crate::plist::List::from_vec(heap, items).map_err(|f| self.fault(f))?);
        let method =
            util::unit(&self.c.p, "CountMethod", self.method.name()).map_err(|f| self.fault(f))?;
        let l = self.labels
            | self
                .summary
                .as_ref()
                .map_or(Labels::NONE, |s| s.msg.quick());
        let v = rec(
            heap,
            vec![
                ("fitted", self.candidate.take().unwrap_or_default()),
                (
                    "tokens",
                    Value::int(i64::try_from(self.final_tokens).unwrap_or(i64::MAX)),
                ),
                ("method", method),
                ("trims", trims),
            ],
        )
        .map_err(|f| self.fault(f))?;
        self.st = St::Over;
        Ok(TaskStep::Done(v.with_labels(l)))
    }
}

impl Task for Fit {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let mut ev = match input {
            Resume::Start => Ev::Start,
            Resume::Charged => Ev::Charged,
            Resume::Value(v) => Ev::Value(v),
            Resume::Raised(e) => return Err(self.raise(e)),`r`n            Resume::RefinementBegan(_) => {`r`n                return Err(self.invalid("a refinement begin resumed an unrelated task"));`r`n            }
        };
        loop {
            match self.step(cx, ev)? {
                Out::Step(s) => return Ok(s),
                Out::Again(e) => ev = e,
            }
        }
    }

    fn catches(&self) -> bool {
        true
    }
}
