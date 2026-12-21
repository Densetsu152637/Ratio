//! `mcts`: Monte Carlo tree search over candidates.

use std::fmt::Debug;

use super::common::{Arena, Args, at, bad, fault, float_of, int_arg, list};
use super::labelling::Labelling;
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::{rec, unit};
use crate::value::Value;

/// `think.mcts(root, expand, rollout, iterations, exploration)`: UCT selection, ties by child
/// order, so a run is replayable.
pub(crate) fn mcts(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let iterations = int_arg(cx, args, 3, 32, 1, 100_000, "iterations")?;
    let exploration = at(args, 4).and_then(|e| float_of(&e)).unwrap_or(1.4);
    Ok(Box::new(Labelling::new(Mcts {
        expand: at(args, 1).unwrap_or_default(),
        rollout: at(args, 2).unwrap_or_default(),
        iterations,
        exploration,
        nodes: Arena::new(MNode {
            value: at(args, 0).unwrap_or_default(),
            parent: None,
            children: None,
            visits: 0,
            total: 0.0,
        }),
        done: 0,
        expanded: 0,
        leaf: 0,
        expanding: false,
    })))
}

#[derive(Debug)]
struct MNode {
    value: Value,
    parent: Option<usize>,
    children: Option<Vec<usize>>,
    visits: u64,
    total: f64,
}

#[derive(Debug)]
struct Mcts {
    expand: Value,
    rollout: Value,
    iterations: i64,
    exploration: f64,
    nodes: Arena<MNode>,
    done: i64,
    expanded: i64,
    leaf: usize,
    expanding: bool,
}

impl Mcts {
    #[allow(clippy::cast_precision_loss, reason = "visit counts")]
    fn select(&self) -> usize {
        let mut i = 0;
        while let Some(kids) = &self.nodes[i].children {
            if kids.is_empty() {
                return i;
            }
            let parent = self.nodes[i].visits.max(1) as f64;
            let mut best = kids[0];
            let mut best_u = f64::NEG_INFINITY;
            for &k in kids {
                let n = &self.nodes[k];
                let u = if n.visits == 0 {
                    f64::INFINITY
                } else {
                    n.total / n.visits as f64
                        + self.exploration * (parent.ln() / n.visits as f64).sqrt()
                };
                if u > best_u {
                    best_u = u;
                    best = k;
                }
            }
            i = best;
            if self.nodes[i].visits == 0 {
                return i;
            }
        }
        i
    }

    fn iterate(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.done >= self.iterations {
            return self.finish(cx);
        }
        let i = self.select();
        self.leaf = i;
        if self.nodes[i].children.is_none() {
            self.expanding = true;
            self.expanded += 1;
            return Ok(TaskStep::Call(
                self.expand.clone(),
                vec![self.nodes[i].value.clone()],
            ));
        }
        Ok(TaskStep::Call(
            self.rollout.clone(),
            vec![self.nodes[i].value.clone()],
        ))
    }

    fn finish(&self, cx: &Cx<'_>) -> Result<TaskStep, RtError> {
        let kids = self.nodes[0].children.clone().unwrap_or_default();
        let best = kids
            .iter()
            .fold(None, |b: Option<usize>, &k| match b {
                Some(x) if self.nodes[x].visits >= self.nodes[k].visits => Some(x),
                _ => Some(k),
            })
            .unwrap_or(0);
        let mut path = vec![self.nodes[0].value.clone()];
        if best != 0 {
            path.push(self.nodes[best].value.clone());
        }
        let r = rec(
            cx.heap,
            vec![
                ("best", self.nodes[best].value.clone()),
                ("path", list(cx, path, Labels::NONE)?),
                ("goal_reached", Value::bool(false)),
                ("expanded", Value::int(self.expanded)),
                (
                    "stopped",
                    unit(cx.p, "SearchStop", "iterations").map_err(|f| fault(cx, f))?,
                ),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }
}

impl Task for Mcts {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => return self.iterate(cx),
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => return Err(bad(cx, "mcts resumed out of order", Labels::NONE)),
            Resume::RefinementBegan(_) => {
                return Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                ));
            }
        };
        if self.expanding {
            self.expanding = false;
            let i = self.leaf;
            let mut kids = Vec::new();
            for c in v.elements().unwrap_or_default() {
                kids.push(self.nodes.push(MNode {
                    value: c,
                    parent: Some(i),
                    children: None,
                    visits: 0,
                    total: 0.0,
                }));
            }
            let target = kids.first().copied().unwrap_or(i);
            self.nodes[i].children = Some(kids);
            self.leaf = target;
            return Ok(TaskStep::Call(
                self.rollout.clone(),
                vec![self.nodes[target].value.clone()],
            ));
        }
        let r = float_of(&v)
            .filter(|r| (0.0..=1.0).contains(r))
            .ok_or_else(|| bad(cx, "a rollout must return a value from 0 to 1", v.quick()))?;
        let mut cur = Some(self.leaf);
        while let Some(i) = cur {
            self.nodes[i].visits += 1;
            self.nodes[i].total += r;
            cur = self.nodes[i].parent;
        }
        self.done += 1;
        self.iterate(cx)
    }
}
