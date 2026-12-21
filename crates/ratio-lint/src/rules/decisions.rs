//! FM-8 gates expressed in user code.

use std::collections::{HashMap, HashSet};

use ratio_check::{EnumId, Key, LocalId, ModuleTable, PatRes, Res, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{
    Arm, BinaryOp, Block, Condition, Else, Expr, ExprKind, FieldInit, Item, ItemKind, Param,
    PatternKind, RecordLit, StmtKind, TypeKind, UnaryOp,
};

use super::Input;
use crate::visit::{self, Visit};

/// Finds stated field values in returned record literals and stated conditions that choose
/// distinct acceptance outcomes. A scorer's direct read of its `RunRecord.ok` is also a gate.
pub(super) fn decisions(input: &Input<'_>, item: &Item) -> Vec<Span> {
    let Some(table) = input.table else {
        return Vec::new();
    };
    let body = match &item.kind {
        ItemKind::Fn(decl) => &decl.body,
        ItemKind::Harness(decl) => &decl.body,
        _ => return Vec::new(),
    };
    let mut scan = Decisions {
        input,
        table,
        scorer_run: scorer_run(table, item),
        results: HashMap::new(),
        guarded_regions: HashSet::new(),
        guards: Vec::new(),
        loop_regions: HashMap::new(),
        loops: Vec::new(),
        spans: Vec::new(),
    };
    scan.block_result(body, false);
    visit::walk_block(&mut scan, body, 0);
    scan.spans
}

struct Decisions<'input, 'module> {
    input: &'input Input<'module>,
    table: &'module ModuleTable,
    scorer_run: Option<LocalId>,
    // Mark an expression only if its value flows to the item's output. The bit is a
    // stated choice of which value to return, independent of the field expression's flow.
    results: HashMap<Key, bool>,
    guarded_regions: HashSet<Key>,
    guards: Vec<Span>,
    loop_regions: HashMap<Key, Option<bool>>,
    loops: Vec<(Span, Option<bool>)>,
    spans: Vec<Span>,
}

impl Decisions<'_, '_> {
    fn stated(&self, span: Span) -> bool {
        self.table
            .stated
            .get(&Key::from(span))
            .is_some_and(|flow| flow.value)
    }

    fn bool_at(&self, span: Span) -> bool {
        self.table
            .type_at(span)
            .is_some_and(|ty| matches!(self.input.checked.types.get(ty), Ty::Bool))
    }

    // The checker records the operands of these condition forms individually.
    fn stated_condition(&self, condition: &Expr) -> bool {
        let mut pending = vec![condition];
        while let Some(expr) = pending.pop() {
            if self.stated(expr.span) {
                return true;
            }
            match &expr.kind {
                ExprKind::Paren(inner)
                | ExprKind::Unary {
                    op: UnaryOp::Not,
                    operand: inner,
                } => pending.push(inner),
                ExprKind::Binary {
                    op: BinaryOp::And | BinaryOp::Or,
                    lhs,
                    rhs,
                } => {
                    pending.push(rhs);
                    pending.push(lhs);
                }
                _ => {}
            }
        }
        false
    }

    fn record(&mut self, record: &RecordLit, chosen: bool) {
        for field in &record.fields {
            let (name, span) = match field {
                FieldInit::Field { name, value } => (name.name.as_str(), value.span),
                FieldInit::Shorthand(name) => (name.name.as_str(), name.span),
                FieldInit::Spread(_) => continue,
            };
            if matches!(name, "ok" | "pass" | "passed" | "accepted")
                && self.bool_at(span)
                && (chosen || self.stated(span))
            {
                self.spans.push(span);
            }
        }
    }

    fn block_result(&mut self, block: &Block, chosen: bool) {
        if let Some(tail) = tail(block) {
            self.results.insert(Key::from(tail.span), chosen);
        }
    }

    fn guard_region(&mut self, span: Span, stated: bool) {
        if stated {
            self.guarded_regions.insert(Key::from(span));
        }
    }

    fn enter_region(&mut self, span: Span) {
        while self
            .guards
            .last()
            .is_some_and(|&guard| !contains(guard, span))
        {
            self.guards.pop();
        }
        if self.guarded_regions.remove(&Key::from(span)) {
            self.guards.push(span);
        }
        while self.loops.last().is_some_and(|&(body, _)| !contains(body, span)) {
            self.loops.pop();
        }
        if let Some(result) = self.loop_regions.remove(&Key::from(span)) {
            self.loops.push((span, result));
        }
    }

    fn if_expr(
        &mut self,
        cond: &Condition,
        then: &Block,
        other: Option<&Else>,
        result: Option<bool>,
    ) {
        let expr = match cond {
            Condition::Expr(expr) => expr,
            Condition::Let { value, .. } => value,
        };
        let stated = self.stated_condition(expr);
        let other_value = match other {
            Some(Else::Block(block)) => tail(block),
            Some(Else::If(expr)) => Some(expr),
            None => None,
        };
        if stated && self.opposite(tail(then), other_value) {
            self.spans.push(expr.span);
        }
        self.guard_region(then.span, stated);
        if let Some(other) = other {
            let span = match other {
                Else::If(expr) => expr.span,
                Else::Block(block) => block.span,
            };
            self.guard_region(span, stated);
        }
        if let Some(chosen) = result {
            let then_value = tail(then);
            let selects =
                stated && then_value.is_none_or(yields) && other_value.is_none_or(yields);
            for value in then_value.into_iter().chain(other_value) {
                self.results.insert(Key::from(value.span), chosen || selects);
            }
        }
    }

    fn match_expr(&mut self, scrutinee: &Expr, arms: &[Arm], result: Option<bool>) {
        let selects_arm = arms.len() > 1 && self.stated(scrutinee.span);
        let mut first_outcome = None;
        let mut opposite_outcomes = false;
        let multiple_values = arms.iter().filter(|arm| yields(&arm.body)).take(2).count() == 2;
        for arm in arms {
            if let Some(found) = self.outcome(Some(&arm.body)) {
                let first = *first_outcome.get_or_insert(found);
                opposite_outcomes |= first.0 == found.0 && first.1 != found.1;
            }
            let stated_guard = arm
                .guard
                .as_ref()
                .is_some_and(|guard| self.stated_condition(guard));
            let selects = selects_arm || stated_guard;
            self.guard_region(arm.body.span, selects);
            if let Some(chosen) = result {
                self.results.insert(
                    Key::from(arm.body.span),
                    chosen || (multiple_values && selects),
                );
            }
        }
        if selects_arm && opposite_outcomes {
            self.spans.push(scrutinee.span);
        }
        // A guarded arm followed by an unguarded catch-all can explicitly select
        // the opposite outcome even when the scrutinee itself is computed.
        if let [first, fallback] = arms
            && let Some(guard) = &first.guard
            && fallback.guard.is_none()
            && (matches!(&fallback.pattern.kind, PatternKind::Wildcard)
                || matches!(
                    self.table.patterns.get(&Key::from(fallback.pattern.span)),
                    Some(PatRes::Bind(_))
                ))
            && self.stated_condition(guard)
            && opposite_outcomes
        {
            self.spans.push(guard.span);
        }
    }

    fn opposite(&self, left: Option<&Expr>, right: Option<&Expr>) -> bool {
        match (self.outcome(left), self.outcome(right)) {
            (Some((left_enum, left_outcome)), Some((right_enum, right_outcome))) => {
                left_enum == right_enum && left_outcome != right_outcome
            }
            _ => false,
        }
    }

    // Unit and payload constructors both resolve to variants. Require the alternatives
    // to be variants of the same enum. Calls and ordinary Boolean alternatives have no
    // semantics here based on their names alone.
    fn outcome(&self, mut expr: Option<&Expr>) -> Option<(EnumId, Outcome)> {
        while let Some(value) = expr {
            match &value.kind {
                ExprKind::Paren(inner)
                | ExprKind::Return(Some(inner))
                | ExprKind::Break(Some(inner)) => expr = Some(inner),
                ExprKind::Block(block) | ExprKind::Do(block) => expr = tail(block),
                _ => {
                    let Res::Variant(id, index) = self.table.res.get(&Key::from(value.span))? else {
                        return None;
                    };
                    let enum_def = self.input.checked.types.enum_def(*id);
                    let variant = enum_def.variants.get(*index)?;
                    let outcome = match variant.name.as_str() {
                        "accept" | "Accept" | "accepted" | "Accepted" => Outcome::Accept,
                        "retry" | "Retry" | "escalate" | "Escalate" => Outcome::RetryOrEscalate,
                        _ => return None,
                    };
                    return Some((*id, outcome));
                }
            }
        }
        None
    }

    fn read_scorer_ok(&mut self, expr: &Expr, object: &Expr) {
        if let Some(run) = self.scorer_run
            && self.table.res.get(&Key::from(bare(object).span)) == Some(&Res::Local(run))
            && self.bool_at(expr.span)
            && self.stated(expr.span)
        {
            self.spans.push(expr.span);
        }
    }

    fn result_expr(&mut self, expr: &Expr, result: Option<bool>) {
        let Some(chosen) = result else {
            return;
        };
        match &expr.kind {
            ExprKind::Record(record) => self.record(record, chosen),
            ExprKind::Paren(inner) => {
                self.results.insert(Key::from(inner.span), chosen);
            }
            ExprKind::Block(block) | ExprKind::Do(block) | ExprKind::With { body: block, .. } => {
                self.block_result(block, chosen);
            }
            _ => {}
        }
    }
}

impl Visit for Decisions<'_, '_> {
    fn block(&mut self, block: &Block) {
        self.enter_region(block.span);
    }

    fn expr(&mut self, expr: &Expr) -> bool {
        self.enter_region(expr.span);
        let result = self.results.remove(&Key::from(expr.span));
        match &expr.kind {
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => {
                return false;
            }
            ExprKind::If { cond, then, else_ } => self.if_expr(cond, then, else_.as_deref(), result),
            ExprKind::Match { scrutinee, arms } => self.match_expr(scrutinee, arms, result),
            ExprKind::Member { object, name, .. } if name.name == "ok" => {
                self.read_scorer_ok(expr, object);
            }
            ExprKind::Return(Some(value)) => {
                self.results
                    .insert(Key::from(value.span), !self.guards.is_empty());
            }
            ExprKind::Break(Some(value)) => {
                if let Some((_, Some(chosen))) = self.loops.last() {
                    self.results
                        .insert(Key::from(value.span), *chosen || !self.guards.is_empty());
                }
            }
            ExprKind::Loop(body) => {
                self.loop_regions.insert(Key::from(body.span), result);
            }
            ExprKind::For { body, .. }
            | ExprKind::While { body, .. }
            | ExprKind::Repeat { body, .. } => {
                self.loop_regions.insert(Key::from(body.span), None);
            }
            _ => self.result_expr(expr, result),
        }
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Accept,
    RetryOrEscalate,
}

fn bare(mut expr: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &expr.kind {
        expr = inner;
    }
    expr
}

fn yields(expr: &Expr) -> bool {
    let mut expr = expr;
    loop {
        match &expr.kind {
            ExprKind::Paren(inner) => expr = inner,
            ExprKind::Block(block) | ExprKind::Do(block) => {
                let Some(last) = tail(block) else {
                    return true;
                };
                expr = last;
            }
            ExprKind::Return(_) | ExprKind::Raise(_) | ExprKind::Break(_) | ExprKind::Continue => {
                return false;
            }
            _ => return true,
        }
    }
}

fn tail(block: &Block) -> Option<&Expr> {
    let StmtKind::Expr(expr) = &block.stmts.last()?.kind else {
        return None;
    };
    Some(expr)
}

fn contains(outer: Span, inner: Span) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

// Use the same scorer signature and resolved parameter as the checker's stated analysis.
fn scorer_run(table: &ModuleTable, item: &Item) -> Option<LocalId> {
    let ItemKind::Fn(decl) = &item.kind else {
        return None;
    };
    let [task, run] = decl.params.as_slice() else {
        return None;
    };
    if !item.public || !named_type(task, "EvalTask") || !named_type(run, "RunRecord") {
        return None;
    }
    match table.patterns.get(&Key::from(run.name.span)) {
        Some(PatRes::Bind(id)) => Some(*id),
        _ => None,
    }
}

fn named_type(param: &Param, name: &str) -> bool {
    matches!(&param.ty.kind, TypeKind::Named { path, args }
        if args.is_empty() && matches!(path.as_slice(), [part] if part.name == name))
}
