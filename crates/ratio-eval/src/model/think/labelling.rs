//! A task that adds labels to what it returns.

use std::fmt::Debug;

use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::prepare::NodeId;

/// Gives a task's result (and its errors) the labels of everything its callbacks returned:
/// what decided the result (a score, a key, a critique's pass, a goal test) labels it.
#[derive(Debug)]
pub(super) struct Labelling<T> {
    inner: T,
    labels: Labels,
}

impl<T> Labelling<T> {
    pub(super) fn new(inner: T) -> Labelling<T> {
        Labelling {
            inner,
            labels: Labels::NONE,
        }
    }
}

impl<T: Task> Task for Labelling<T> {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match &input {
            Resume::Value(v) => self.labels |= v.quick(),
            Resume::Raised(e) => self.labels |= e.value.quick(),
            _ => {}
        }
        match self.inner.resume(cx, input) {
            Ok(TaskStep::Done(v)) => Ok(TaskStep::Done(v.with_labels(self.labels))),
            Err(mut e) => {
                e.value = e.value.with_labels(self.labels);
                Err(e)
            }
            s => s,
        }
    }

    fn catches(&self) -> bool {
        self.inner.catches()
    }

    fn bind(&mut self, node: NodeId, site: u32) {
        self.inner.bind(node, site);
    }
}
