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
//! At a call site, every operand of the effect (its arguments, and a pipe's left side) must be
//! a value its dominating gate read (a pinned path, a part or a field of one, from the same
//! local; or a pinned literal) or have a type that holds no text, and at least one must be a
//! value the gate read. This ties the effect to the checked values, so a
//! fresh name, another parameter, a loop over other values or an escaping closure is not
//! dominated.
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

use crate::tables::{ArgSource, Key, LocalId, ModuleTable, PatRes, Res};
use crate::types::{Ty, Types};

use super::decl::{Ob, canon_arg, root_name};

/// One pinned argument as a gate read it: a path (a root local and its field names) or a
/// literal's canonical form.
enum Pin {
    Path(LocalId, Vec<String>),
    Lit(String),
}

/// A gate: where its check call ends, and its pinned arguments in the obligation's order.
pub(super) struct Gate {
    end: usize,
    pins: Vec<Pin>,
}

/// How a call's parameters stand to an obligation, by parameter index: which decide what the
/// effect does, and the pinned argument each must be (its role, R-HL/R6 N4); `None` for a
/// parameter with no role.
pub(super) struct Plan {
    pub(super) deciding: Vec<bool>,
    pub(super) roles: Vec<Option<usize>>,
}

/// How an operand of an effect stands to its dominating gate.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tie {
    /// A pinned path, a part of one (the record holding a checked field) or a field of one, or a
    /// pinned literal: a value the check read.
    Tied,
    /// A value whose type holds no text: it needs no tie, but it cannot tie the effect either.
    Free,
    /// Anything else.
    Untied,
}

/// The path an expression reads: its root local and its field names, for a name or a field
/// path of one.
fn path_of(table: &ModuleTable, e: &Expr) -> Option<(LocalId, Vec<String>)> {
    match &bare(e).kind {
        ExprKind::Name(_) => match table.res.get(&Key::from(bare(e).span)) {
            Some(Res::Local(l)) => Some((*l, Vec::new())),
            _ => None,
        },
        ExprKind::Member {
            object,
            name,
            optional: false,
        } => {
            let (root, mut fields) = path_of(table, object)?;
            fields.push(name.name.clone());
            Some((root, fields))
        }
        _ => None,
    }
}

/// One walk of one item for one obligation.
pub(super) struct Walk<'a> {
    pub(super) table: &'a ModuleTable,
    types: &'a Types,
    /// For each call of a declaration, by the call's span: which of the callee's parameters
    /// decide what the effect does, and the role each must fill.
    plans: &'a HashMap<Key, Plan>,
    pub(super) ob: &'a Ob,
    /// Every gate found, by index; a dominator is an index into it.
    gate_list: Vec<Gate>,
    /// Locals bound by `let ok = check(args)`, with their gate.
    gates: HashMap<LocalId, usize>,
    /// For each call reached, by its callee's and its own span: whether every operand is a
    /// value its dominating gate checked (a pinned root or a field path of one, a pinned
    /// literal) or a value with no text (RR6-O3: the effect acts on what was checked).
    pub(super) tied: HashMap<Key, bool>,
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

