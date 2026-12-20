//! Dominance on the structured tree (RR6-O2 to O4).
//!
//! Ratio's control flow is structured, so dominance is a walk: a check call dominates what
//! follows it when it gates it in one of two shapes, and nothing else counts.
//!
//! - **Condition.** `if C { … }` or `while C { … }` where `C`, or a conjunct of `C` joined by
//!   `and`, is the gate: the body runs only when the check said yes.
//! - **Early exit.** A statement `if not G { … }` whose block holds a `return`, `raise`, `break`
//!   or `continue` among its statements: the rest of the enclosing block (and the `else`) runs
//!   only when the check said yes.
//!
//! A **gate** is a call of the obligation's check with exactly its pinned arguments (each
//! argument's root name a `let`-bound or parameter local, never a `var`), or a local bound by
//! `let ok = check(args)`. A gate written inside a `try` body counts for nothing and is reported:
//! a handler could swallow the check's failure (RR6-O4). A check whose `Bool` goes nowhere (an
//! expression statement, `let _ = …`, a local never tested) gates nothing, so the effects after
//! it are not dominated. The walk records, for every expression it reaches, the end offset of the
//! latest gate dominating it; an expression it never reaches (inside a prompt body) is not
//! dominated, which is the safe direction.

use std::collections::HashMap;

use ratio_syntax::Span;
use ratio_syntax::ast::{
    self, Block, Catch, CompClauseKind, Condition, Else, Expr, ExprKind, FieldInit, PatternKind,
    StmtKind, UnaryOp,
};

use crate::tables::{Key, LocalId, ModuleTable, PatRes, Res};

use super::decl::{Ob, canon_arg, root_name};

/// One walk of one item for one obligation.
pub(super) struct Walk<'a> {
    pub(super) table: &'a ModuleTable,
    pub(super) ob: &'a Ob,
    /// Locals bound by `let ok = check(args)`, with the end of the call.
    gates: HashMap<LocalId, usize>,
    try_depth: usize,
    /// Each expression reached, with the end of the latest gate dominating it.
    pub(super) reached: HashMap<Key, Option<usize>>,
    /// Gates written inside a `try` body.
    pub(super) in_handler: Vec<Span>,
    /// Calls of the check with other arguments than the pinned ones.
    pub(super) unpinned: Vec<Span>,
}

fn bare(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}

/// Whether a block leaves its enclosing block: a `return`, `raise`, `break` or `continue`
/// among its statements.
fn exits(b: &Block) -> bool {
    b.stmts.iter().any(|s| {
        matches!(&s.kind, StmtKind::Expr(e) if matches!(
            bare(e).kind,
            ExprKind::Return(_) | ExprKind::Raise(_) | ExprKind::Break(_) | ExprKind::Continue
        ))
    })
}

fn later(a: Option<usize>, b: Option<usize>) -> Option<usize> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

impl<'a> Walk<'a> {
    pub(super) fn new(table: &'a ModuleTable, ob: &'a Ob) -> Self {
        Walk {
            table,
            ob,
            gates: HashMap::new(),
            try_depth: 0,
            reached: HashMap::new(),
            in_handler: Vec::new(),
            unpinned: Vec::new(),
        }
    }

    /// Walks a declaration's parts that run: a function's or harness's parameter defaults,
    /// configuration, body and `where` block.
    pub(super) fn item(&mut self, item: &ast::Item) {
        match &item.kind {
            ast::ItemKind::Fn(d) => {
                for p in &d.params {
                    if let Some(x) = &p.default {
                        self.expr(x, None);
                    }
                }
                if let Some(w) = &d.where_ {
                    self.block(w, None);
                }
                self.block(&d.body, None);
            }
            ast::ItemKind::Harness(d) => {
                for p in &d.params {
                    if let Some(x) = &p.default {
                        self.expr(x, None);
                    }
                }
                if let Some(c) = &d.config {
                    self.fields(&c.fields, None);
                }
                if let Some(w) = &d.where_ {
                    self.block(w, None);
                }
                self.block(&d.body, None);
            }
            ast::ItemKind::Const(d) => self.expr(&d.value, None),
            ast::ItemKind::State(d) => self.expr(&d.value, None),
            // A prompt body is not walked: an effect written there is never dominated.
            _ => {}
        }
    }

    /// Whether `e` is a call of the check with its pinned arguments, each rooted at an
    /// immutable local; records the near misses.
    fn is_check_call(&mut self, e: &Expr) -> bool {
        let ExprKind::Call { callee, args, .. } = &bare(e).kind else {
            return false;
        };
        let target = self.table.res.get(&Key::from(callee.span));
        let is_check = matches!(target, Some(Res::Item(r)) if *r == self.ob.check);
        if !is_check {
            return false;
        }
        let pinned = args.len() == self.ob.args.len()
            && args.iter().zip(&self.ob.args).all(|(a, p)| {
                a.name.is_none()
                    && canon_arg(&a.value).as_deref() == Some(p.as_str())
                    && self.immutable_root(&a.value)
            });
        if !pinned {
            self.unpinned.push(e.span);
        }
        pinned
    }

