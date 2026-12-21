//! `debate`: rounds of answers and rebuttals.

use std::fmt::Debug;

use super::common::{Args, MAX_DEBATE_ROUNDS, at, bad, fault, int_arg, list};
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

/// `think.debate(question, sides, judge, rounds)`.
pub(crate) fn debate(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let sides = at(args, 1).unwrap_or_default();
    let list = sides.elements().unwrap_or_default();
    if list.len() < 2 {
        return Err(bad(
            cx,
            "`think.debate` needs at least 2 sides",
            sides.quick(),
        ));
    }
    let rounds = int_arg(cx, args, 3, 2, 1, MAX_DEBATE_ROUNDS, "rounds")?;
    Ok(Box::new(Labelling::new(Debate {
        question: at(args, 0).unwrap_or_default(),
        sides: list,
        judge: at(args, 2).unwrap_or_default(),
        rounds,
        record: Vec::new(),
        node: 0,
        judged: false,
        record_value: None,
    })))
}

#[derive(Debug)]
struct Debate {
    question: Value,
    sides: Vec<Value>,
    judge: Value,
    rounds: i64,
    record: Vec<Value>,
    node: NodeId,
    judged: bool,
    record_value: Option<Value>,
}

impl Debate {
    fn record(&self, cx: &Cx<'_>) -> Result<Value, RtError> {
        let rounds = list(cx, self.record.clone(), Labels::NONE)?;
        rec(
            cx.heap,
            vec![("question", self.question.clone()), ("rounds", rounds)],
        )
        .map_err(|f| fault(cx, f))
    }

    fn round(&self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        let r = i64::try_from(self.record.len()).unwrap_or(0) + 1;
        let turn = rec(
            cx.heap,
            vec![
                ("question", self.question.clone()),
                ("round", Value::int(r)),
                ("record", self.record(cx)?),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        let mut thunks = Vec::with_capacity(self.sides.len());
        for s in &self.sides {
            thunks.push(
                Value::new_native(cx.heap, NativeKind::Bind, vec![s.clone(), turn.clone()])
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
}

impl Task for Debate {
    fn bind(&mut self, node: NodeId, _site: u32) {
        self.node = node;
    }

    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.round(cx),
            Resume::Value(v) if self.judged => {
                let record = self.record_value.take().unwrap_or_default();
                let r = rec(
                    cx.heap,
                    vec![
                        ("record", record),
                        ("verdict", v),
                        ("winner", Value::none()),
                    ],
                )
                .map_err(|f| fault(cx, f))?;
                Ok(TaskStep::Done(r))
            }
            Resume::Value(arguments) => {
                self.record.push(arguments);
                if i64::try_from(self.record.len()).unwrap_or(i64::MAX) < self.rounds {
                    return self.round(cx);
                }
                self.judged = true;
                let record = self.record(cx)?;
                self.record_value = Some(record.clone());
                Ok(TaskStep::Call(self.judge.clone(), vec![record]))
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged => Err(bad(cx, "a debate resumed out of order", Labels::NONE)),
            Resume::RefinementBegan(_) => Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                )),
        }
    }
}
