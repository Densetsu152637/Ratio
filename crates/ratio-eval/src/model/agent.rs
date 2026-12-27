//! `model.loop(conv, max_steps, tools, until, concurrent, guard, opts)` (chapter 06, `model`):
//! the tool-using agent loop as one built-in.
//!
//! The task is the loop `std:default` writes out in Ratio (chapter 08), over the host seams a
//! program already has (`HOST_API_VERSION` 5): each step is a `model.chat` on `conv` (offering
//! `tools` with `opts`); a reply without tool calls ends the loop (`done`) unless
//! `context.pending(conv)` holds a steering message, which keeps it going for another step, as
//! `std:default`'s `run` does (the next `model.chat`'s safe point takes the message); otherwise
//! its calls go to `tools.dispatch_all` (with `concurrent`), and the loop stops when `until`
//! holds for the reply (`until`), when the `guard` finds the steps repeating (`looping`, unless
//! `context.pending(conv)` holds a steering message, which starts the guard afresh), or after
//! `max_steps` model calls (`max_steps`; `none` is no step cap). The calls are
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
use crate::frame::Caps;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::Value;

/// The most a guard's `repeats` and `period` may be: together they bound the steps it remembers.
const MAX_GUARD: i64 = 16;

/// Builds the task. `budget` is the calling frame's.
///
/// # Errors
///
/// `Invalid` for a `max_steps` below 1, before any model call (unlike `std:default`'s `run`,
/// which stops at once: a `LoopResult` needs its `last` reply), for a `max_steps` of `none` with
/// neither a guard nor a budget, and for a guard out of range. The specification sets no upper
/// bound on a given `max_steps`: the frame's budgets end a long loop.
pub(crate) fn start(c: Ctx, budget: Option<&Caps>) -> Result<Box<dyn Task>, RtError> {
    let max_steps = match arg(&c, "max_steps") {
        Some(v) if v.is_none() => None,
        _ => Some(util::int_in(&c, "max_steps", 50, 1, i64::MAX)?),
    };
    let guard = LoopGuard::read(&c)?;
    // The checker refuses it first (`C0069`); this holds whatever reaches here.
    if max_steps.is_none() && guard.is_none() && !budget.is_some_and(ends_a_loop) {
        return Err(util::invalid(
            &c,
            "`max_steps: none` needs a `guard`, or a frame budget of `tokens`, `cost`, `wall`, \
             `model_calls` or `tool_calls`",
            Labels::NONE,
        ));
    }
    Ok(Box::new(LoopTask {
        conv: arg(&c, "conv"),
        tools: arg(&c, "tools"),
        until: arg(&c, "until").filter(|u| !u.is_none()),
        concurrent: arg(&c, "concurrent"),
        opts: arg(&c, "opts"),
        max_steps,
        guard,
        steps: 0,
        labels: Labels::NONE,
        last: Value::unit(),
        st: St::Begin,
        c,
    }))
}

/// Whether a budget caps something every step of a loop spends (the interpreter's own `steps`
/// are always capped, by the session).
fn ends_a_loop(budget: &Caps) -> bool {
    [
        budget.tokens,
        budget.cost,
        budget.wall,
        budget.model_calls,
        budget.tool_calls,
    ]
    .iter()
    .any(Option::is_some)
}

/// The loop guard (`guard: { repeats, period }`): it stops a loop whose last steps are one step,
/// or one cycle of up to `period` steps, made `repeats` times over. A step is its calls (names
/// and arguments) and their results, so a poll whose answer changes is not a loop, and nothing
/// is counted against a loop that makes progress: it is a detector, not a step cap.
#[derive(Debug)]
struct LoopGuard {
    repeats: usize,
    period: usize,
    /// The digests of the last `repeats * period` steps.
    seen: Vec<[u8; 32]>,
}

impl LoopGuard {
    fn read(c: &Ctx) -> Result<Option<LoopGuard>, RtError> {
        let Some(v) = arg(c, "guard").filter(|g| !g.is_none()) else {
            return Ok(None);
        };
        let count = |name: &str, default: i64, least: i64| {
            let n = match v.field(name).filter(|x| !x.is_none()) {
                None => default,
                Some(x) => x.as_int().unwrap_or(0),
            };
            if (least..=MAX_GUARD).contains(&n) {
                return Ok(usize::try_from(n).unwrap_or(1));
            }
            Err(util::invalid(
                c,
                &format!("`guard.{name}` must be an integer from {least} to {MAX_GUARD}"),
                v.quick(),
            ))
        };
        Ok(Some(LoopGuard {
            repeats: count("repeats", 3, 2)?,
            period: count("period", 4, 1)?,
            seen: Vec::new(),
        }))
    }

