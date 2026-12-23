//! `tree_search`: a tree of candidates expanded and scored.

use std::fmt::Debug;

use super::common::{Arena, Args, at, bad, fault, float_of, int_arg, list};
use super::labelling::Labelling;
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::{rec, unit, variant_of};
use crate::value::Value;

/// `think.tree_search(root, expand, score, is_goal, strategy, beam, max_nodes, max_depth)`.
pub(crate) fn tree_search(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let strategy = at(args, 4)
        .and_then(|s| variant_of(cx.p, &s).map(|v| v.1))
        .unwrap_or_else(|| "best_first".to_owned());
    let beam = at(args, 5)
        .filter(|b| !b.is_none())
        .map(|b| {
            b.as_int()
                .filter(|x| *x >= 1)
                .ok_or_else(|| bad(cx, "`beam` must be at least 1", b.quick()))
        })
        .transpose()?;
    let max_nodes = int_arg(cx, args, 6, 64, 1, 100_000, "max_nodes")?;
    let max_depth = int_arg(cx, args, 7, 6, 0, 1_000, "max_depth")?;
    let root = at(args, 0).unwrap_or_default();
    Ok(Box::new(Labelling::new(Tree {
        expand: at(args, 1).unwrap_or_default(),
        score: at(args, 2).unwrap_or_default(),
        is_goal: at(args, 3).unwrap_or_default(),
        strategy,
        beam: beam.and_then(|b| usize::try_from(b).ok()),
        max_nodes,
        max_depth,
        nodes: Arena::new(TNode {
            value: root,
            parent: None,
            depth: 0,
            score: 0.0,
        }),
        frontier: Vec::new(),
        expanded: 0,
        st: TreeSt::Goal(0),
        children: Vec::new(),
        child_scores: Vec::new(),
        expanding: 0,
    })))
}

#[derive(Debug)]
struct TNode {
    value: Value,
    parent: Option<usize>,
    depth: i64,
    score: f64,
}

#[derive(Debug)]
enum TreeSt {
    /// Asked whether node `i` is a goal.
    Goal(usize),
    /// Asked node `i`'s score.
    Score(usize),
    /// Asked for the children of the node being expanded.
    Expand,
}

#[derive(Debug)]
struct Tree {
    expand: Value,
    score: Value,
    is_goal: Value,
    strategy: String,
    beam: Option<usize>,
    max_nodes: i64,
    max_depth: i64,
    nodes: Arena<TNode>,
    frontier: Vec<usize>,
    expanded: i64,
    st: TreeSt,
    /// Children of the node being expanded, waiting for their goal test and score.
    children: Vec<usize>,
    child_scores: Vec<usize>,
    expanding: usize,
}

impl Tree {
    fn result(&self, cx: &Cx<'_>, at: usize, goal: bool, why: &str) -> Result<TaskStep, RtError> {
        let best = if goal {
            at
        } else {
            // The highest-scoring node (the first on ties).
            self.nodes.iter().enumerate().fold(
                0,
                |b, (i, n)| if n.score > self.nodes[b].score { i } else { b },
            )
        };
        let mut path = Vec::new();
        let mut cur = Some(best);
        while let Some(i) = cur {
            path.push(self.nodes[i].value.clone());
            cur = self.nodes[i].parent;
        }
        path.reverse();
        let r = rec(
            cx.heap,
            vec![
                ("best", self.nodes[best].value.clone()),
                ("path", list(cx, path, Labels::NONE)?),
                ("goal_reached", Value::bool(goal)),
                ("expanded", Value::int(self.expanded)),
                (
                    "stopped",
                    unit(cx.p, "SearchStop", why).map_err(|f| fault(cx, f))?,
                ),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    /// Picks the next node to expand, by the strategy.
    fn pop(&mut self) -> Option<usize> {
        if self.frontier.is_empty() {
            return None;
        }
        let i = match self.strategy.as_str() {
            "bfs" => 0,
            "dfs" => self.frontier.len() - 1,
            _ => {
                let mut b = 0;
                for (k, n) in self.frontier.iter().enumerate() {
                    if self.nodes[*n].score > self.nodes[self.frontier[b]].score {
                        b = k;
                    }
                }
                b
            }
        };
        Some(self.frontier.remove(i))
    }

    fn step(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        // Children of the last expansion still to test.
        if let Some(&c) = self.children.first() {
            self.st = TreeSt::Goal(c);
            return Ok(TaskStep::Call(
                self.is_goal.clone(),
                vec![self.nodes[c].value.clone()],
            ));
        }
        if !self.child_scores.is_empty() {
            // Keep the best `beam` children of the level, best first.
            let mut kids = std::mem::take(&mut self.child_scores);
            kids.sort_by(|a, b| self.nodes[*b].score.total_cmp(&self.nodes[*a].score));
            if let Some(b) = self.beam {
                kids.truncate(b);
            }
            self.frontier.extend(kids);
        }
        if self.expanded >= self.max_nodes {
            return self.result(cx, 0, false, "max_nodes");
        }
        let Some(n) = self.pop() else {
            return self.result(cx, 0, false, "exhausted");
        };
        if self.nodes[n].depth >= self.max_depth {
            return self.step(cx);
        }
        self.expanded += 1;
        self.expanding = n;
        self.st = TreeSt::Expand;
        Ok(TaskStep::Call(
            self.expand.clone(),
            vec![self.nodes[n].value.clone()],
        ))
    }
}

impl Task for Tree {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => {
                return Ok(TaskStep::Call(
                    self.is_goal.clone(),
                    vec![self.nodes[0].value.clone()],
                ));
            }
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => {
                return Err(bad(cx, "tree search resumed out of order", Labels::NONE));
            }
            Resume::RefinementBegan(_) => {
                return Err(bad(
                    cx,
                    "a refinement begin resumed an unrelated task",
                    Labels::NONE,
                ));
            }
        };
        match std::mem::replace(&mut self.st, TreeSt::Expand) {
            TreeSt::Goal(i) => {
                if v.as_bool() == Some(true) {
                    return self.result(cx, i, true, "goal");
                }
                self.st = TreeSt::Score(i);
                Ok(TaskStep::Call(
                    self.score.clone(),
                    vec![self.nodes[i].value.clone()],
                ))
            }
            TreeSt::Score(i) => {
                let s = float_of(&v)
                    .ok_or_else(|| bad(cx, "a score that is not a number", v.quick()))?;
                self.nodes[i].score = s;
                if i == 0 {
                    self.frontier.push(0);
                } else {
                    self.children.retain(|c| *c != i);
                    self.child_scores.push(i);
                }
                self.step(cx)
            }
            TreeSt::Expand => {
                let parent = self.expanding;
                let depth = self.nodes[parent].depth + 1;
                for c in v.elements().unwrap_or_default() {
                    let id = self.nodes.push(TNode {
                        value: c,
                        parent: Some(parent),
                        depth,
                        score: 0.0,
                    });
                    self.children.push(id);
                }
                self.step(cx)
            }
        }
    }
}
