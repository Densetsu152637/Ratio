//! Functions the interpreter makes itself, for the constructs the `model` and `think`
//! built-ins start: a bound call (a debate side with its turn), one model call of a template
//! (`model.generate_n`'s samples), and the `par_fold` steps of early stopping.

use std::sync::Arc;

use super::ask::{Ctx, Job, ModelTask, Next, Reply, Req};
use super::util::{self, rec, result_of, with_payload};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{NativeData, Value};

/// A model call's template: the call and its request.
#[derive(Debug)]
pub(crate) struct AskTemplate {
    pub ctx: Ctx,
    pub req: Req,
}

#[derive(Clone, Debug)]
pub(crate) enum NativeKind {
    /// Calls the first captured value with the rest.
    Bind,
    /// The `i`th model call of a template.
    Ask(Arc<AskTemplate>, u32),
    /// `think.self_consistency`'s step with `early_stop`: captures `key`; stops once a key
    /// holds a strict majority of `n`.
    VoteStep { n: u32 },
    /// `think.best_of`'s step with `early_stop`: captures `score`; stops at `good_enough`.
    BestStep { good: f64 },
}

/// The task a call of a native function runs as.
pub(crate) fn native_task(n: &Arc<NativeData>, args: Vec<Value>) -> Box<dyn Task> {
    match &n.kind {
        NativeKind::Bind => Box::new(BindTask {
            f: n.captured.first().cloned().unwrap_or_default(),
            args: n.captured.iter().skip(1).cloned().collect(),
            started: false,
        }),
        NativeKind::Ask(t, i) => {
            let mut task = ModelTask::new(
                t.ctx.clone(),
                Box::new(OneAsk {
                    req: Some(t.req.clone()),
                }),
            );
            task.set_attempt(*i);
            Box::new(task)
        }
        NativeKind::VoteStep { n: total } => Box::new(StepTask {
            f: n.captured.first().cloned().unwrap_or_default(),
            args,
            rule: Rule::Majority(*total),
            pending: None,
            done: None,
        }),
        NativeKind::BestStep { good } => Box::new(StepTask {
            f: n.captured.first().cloned().unwrap_or_default(),
            args,
            rule: Rule::AtLeast(*good),
            pending: None,
            done: None,
        }),
    }
}

#[derive(Debug)]
struct BindTask {
    f: Value,
    args: Vec<Value>,
    started: bool,
}

impl Task for BindTask {
    fn resume(&mut self, _: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start if !self.started => {
                self.started = true;
                Ok(TaskStep::Call(
                    self.f.clone(),
                    std::mem::take(&mut self.args),
                ))
            }
            Resume::Value(v) => Ok(TaskStep::Done(v)),
            Resume::Raised(e) => Err(e),
            _ => Ok(TaskStep::Done(Value::unit())),
        }
    }
}

/// One request, its reply's text.
#[derive(Debug)]
struct OneAsk {
    req: Option<Req>,
}

impl Job for OneAsk {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| util::invalid(c, "a sample started twice", Labels::NONE))
    }

    fn reply(&mut self, _: &mut Cx<'_>, _: &Ctx, r: Reply) -> Result<Next, RtError> {
        Ok(Next::Done(r.text))
    }
}

#[derive(Debug, Clone, Copy)]
enum Rule {
    Majority(u32),
    AtLeast(f64),
}

/// A fold step: `step(acc, index, outcome)`. An outcome that raised is recorded as a failure;
/// one that returned is measured (`key` or `score`), recorded, and decides whether to stop.
/// Every entry of the accumulator is `{ ok, index, key, score, value }`.
#[derive(Debug)]
struct StepTask {
    f: Value,
    args: Vec<Value>,
    rule: Rule,
    pending: Option<(Value, i64, Value)>,
    done: Option<Value>,
}

impl StepTask {
    fn finish(
        &mut self,
        cx: &mut Cx<'_>,
        acc: &Value,
        entry: Value,
        measured: Option<&Value>,
    ) -> Result<TaskStep, RtError> {
        let fault = |f| crate::machine::fault_pub(cx.p, f, Labels::NONE, cx.loc);
        let mut items = acc.elements().unwrap_or_default();
        items.push(entry);
        let stop = match (self.rule, measured) {
            (Rule::Majority(n), Some(k)) => {
                let same = items
                    .iter()
                    .filter(|e| {
                        e.field("ok").and_then(|o| o.as_bool()) == Some(true)
                            && e.field("key").is_some_and(|x| crate::ops::eq(&x, k))
                    })
                    .count() as u64;
                same.saturating_mul(2) > u64::from(n)
            }
            (Rule::AtLeast(g), Some(s)) => s.as_float().is_some_and(|s| s >= g),
            _ => false,
        };
        // Comparing keys walks them: charged as any comparison.
        let work: u64 = items.iter().map(Value::weight).sum();
        let acc = Value::list(items).map_err(fault)?.with_labels(acc.labels());
        let fold = with_payload(
            cx.p,
            cx.heap,
            "Fold",
            if stop { "Stop" } else { "Next" },
            vec![acc],
        )
        .map_err(fault)?;
        self.done = Some(fold);
        Ok(TaskStep::Charge(work.div_ceil(64)))
    }
}

impl Task for StepTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let fault = |cx: &Cx<'_>, f| crate::machine::fault_pub(cx.p, f, Labels::NONE, cx.loc);
        match input {
            Resume::Start => {
                let acc = self.args.first().cloned().unwrap_or_default();
                let index = self.args.get(1).and_then(Value::as_int).unwrap_or(0);
                let outcome = self.args.get(2).cloned().unwrap_or_default();
                match result_of(cx.p, &outcome) {
                    Ok(v) => {
                        self.pending = Some((acc, index, v.clone()));
                        Ok(TaskStep::Call(self.f.clone(), vec![v]))
                    }
                    Err(e) => {
                        let entry = rec(
                            cx.heap,
                            vec![
                                ("ok", Value::bool(false)),
                                ("index", Value::int(index)),
                                ("key", Value::none()),
                                ("score", Value::none()),
                                ("value", e),
                            ],
                        )
                        .map_err(|f| fault(cx, f))?;
                        self.finish(cx, &acc, entry, None)
                    }
                }
            }
            Resume::Value(m) => {
                let Some((acc, index, v)) = self.pending.take() else {
                    return Ok(TaskStep::Done(Value::unit()));
                };
                let (key, score) = match self.rule {
                    Rule::Majority(_) => (m.clone(), Value::none()),
                    Rule::AtLeast(_) => (Value::none(), m.clone()),
                };
                let entry = rec(
                    cx.heap,
                    vec![
                        ("ok", Value::bool(true)),
                        ("index", Value::int(index)),
                        ("key", key),
                        ("score", score),
                        ("value", v),
                    ],
                )
                .map_err(|f| fault(cx, f))?;
                self.finish(cx, &acc, entry, Some(&m))
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged => Ok(TaskStep::Done(self.done.take().unwrap_or_default())),
        }
    }
}
