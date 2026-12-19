//! `model.loop(conv, max_steps, tools, until, concurrent, opts)` (chapter 06, `model`): the
//! tool-using agent loop as one built-in.
//!
//! The task is the loop `std:default` writes out in Ratio (chapter 08), over the host seams a
//! program already has (`HOST_API_VERSION` 5): each step is a `model.chat` on `conv` (offering
//! `tools` with `opts`); a reply without tool calls ends the loop (`done`) unless
//! `context.pending(conv)` holds a steering message, which keeps it going for another step, as
//! `std:default`'s `run` does (the next `model.chat`'s safe point takes the message); otherwise
//! its calls go to `tools.dispatch_all` (with `concurrent`), and the loop stops when `until`
//! holds for the reply (`until`) or after `max_steps` model calls (`max_steps`). The calls are
//! plain host calls made at the `model.loop` call's site ([`TaskStep::Host`]), so each is admitted,
//! charged, permission-checked, guarded and taped exactly as the same call written in the
//! program, and a replay drives the task through the same answers. A host needs no method of
//! its own for it, though it must answer `context.pending`.
//!
//! The result is labelled with every reply's, every tool result's, every `context.pending`
//! answer's and every `until` answer's labels: how many steps ran and why the loop stopped
//! follow from them.

use std::sync::Arc;

use super::ask::Ctx;
use super::util::{self, arg, rec, unit};
use crate::builtins::{HostStep, Resume, Task, TaskStep};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::Value;

/// Builds the task.
///
/// # Errors
///
/// `Invalid` for a `max_steps` below 1, before any model call (unlike `std:default`'s `run`,
/// which stops at once: a `LoopResult` needs its `last` reply). The specification sets no upper
/// bound: the frame's budgets end a long loop.
pub(crate) fn start(c: Ctx, _heap: &Heap) -> Result<Box<dyn Task>, RtError> {
    let max_steps = util::int_in(&c, "max_steps", 50, 1, i64::MAX)?;
    Ok(Box::new(LoopTask {
        conv: arg(&c, "conv"),
        tools: arg(&c, "tools"),
        until: arg(&c, "until").filter(|u| !u.is_none()),
        concurrent: arg(&c, "concurrent"),
        opts: arg(&c, "opts"),
        max_steps,
        steps: 0,
        labels: Labels::NONE,
        last: Value::unit(),
        st: St::Begin,
        c,
    }))
}

#[derive(Debug, PartialEq, Eq)]
enum St {
    Begin,
    /// A `model.chat` is in flight.
    Chat,
    /// The reply's calls are being dispatched.
    Dispatch,
    /// A reply without calls: `context.pending` says whether steering keeps the loop going.
    Pending,
    /// `until` runs on the reply.
    Until,
    Over,
}

#[derive(Debug)]
struct LoopTask {
    c: Ctx,
    conv: Option<Value>,
    tools: Option<Value>,
    until: Option<Value>,
    concurrent: Option<Value>,
    opts: Option<Value>,
    max_steps: i64,
    /// The model calls made so far.
    steps: i64,
    labels: Labels,
    /// The latest reply.
    last: Value,
    st: St,
}

impl LoopTask {
    fn host(&self, builtin: &str, args: Vec<Option<Value>>) -> TaskStep {
        TaskStep::Host(Box::new(HostStep {
            builtin: Arc::from(builtin),
            args,
            site: self.c.site,
        }))
    }

    /// The next step's `model.chat(conv, tools, opts)`.
    fn chat(&mut self) -> TaskStep {
        self.st = St::Chat;
        self.host(
            "model.chat",
            vec![self.conv.clone(), self.tools.clone(), self.opts.clone()],
        )
    }

    /// After a step that dispatched calls (and `until`, when given, did not hold).
    fn next(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.steps >= self.max_steps {
            return self.done(cx, "max_steps");
        }
        Ok(self.chat())
    }

    fn done(&mut self, cx: &mut Cx<'_>, stopped: &str) -> Result<TaskStep, RtError> {
        self.st = St::Over;
        let fault = |f| util::fault(&self.c, f, self.labels);
        let last = std::mem::take(&mut self.last);
        let text = last.field("text").unwrap_or_else(|| Value::text(""));
        let r = rec(
            cx.heap,
            vec![
                ("text", text),
                ("steps", Value::int(self.steps)),
                ("stopped", unit(cx.p, "LoopStop", stopped).map_err(fault)?),
                ("last", last),
            ],
        )
        .map_err(fault)?;
        Ok(TaskStep::Done(r.with_labels(self.labels)))
    }
}

impl Task for LoopTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, St::Over);
        match (st, input) {
            (St::Begin, Resume::Start) => Ok(self.chat()),
            (St::Chat, Resume::Value(reply)) => {
                self.steps = self.steps.saturating_add(1);
                self.labels |= reply.quick();
                let calls = reply
                    .field("tool_calls")
                    .filter(|c| c.elements().is_some_and(|e| !e.is_empty()));
                self.last = reply;
                let Some(calls) = calls else {
                    self.st = St::Pending;
                    return Ok(self.host("context.pending", vec![self.conv.clone()]));
                };
                self.st = St::Dispatch;
                Ok(self.host(
                    "tools.dispatch_all",
                    vec![self.conv.clone(), Some(calls), self.concurrent.clone()],
                ))
            }
            (St::Dispatch, Resume::Value(results)) => {
                self.labels |= results.quick();
                match &self.until {
                    Some(u) => {
                        self.st = St::Until;
                        Ok(TaskStep::Call(u.clone(), vec![self.last.clone()]))
                    }
                    None => self.next(cx),
                }
            }
            (St::Pending, Resume::Value(pending)) => {
                self.labels |= pending.quick();
                let steering = pending.elements().unwrap_or_default().iter().any(|p| {
                    p.field("kind")
                        .and_then(|k| util::variant_of(cx.p, &k))
                        .is_some_and(|(e, v, _)| e == "PendingKind" && v == "steering")
                });
                if steering {
                    // The next step's `model.chat` takes the steering message at its safe point.
                    return self.next(cx);
                }
                self.done(cx, "done")
            }
            (St::Until, Resume::Value(stop)) => {
                self.labels |= stop.quick();
                if stop.as_bool() == Some(true) {
                    return self.done(cx, "until");
                }
                self.next(cx)
            }
            _ => Err(util::invalid(
                &self.c,
                "`model.loop` resumed out of order",
                self.labels,
            )),
        }
    }
}