    /// Remembers a step; returns the interpreter steps its digest costs (one per 64 bytes).
    fn note(&mut self, cx: &Cx<'_>, reply: &Value, results: &Value) -> u64 {
        let mut text = String::new();
        let mut write = |list: Option<Value>, fields: [&str; 2]| {
            for item in list.and_then(|l| l.elements()).unwrap_or_default() {
                for name in fields {
                    let part = item.field(name).unwrap_or_default();
                    text.push_str(&crate::to_json_text(cx.p, &part));
                    text.push('\n');
                }
            }
        };
        write(reply.field("tool_calls"), ["name", "arguments"]);
        write(Some(results.clone()), ["outcome", "text"]);
        if self.seen.len() >= self.repeats * self.period {
            self.seen.remove(0);
        }
        self.seen.push(ratio_check::sha256(text.as_bytes()));
        (text.len() as u64).div_ceil(64).max(1)
    }

    /// Whether the last steps are `repeats` copies of one cycle.
    fn looping(&self) -> bool {
        (1..=self.period).any(|period| {
            let Some(start) = self.seen.len().checked_sub(period * self.repeats) else {
                return false;
            };
            let tail = &self.seen[start..];
            tail.iter().zip(&tail[period..]).all(|(a, b)| a == b)
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum St {
    Begin,
    /// A `model.chat` is in flight.
    Chat,
    /// The reply's calls are being dispatched.
    Dispatch,
    /// The guard has remembered the step, and its digest is being paid for.
    Noted,
    /// The loop is about to stop for this reason (`done`, a reply without calls, or `looping`):
    /// `context.pending` says whether steering keeps it going.
    Pending(&'static str),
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
    /// The most model calls; `None` is no step cap.
    max_steps: Option<i64>,
    guard: Option<LoopGuard>,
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
        if self.guard.as_ref().is_some_and(LoopGuard::looping) {
            return Ok(self.stop_unless_steered("looping"));
        }
        if self.max_steps.is_some_and(|most| self.steps >= most) {
            return self.done(cx, "max_steps");
        }
        Ok(self.chat())
    }

    /// Asks `context.pending` before stopping as `stopped`: a steering message changes what the
    /// model is asked, so it keeps the loop going.
    fn stop_unless_steered(&mut self, stopped: &'static str) -> TaskStep {
        self.st = St::Pending(stopped);
        self.host("context.pending", vec![self.conv.clone()])
    }

    /// After a step's calls ran: `until` is asked, when given.
    fn asked(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        match &self.until {
            Some(u) => {
                self.st = St::Until;
                Ok(TaskStep::Call(u.clone(), vec![self.last.clone()]))
            }
            None => self.next(cx),
        }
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
                    return Ok(self.stop_unless_steered("done"));
                };
                self.st = St::Dispatch;
                Ok(self.host(
                    "tools.dispatch_all",
                    vec![self.conv.clone(), Some(calls), self.concurrent.clone()],
                ))
            }
            (St::Dispatch, Resume::Value(results)) => {
                self.labels |= results.quick();
                let Some(guard) = &mut self.guard else {
                    return self.asked(cx);
                };
                let owed = guard.note(cx, &self.last, &results);
                self.st = St::Noted;
                Ok(TaskStep::Charge(owed))
            }
            (St::Noted, Resume::Charged) => self.asked(cx),
            (St::Pending(stopped), Resume::Value(pending)) => {
                self.labels |= pending.quick();
                let steering = pending.elements().unwrap_or_default().iter().any(|p| {
                    p.field("kind")
                        .and_then(|k| util::variant_of(cx.p, &k))
                        .is_some_and(|(e, v, _)| e == "PendingKind" && v == "steering")
                });
                if steering {
                    // The next step's `model.chat` takes the steering message at its safe point.
                    // It changes what the model is asked, so the guard starts afresh.
                    if let Some(guard) = &mut self.guard {
                        guard.seen.clear();
                    }
                    return self.next(cx);
                }
                self.done(cx, stopped)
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
