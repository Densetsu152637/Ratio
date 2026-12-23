//! `W0109`: a subagent that stopped unfinished is started again from the same brief. The first
//! agent keeps its conversation, so resuming it continues the work; a second spawn repeats it.
//!
//! The rule follows names within one item. A task is what `agents.spawn(brief)` was bound to, a
//! report what `agents.join(task)` or `agents.delegate(brief)` was, and `agents.resume` keeps the
//! brief of the task it resumes. Where a condition reads a report's `unfinished`, a spawn or a
//! delegation of the same brief in the unfinished case is reported: in the branch, in the loop,
//! or after an `if` that leaves in the finished case.

use std::collections::{BTreeMap, HashMap, HashSet};

use ratio_syntax::Span;
use ratio_syntax::ast::{
    Arg, AssignOp, BinaryOp, Block, Condition, Else, Expr, ExprKind, Item, PatternKind, Stmt,
    StmtKind, UnaryOp,
};

use super::{Input, bool_literal, ends_in_jump, root_name};
use crate::visit::{self, Visit};

/// The built-ins that start an agent from a brief.
const STARTS: [&str; 5] = [
    "spawn",
    "spawn_as",
    "delegate",
    "delegate_as",
    "delegate_report",
];

fn bare(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) | ExprKind::Propagate(inner) = &e.kind {
        e = inner;
    }
    e
}

/// The `agents` built-in a call names, with its arguments.
fn agents_call(e: &Expr) -> Option<(&str, &[Arg])> {
    let ExprKind::Call { callee, args, .. } = &bare(e).kind else {
        return None;
    };
    let ExprKind::Member { object, name, .. } = &callee.kind else {
        return None;
    };
    matches!(&object.kind, ExprKind::Name(id) if id.name == "agents")
        .then_some((name.name.as_str(), args.as_slice()))
}

/// The argument named `name`, else the first positional one.
fn argument<'a>(args: &'a [Arg], name: &str) -> Option<&'a Expr> {
    args.iter()
        .find(|a| a.name.as_ref().is_some_and(|n| n.name == name))
        .or_else(|| args.first().filter(|a| a.name.is_none()))
        .map(|a| bare(&a.value))
}

/// The names whose `unfinished` holds when `e` is `holds`.
fn unfinished<'a>(e: &'a Expr, holds: bool, out: &mut Vec<&'a str>) {
    match &bare(e).kind {
        ExprKind::Unary {
            op: UnaryOp::Not,
            operand,
        } => unfinished(operand, !holds, out),
        ExprKind::Binary { op, lhs, rhs } => match op {
            // `a and b` holds only with both; `a or b` fails only with both.
            BinaryOp::And if holds => {
                unfinished(lhs, true, out);
                unfinished(rhs, true, out);
            }
            BinaryOp::Or if !holds => {
                unfinished(lhs, false, out);
                unfinished(rhs, false, out);
            }
            BinaryOp::Coalesce => unfinished(lhs, holds, out),
            BinaryOp::Eq | BinaryOp::Ne => {
                if let Some(value) = bool_literal(rhs) {
                    unfinished(lhs, holds == ((*op == BinaryOp::Eq) == value), out);
                }
            }
            _ => {}
        },
        ExprKind::Member { object, name, .. } if holds && name.name == "unfinished" => {
            if let ExprKind::Name(id) = &bare(object).kind {
                out.push(&id.name);
            }
        }
        _ => {}
    }
}

struct Respawns<'r, 'a> {
    input: &'r Input<'a>,
    /// Names assigned in the item: a brief held in one may have changed since.
    assigned: &'r HashSet<String>,
    /// The brief each task name and report name stands for, by its text.
    tasks: HashMap<String, String>,
    reports: HashMap<String, String>,
    /// Where a brief is known to be unfinished: from an offset to another.
    active: Vec<(usize, usize, String)>,
    /// The ends of the blocks being walked.
    blocks: Vec<usize>,
    found: BTreeMap<usize, Span>,
}

/// The names an item assigns.
#[derive(Default)]
struct Assigned(HashSet<String>);

impl Visit for Assigned {
    fn stmt(&mut self, s: &Stmt) {
        if let StmtKind::Assign { target, .. } = &s.kind
            && let Some(Expr {
                kind: ExprKind::Name(id),
                ..
            }) = root_name(target)
        {
            self.0.insert(id.name.clone());
        }
    }
}

impl Respawns<'_, '_> {
    /// A brief's text, by which two briefs are the same; `None` for one that may have changed.
    fn brief(&self, args: &[Arg]) -> Option<String> {
        let e = argument(args, "brief")?;
        let changed = root_name(e).is_some_and(
            |r| matches!(&r.kind, ExprKind::Name(id) if self.assigned.contains(&id.name)),
        );
        let text = self.input.source.get(e.span.start..e.span.end)?.trim();
        (!changed && !text.is_empty()).then(|| text.to_owned())
    }

