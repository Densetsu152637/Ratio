//! `beam_search`: the best candidates kept at each depth.

use std::fmt::Debug;

use super::common::{Args, at, bad, fault, float_of, int_arg, list};
use super::labelling::Labelling;
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::fork::ForkKind;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::rec;
use crate::model::{Fork, NativeKind};
use crate::prepare::NodeId;
use crate::value::Value;

/// `think.beam_search(init, expand, score, width, depth)`: each level's expansions run in
/// parallel.
pub(crate) fn beam_search(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let width = int_arg(cx, args, 3, 3, 1, 64, "width")?;
    let depth = int_arg(cx, args, 4, 4, 0, 64, "depth")?;
    let init = at(args, 0).and_then(|i| i.elements()).unwrap_or_default();
    if init.is_empty() {
        return Err(bad(
            cx,
            "`think.beam_search` needs initial states",
            Labels::NONE,
        ));
    }
    Ok(Box::new(Labelling::new(Beam {
        expand: at(args, 1).unwrap_or_default(),
        score: at(args, 2).unwrap_or_default(),
        width: usize::try_from(width).unwrap_or(3),
        depth,
        level: 0,
        kept: Vec::new(),
        to_score: init.into(),
        scored: Vec::new(),
        current: None,
        node: 0,
        expanding: false,
    })))
}

#[derive(Debug)]
struct Beam {
    expand: Value,
    score: Value,
    width: usize,
    depth: i64,
    level: i64,
    kept: Vec<(f64, Value)>,
    to_score: std::collections::VecDeque<Value>,
    scored: Vec<(f64, Value)>,
    current: Option<Value>,
    node: NodeId,
    expanding: bool,
}

impl Beam {
    fn next(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if let Some(n) = self.to_score.pop_front() {
            self.current = Some(n.clone());
            return Ok(TaskStep::Call(self.score.clone(), vec![n]));
        }
        // A level is scored: keep the best `width`, best first (stable).
        let mut all = std::mem::take(&mut self.scored);
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.truncate(self.width);
        if !all.is_empty() {
            self.kept = all;
        }
        if self.level >= self.depth || self.kept.is_empty() {
            return self.done(cx);
        }
        self.level += 1;
        self.expanding = true;
        let mut thunks = Vec::new();
        for (_, n) in &self.kept {
            thunks.push(
                Value::new_native(
                    cx.heap,
                    NativeKind::Bind,
                    vec![self.expand.clone(), n.clone()],
                )
                .map_err(|f| fault(cx, f))?,
            );
        }
        Ok(TaskStep::Fork(Box::new(Fork {
            node: self.node,
            kind: ForkKind::All,
            thunks,
            limit: None,
            own: Labels::NONE,
            fold: None,
        })))
    }

    fn done(&self, cx: &Cx<'_>) -> Result<TaskStep, RtError> {
        let mut out = Vec::new();
        for (s, n) in &self.kept {
            out.push(
                rec(
                    cx.heap,
                    vec![
                        ("value", n.clone()),
                        ("score", Value::float(*s)),
                        ("reasons", Value::none()),
                    ],
                )
                .map_err(|f| fault(cx, f))?,
            );
        }
        Ok(TaskStep::Done(list(cx, out, Labels::NONE)?))
    }
}

impl Task for Beam {
    fn bind(&mut self, node: NodeId, _site: u32) {
        self.node = node;
    }

    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.next(cx),
            Resume::Value(v) if self.expanding => {
                self.expanding = false;
                for children in v.elements().unwrap_or_default() {
                    self.to_score
                        .extend(children.elements().unwrap_or_default());
                }
                if self.to_score.is_empty() {
                    return self.done(cx);
                }
                self.next(cx)
            }
            Resume::Value(s) => {
                let s = float_of(&s)
                    .ok_or_else(|| bad(cx, "a score that is not a number", s.quick()))?;
                if let Some(n) = self.current.take() {
                    self.scored.push((s, n));
                }
                self.next(cx)
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged => Err(bad(cx, "beam search resumed out of order", Labels::NONE)),
            Resume::RefinementBegan(_) => Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                )),
        }
    }
}