impl<'a> Walk<'a> {
    pub(super) fn new(
        table: &'a ModuleTable,
        types: &'a Types,
        plans: &'a HashMap<Key, Plan>,
        ob: &'a Ob,
    ) -> Self {
        Walk {
            table,
            types,
            plans,
            ob,
            gate_list: Vec::new(),
            gates: HashMap::new(),
            tied: HashMap::new(),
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

    /// The later of two dominators (the one whose check call ends later).
    fn later(&self, a: Option<usize>, b: Option<usize>) -> Option<usize> {
        match (a, b) {
            (Some(x), Some(y)) => {
                if self.gate_list[y].end > self.gate_list[x].end {
                    Some(y)
                } else {
                    Some(x)
                }
            }
            (x, None) => x,
            (None, y) => y,
        }
    }

    /// The gate `e` is if it is a call of the check with its pinned arguments, each rooted at an
    /// immutable local; records the near misses.
    fn is_check_call(&mut self, e: &Expr) -> Option<Gate> {
        let ExprKind::Call { callee, args, .. } = &bare(e).kind else {
            return None;
        };
        let target = self.table.res.get(&Key::from(callee.span));
        if !matches!(target, Some(Res::Item(r)) if *r == self.ob.check) {
            return None;
        }
        let mut gate = Gate {
            end: bare(e).span.end,
            pins: Vec::new(),
        };
        let mut pinned = args.len() == self.ob.args.len();
        for (a, p) in args.iter().zip(&self.ob.args) {
            if a.name.is_some() || canon_arg(&a.value).as_deref() != Some(p.as_str()) {
                pinned = false;
                continue;
            }
            if root_name(&a.value).is_none() {
                gate.pins.push(Pin::Lit(p.clone()));
                continue;
            }
            match path_of(self.table, &a.value) {
                Some((l, fields))
                    if self
                        .table
                        .locals
                        .get(l.0 as usize)
                        .is_some_and(|info| !info.mutable) =>
                {
                    gate.pins.push(Pin::Path(l, fields));
                }
                _ => pinned = false,
            }
        }
        if !pinned {
            self.unpinned.push(e.span);
            return None;
        }
        Some(gate)
    }

    /// The gate `e` is, if it is one (outside any `try` body).
    fn gate(&mut self, e: &Expr) -> Option<usize> {
        let e = bare(e);
        if let ExprKind::Name(_) = &e.kind
            && let Some(Res::Local(l)) = self.table.res.get(&Key::from(e.span))
        {
            return self.gates.get(l).copied();
        }
        let g = self.is_check_call(e)?;
        if self.try_depth > 0 {
            self.in_handler.push(e.span);
            return None;
        }
        self.gate_list.push(g);
        Some(self.gate_list.len() - 1)
    }

    /// How operand `o` of an effect stands to gate `g`. A path is tied when it equals a pinned
    /// path, is a part of one (the record that holds a checked field, as Apparitor dispatches
    /// the call whose name it checked) or a field of one; a sibling field of a checked one is
    /// not.
    fn tie(&self, o: &Expr, g: usize) -> (Tie, Vec<usize>) {
        let o = bare(o);
        let gate = &self.gate_list[g];
        let path = path_of(self.table, o);
        let lit = if root_name(o).is_none() {
            canon_arg(o)
        } else {
            None
        };
        let pins: Vec<usize> = gate
            .pins
            .iter()
            .enumerate()
            .filter(|(_, pin)| match (pin, &path, &lit) {
                (Pin::Path(pl, pf), Some((l, fields)), _) => {
                    pl == l && (pf.starts_with(fields) || fields.starts_with(pf))
                }
                (Pin::Lit(c), None, Some(canon)) => c == canon,
                _ => false,
            })
            .map(|(i, _)| i)
            .collect();
        if !pins.is_empty() {
            (Tie::Tied, pins)
        } else if self.data_free(o) {
            (Tie::Free, pins)
        } else {
            (Tie::Untied, pins)
        }
    }

    /// Whether `o`'s type holds no text at all (a number, a flag, a duration, a handle).
    fn data_free(&self, o: &Expr) -> bool {
        self.table
            .types
            .get(&Key::from(o.span))
            .is_some_and(|t| data_free_type(self.types, *t))
    }

    /// For each operand, the parameter it fills, with the call's plan; `None` with no callee
    /// (a function or harness value).
    fn operand_params(
        &self,
        call_keys: &[Key],
        receiver: Option<&Expr>,
        args: &[&Expr],
    ) -> Option<(Vec<Option<usize>>, &Plan)> {
        let (info, plan) = call_keys.iter().find_map(|k| {
            let info = self.table.calls.get(k)?;
            info.callee?;
            Some((info, self.plans.get(k)?))
        })?;
        let fills = |source: ArgSource| info.args.iter().position(|a| *a == source);
        let mut out = Vec::new();
        if receiver.is_some() {
            out.push(fills(ArgSource::Receiver));
        }
        for j in 0..args.len() {
            out.push(fills(ArgSource::Arg(j)));
        }
        Some((out, plan))
    }

    /// Records whether a call's operands are tied to its dominating gate.
    ///
    /// With a known callee, each operand that fills a parameter with a role (a pinned argument
    /// it must be) must be that pinned argument, and at least one must be (N4: `write_file(change,
    /// file)` after a check of `(file, change)` is refused); an operand of a deciding parameter
    /// with no role must hold no text (N5); a parameter that decides nothing takes anything. A role comes from the obligation's kind
    /// (`write_file(path: file, content: change)`), or else the deciding parameters take the
    /// pinned arguments in order. A checked value passed for a parameter that decides nothing (a
    /// step limit) ties nothing (N3), and operands with no text never tie on their own (N1).
    ///
    /// With no callee, no operand may be untied and at least one tied operand must hold text.
    fn record_tied(
        &mut self,
        keys: &[Key],
        receiver: Option<&Expr>,
        args: &[&Expr],
        dom: Option<usize>,
    ) {
        let operands: Vec<&Expr> = receiver.into_iter().chain(args.iter().copied()).collect();
        let ok = dom.is_some_and(|g| {
            let ties: Vec<(Tie, Vec<usize>)> = operands.iter().map(|o| self.tie(o, g)).collect();
            match self.operand_params(keys, receiver, args) {
                Some((params, plan)) => {
                    let mut role_met = false;
                    for ((tie, pins), param) in ties.iter().zip(&params) {
                        let role = param.and_then(|i| plan.roles.get(i).copied().flatten());
                        let deciding =
                            param.is_none_or(|i| plan.deciding.get(i).copied().unwrap_or(true));
                        match role {
                            Some(pin) if pins.contains(&pin) => role_met = true,
                            Some(_) => return false,
                            // A deciding parameter with no role takes only a value with no text
                            // (N5): a checked value there would be one in the wrong role.
                            None if deciding && *tie != Tie::Free => return false,
                            None => {}
                        }
                    }
                    role_met
                }
                None => {
                    !ties.iter().any(|(t, _)| *t == Tie::Untied)
                        && operands
                            .iter()
                            .zip(&ties)
                            .any(|(o, (t, _))| *t == Tie::Tied && !self.data_free(o))
                }
            }
        });
        for k in keys {
            self.tied.insert(*k, ok);
        }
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
            return self.later(a, b);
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
                        && let Some(g) = self.is_check_call(value)
                    {
                        if self.try_depth > 0 {
                            self.in_handler.push(value.span);
                        } else {
                            self.gate_list.push(g);
                            self.gates.insert(*l, self.gate_list.len() - 1);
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
                    dom = self.later(dom, exit);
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
                self.block(then, self.later(dom, g));
                match else_.as_deref() {
                    Some(Else::If(x)) => self.expr(x, self.later(dom, neg)),
                    Some(Else::Block(b)) => self.block(b, self.later(dom, neg)),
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
                self.block(body, self.later(dom, g));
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
            ExprKind::Binary { op, lhs, rhs } => {
                self.expr(lhs, dom);
                self.expr(rhs, dom);
                // `x |> f(a)` is `f(x, a)`: the piped value is an operand too.
                if *op == ast::BinaryOp::Pipe
                    && let ExprKind::Call { callee, args, .. } = &bare(rhs).kind
                {
                    let operands: Vec<&Expr> = args.iter().map(|a| &a.value).collect();
                    self.record_tied(
                        &[
                            Key::from(rhs.span),
                            Key::from(e.span),
                            Key::from(callee.span),
                        ],
                        Some(lhs),
                        &operands,
                        dom,
                    );
                }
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
                let operands: Vec<&Expr> = args.iter().map(|a| &a.value).collect();
                self.record_tied(
                    &[Key::from(e.span), Key::from(callee.span)],
                    None,
                    &operands,
                    dom,
                );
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

/// Whether type `t` holds no text and cannot widen an effect (a number, a flag, a duration, a
/// handle); exactly the types [`super::DATA_FREE_TYPES`] names, which a test pins. A handle
/// (a `Conversation`, a process) is accepted untied: the residual spec 07 records.
pub(super) fn data_free_type(types: &Types, mut t: crate::types::TypeId) -> bool {
    for _ in 0..16 {
        match types.get(t) {
            Ty::Var(v) => match types.vars.get(v.0 as usize).and_then(|s| s.binding) {
                Some(b) => t = b,
                None => return false,
            },
            Ty::Unit
            | Ty::Never
            | Ty::Bool
            | Ty::Int
            | Ty::Float
            | Ty::Duration
            | Ty::Money
            | Ty::Range
            | Ty::Handle(_) => return true,
            Ty::Option(inner) => t = *inner,
            _ => return false,
        }
    }
    false
}

/// Whether type `t` is an enum of unit variants (an option word such as `access: write` or a
/// test format). It holds no text, but it can widen what an effect does, so it is never free
/// for a tie: it only stays out of the count that decides whether the default order of roles
/// applies (N7).
pub(super) fn unit_enum_type(types: &Types, mut t: crate::types::TypeId) -> bool {
    for _ in 0..16 {
        match types.get(t) {
            Ty::Var(v) => match types.vars.get(v.0 as usize).and_then(|s| s.binding) {
                Some(b) => t = b,
                None => return false,
            },
            Ty::Enum(id, _) => return types.enum_def(*id).unit_only(),
            Ty::Option(inner) => t = *inner,
            _ => return false,
        }
    }
    false
}