    /// Whether an argument's root name (if it has one) is a local that cannot be reassigned.
    fn immutable_root(&self, e: &Expr) -> bool {
        let Some(root) = root_name(e) else {
            // A literal.
            return true;
        };
        match self.table.res.get(&Key::from(root.span)) {
            Some(Res::Local(l)) => self
                .table
                .locals
                .get(l.0 as usize)
                .is_some_and(|info| !info.mutable),
            _ => false,
        }
    }

    /// The end of the gate `e` is, if it is one (outside any `try` body).
    fn gate(&mut self, e: &Expr) -> Option<usize> {
        let e = bare(e);
        if let ExprKind::Name(_) = &e.kind
            && let Some(Res::Local(l)) = self.table.res.get(&Key::from(e.span))
        {
            return self.gates.get(l).copied();
        }
        if self.is_check_call(e) {
            if self.try_depth > 0 {
                self.in_handler.push(e.span);
                return None;
            }
            return Some(e.span.end);
        }
        None
    }

    /// The gate a condition holds as a conjunct.
    fn conjunct_gate(&mut self, e: &Expr) -> Option<usize> {
        let e = bare(e);
        if let ExprKind::Binary {
            op: ast::BinaryOp::And,
            lhs,
            rhs,
        } = &e.kind
        {
            let a = self.conjunct_gate(lhs);
            let b = self.conjunct_gate(rhs);
            return later(a, b);
        }
        self.gate(e)
    }

    /// The gate a condition `not G` negates.
    fn negated_gate(&mut self, e: &Expr) -> Option<usize> {
        match &bare(e).kind {
            ExprKind::Unary {
                op: UnaryOp::Not,
                operand,
            } => self.gate(operand),
            _ => None,
        }
    }

