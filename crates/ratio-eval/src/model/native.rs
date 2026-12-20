//! Functions the interpreter makes itself, for the constructs the `model` and `think`
//! built-ins start: a bound call (a debate side with its turn), one model call of a template
//! (`model.generate_n`'s samples).

use std::sync::Arc;

use super::ask::{Ctx, Job, ModelTask, Next, Reply, Req};
use super::util;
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
    /// `think.loop_guard(n, k)`: `n` and `k` captured, called with the delta and the text so far.
    LoopGuard(std::sync::Arc<std::sync::Mutex<super::think::Scan>>),
}

/// The task a call of a native function runs as.
pub(crate) fn native_task(n: &Arc<NativeData>, args: &[Value]) -> Box<dyn Task> {
    match &n.kind {
        NativeKind::Bind => Box::new(BindTask {
            f: n.captured.first().cloned().unwrap_or_default(),
            args: n.captured.iter().skip(1).cloned().collect(),
            started: false,
        }),
        NativeKind::LoopGuard(scan) => {
            Box::new(super::think::GuardTask::new(scan, &n.captured, args))
        }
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