    /// The brief of the task an expression gives.
    fn task_brief(&self, e: &Expr) -> Option<String> {
        match &bare(e).kind {
            ExprKind::Name(id) => self.tasks.get(&id.name).cloned(),
            // A report's own task.
            ExprKind::Member { object, name, .. } if name.name == "task" => {
                match &bare(object).kind {
                    ExprKind::Name(id) => self.reports.get(&id.name).cloned(),
                    _ => None,
                }
            }
            _ => match agents_call(e)? {
                ("spawn" | "spawn_as", args) => self.brief(args),
                ("resume", args) => self.task_brief(argument(args, "task")?),
                _ => None,
            },
        }
    }

    /// The brief of the report an expression gives.
    fn report_brief(&self, e: &Expr) -> Option<String> {
        match agents_call(e)? {
            ("delegate", args) => self.brief(args),
            ("join", args) => self.task_brief(argument(args, "task")?),
            _ => None,
        }
    }

    fn bind(&mut self, name: &str, value: &Expr) {
        let (task, report) = (self.task_brief(value), self.report_brief(value));
        for (names, brief) in [(&mut self.tasks, task), (&mut self.reports, report)] {
            match brief {
                Some(brief) => {
                    names.insert(name.to_owned(), brief);
                }
                None => {
                    names.remove(name);
                }
            }
        }
    }

    /// Marks the briefs unfinished when `cond` is `holds` over the text from `start` to `end`.
    fn mark(&mut self, cond: &Expr, holds: bool, start: usize, end: usize) {
        let mut names = Vec::new();
        unfinished(cond, holds, &mut names);
        let briefs = names.into_iter().filter_map(|n| self.reports.get(n));
        self.active
            .extend(briefs.map(|brief| (start, end, brief.clone())));
    }
}

impl Visit for Respawns<'_, '_> {
    fn block(&mut self, b: &Block) {
        self.blocks.push(b.span.end);
    }

    fn leave_block(&mut self, _b: &Block) {
        self.blocks.pop();
    }

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Let { pattern, value, .. } => {
                if let PatternKind::Name(id) = &pattern.kind {
                    self.bind(&id.name, value);
                }
            }
            StmtKind::Var { name, value, .. } => self.bind(&name.name, value),
            StmtKind::Assign {
                target,
                op: AssignOp::Set,
                value,
            } => {
                if let ExprKind::Name(id) = &target.kind {
                    self.bind(&id.name, value);
                }
            }
            // `if finished { return … }`: the rest of the block is the unfinished case.
            StmtKind::Expr(e) => {
                if let ExprKind::If {
                    cond,
                    then,
                    else_: None,
                } = &e.kind
                    && let Condition::Expr(c) = &**cond
                    && ends_in_jump(then)
                    && let Some(&end) = self.blocks.last()
                {
                    self.mark(c, false, s.span.end, end);
                }
            }
            _ => {}
        }
    }

    fn expr(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::If { cond, then, else_ } => {
                if let Condition::Expr(c) = &**cond {
                    self.mark(c, true, then.span.start, then.span.end);
                    let other = match else_.as_deref() {
                        Some(Else::Block(b)) => Some(b.span),
                        Some(Else::If(x)) => Some(x.span),
                        None => None,
                    };
                    if let Some(span) = other {
                        self.mark(c, false, span.start, span.end);
                    }
                }
            }
            ExprKind::While { cond, body } => {
                if let Condition::Expr(c) = &**cond {
                    self.mark(c, true, body.span.start, body.span.end);
                }
            }
            ExprKind::Call { .. } => {
                if let Some((name, args)) = agents_call(e)
                    && STARTS.contains(&name)
                    && let Some(brief) = self.brief(args)
                    && self.active.iter().any(|(start, end, unfinished)| {
                        (*start..*end).contains(&e.span.start) && *unfinished == brief
                    })
                {
                    self.found.insert(e.span.start, e.span);
                }
            }
            _ => {}
        }
        true
    }
}

/// The calls of `item` that start an unfinished task's brief again, in source order.
pub(super) fn respawns(input: &Input<'_>, item: &Item) -> Vec<Span> {
    let mut assigned = Assigned::default();
    visit::walk_item(&mut assigned, item);
    let mut v = Respawns {
        input,
        assigned: &assigned.0,
        tasks: HashMap::new(),
        reports: HashMap::new(),
        active: Vec::new(),
        blocks: Vec::new(),
        found: BTreeMap::new(),
    };
    visit::walk_item(&mut v, item);
    v.found.into_values().collect()
}