    fn block(&mut self, b: &Block, dom: Option<usize>) {
        let mut dom = dom;
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Let { pattern, value, .. } => {
                    self.expr(value, dom);
                    if let PatternKind::Name(_) = &pattern.kind
                        && let Some(PatRes::Bind(l)) =
                            self.table.patterns.get(&Key::from(pattern.span))
                        && self.is_check_call(value)
                    {
                        if self.try_depth > 0 {
                            self.in_handler.push(value.span);
                        } else {
                            self.gates.insert(*l, bare(value).span.end);
                        }
                    }
                }
                StmtKind::Var { value, .. } | StmtKind::Bind { value, .. } => {
                    self.expr(value, dom);
                }
                StmtKind::Assign { target, value, .. } => {
                    self.expr(target, dom);
                    self.expr(value, dom);
                }
                StmtKind::Defer(body) => self.block(body, dom),
                StmtKind::Expr(e) => {
                    let exit = match &bare(e).kind {
                        ExprKind::If {
                            cond,
                            then,
                            else_: _,
                        } => match &**cond {
                            Condition::Expr(c) if exits(then) => self.peek_negated(c),
                            _ => None,
                        },
                        _ => None,
                    };
                    self.expr(e, dom);
                    dom = later(dom, exit);
                }
            }
        }
    }

    /// The gate of an early exit's condition, without recording anything twice: the walk of
    /// the `if` itself records the near misses.
    fn peek_negated(&mut self, c: &Expr) -> Option<usize> {
        let (h, u) = (self.in_handler.len(), self.unpinned.len());
        let g = self.negated_gate(c);
        self.in_handler.truncate(h);
        self.unpinned.truncate(u);
        g
    }

    fn fields(&mut self, fields: &[FieldInit], dom: Option<usize>) {
        for f in fields {
            match f {
                FieldInit::Field { value, .. } | FieldInit::Spread(value) => self.expr(value, dom),
                FieldInit::Shorthand(id) => {
                    self.reached.insert(Key::from(id.span), dom);
                }
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one arm per expression form, each walking its parts"
    )]
    pub(super) fn expr(&mut self, e: &Expr, dom: Option<usize>) {
        self.reached.insert(Key::from(e.span), dom);
        match &e.kind {
            ExprKind::If { cond, then, else_ } => {
                let (g, neg) = match &**cond {
                    Condition::Expr(c) => {
                        self.expr(c, dom);
                        let g = self.conjunct_gate(c);
                        // The authoritative walk of the condition: it records a gate under a
                        // handler (the statement-level look ahead in `block` does not).
                        let neg = if exits(then) {
                            self.negated_gate(c)
                        } else {
                            None
                        };
                        (g, neg)
                    }
                    Condition::Let { value, .. } => {
                        self.expr(value, dom);
                        (None, None)
                    }
                };
                self.block(then, later(dom, g));
                match else_.as_deref() {
                    Some(Else::If(x)) => self.expr(x, later(dom, neg)),
                    Some(Else::Block(b)) => self.block(b, later(dom, neg)),
                    None => {}
                }
            }
            ExprKind::While { cond, body } => {
                let g = match &**cond {
                    Condition::Expr(c) => {
                        self.expr(c, dom);
                        self.conjunct_gate(c)
                    }
                    Condition::Let { value, .. } => {
                        self.expr(value, dom);
                        None
                    }
                };
                self.block(body, later(dom, g));
            }
            ExprKind::Try { body, catch } => {
                self.try_depth += 1;
                self.block(body, dom);
                self.try_depth -= 1;
                match catch {
                    Catch::Arms(arms) => self.arms(arms, dom),
                    Catch::Bind { body, .. } => self.block(body, dom),
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee, dom);
                self.arms(arms, dom);
            }
            ExprKind::Block(b) | ExprKind::Do(b) | ExprKind::Loop(b) => self.block(b, dom),
            ExprKind::For { iter, body, .. } => {
                self.expr(iter, dom);
                self.block(body, dom);
            }
            ExprKind::Repeat { count, body } => {
                self.expr(count, dom);
                self.block(body, dom);
            }
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => {
                self.expr(duration, dom);
                self.block(body, dom);
                if let Some(b) = else_ {
                    self.block(b, dom);
                }
            }
            ExprKind::With { config, body } => {
                self.fields(&config.fields, dom);
                self.block(body, dom);
            }
            ExprKind::FnExpr { params, body, .. } => {
                for p in params {
                    if let Some(x) = &p.default {
                        self.expr(x, dom);
                    }
                }
                self.block(body, dom);
            }
            ExprKind::Closure { body, .. } | ExprKind::Implicit { body, .. } => {
                self.expr(body, dom);
            }
            ExprKind::Paren(x)
            | ExprKind::Unary { operand: x, .. }
            | ExprKind::Member { object: x, .. }
            | ExprKind::Raise(x)
            | ExprKind::Propagate(x) => self.expr(x, dom),
            ExprKind::Return(x) | ExprKind::Break(x) => {
                if let Some(x) = x {
                    self.expr(x, dom);
                }
            }
            ExprKind::Binary { lhs, rhs, .. } => {
                self.expr(lhs, dom);
                self.expr(rhs, dom);
            }
            ExprKind::Index { object, index } => {
                self.expr(object, dom);
                self.expr(index, dom);
            }
            ExprKind::Call { callee, args, .. } => {
                self.expr(callee, dom);
                for a in args {
                    self.expr(&a.value, dom);
                }
            }
            ExprKind::WithOverride { call, config } => {
                self.expr(call, dom);
                self.fields(&config.fields, dom);
            }
            ExprKind::Tuple(xs) | ExprKind::Par(xs) | ExprKind::Race(xs) => {
                for x in xs {
                    self.expr(x, dom);
                }
            }
            ExprKind::List(items) => {
                for i in items {
                    self.expr(&i.expr, dom);
                }
            }
            ExprKind::Record(r) | ExprKind::Variant { fields: r, .. } => {
                self.fields(&r.fields, dom);
            }
            ExprKind::Comprehension { element, clauses } => {
                for c in clauses {
                    match &c.kind {
                        CompClauseKind::For { iter, .. } => self.expr(iter, dom),
                        CompClauseKind::If(x) => self.expr(x, dom),
                    }
                }
                self.expr(element, dom);
            }
            ExprKind::Lit(ast::Lit::Str(s)) => {
                for part in &s.parts {
                    if let ast::StrPart::Interp { expr, .. } = part {
                        self.expr(expr, dom);
                    }
                }
            }
            // Not walked: an effect inside a prompt body is never dominated.
            ExprKind::Prompt(_)
            | ExprKind::Error
            | ExprKind::Lit(_)
            | ExprKind::Name(_)
            | ExprKind::Continue
            | ExprKind::Placeholder
            | ExprKind::Receiver => {}
        }
    }

    fn arms(&mut self, arms: &[ast::Arm], dom: Option<usize>) {
        for a in arms {
            if let Some(g) = &a.guard {
                self.expr(g, dom);
            }
            self.expr(&a.body, dom);
        }
    }
}

/// The checked bindings of a module that may hide a pinned name: `(start, name)` sorted.
pub(super) fn bindings(table: &ModuleTable) -> Vec<(usize, String)> {
    let mut out: Vec<(usize, String)> = table
        .patterns
        .iter()
        .filter_map(|(k, p)| match p {
            PatRes::Bind(l) => table
                .locals
                .get(l.0 as usize)
                .map(|info| (k.start, info.name.clone())),
            PatRes::Variant(..) => None,
        })
        .collect();
    out.sort();
    out
}

/// Whether a binding of one of `names` starts in `from..to`: a name the check read may mean
/// something else at the effect.
pub(super) fn rebound(binds: &[(usize, String)], names: &[String], from: usize, to: usize) -> bool {
    let i = binds.partition_point(|(s, _)| *s < from);
    binds[i..]
        .iter()
        .take_while(|(s, _)| *s < to)
        .any(|(_, n)| names.contains(n))
}
