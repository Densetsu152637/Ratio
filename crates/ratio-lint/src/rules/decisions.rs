//! FM-8 gates expressed in user code.

use std::collections::{HashMap, HashSet};

use ratio_check::{EnumId, Key, LocalId, ModuleTable, PatRes, Res, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{
    Arm, BinaryOp, Block, Catch, Condition, Else, Expr, ExprKind, FieldInit, Item, ItemKind, Param,
    PatternKind, RecordLit, StmtKind, TypeKind, UnaryOp,
};

use super::{Input, MAX_WORK};
use crate::visit::{self, Visit};

/// Finds stated field values in returned records and stated conditions that choose
/// distinct acceptance outcomes. A scorer's direct read of its `RunRecord.ok` is also a gate.
pub(super) fn decisions(input: &Input<'_>, item: &Item, work: &mut u64) -> Vec<Span> {
    if *work > MAX_WORK {
        return Vec::new();
    }
    let Some(table) = input.table else {
        return Vec::new();
    };
    let (body, bindings) = match &item.kind {
        ItemKind::Fn(decl) => (&decl.body, decl.where_.as_ref()),
        ItemKind::Harness(decl) => (&decl.body, decl.where_.as_ref()),
        _ => return Vec::new(),
    };
    let mut scan = Decisions {
        input,
        table,
        scorer_run: scorer_run(table, item),
        work,
        returned: Vec::new(),
        sources: HashMap::new(),
        initializers: HashMap::new(),
        decision_sites: HashMap::new(),
        callables: Vec::new(),
        blocks: Vec::new(),
        alternate_values: HashSet::new(),
        dead_values: HashSet::new(),
        loop_regions: HashMap::new(),
        loops: Vec::new(),
        spans: Vec::new(),
    };
    scan.returned
        .extend(tail(body).map(|expr| (Link::new(expr, false), FIELD_BITS | BRANCH_DECISIONS)));
    if let Some(bindings) = bindings {
        visit::walk_block(&mut scan, bindings, 0);
    }
    visit::walk_block(&mut scan, body, 0);
    scan.trace_returns();
    if *scan.work > MAX_WORK {
        return Vec::new();
    }
    scan.spans
}

struct Decisions<'input, 'module, 'budget> {
    input: &'input Input<'module>,
    table: &'module ModuleTable,
    scorer_run: Option<LocalId>,
    work: &'budget mut u64,
    returned: Vec<(Link, u8)>,
    // Graph edges record where each returned record could have come from, without
    // treating other local records as verdicts.
    sources: HashMap<Key, Source>,
    initializers: HashMap<LocalId, Key>,
    decision_sites: HashMap<Key, Vec<Span>>,
    callables: Vec<Span>,
    blocks: Vec<BlockFlow>,
    alternate_values: HashSet<Key>,
    dead_values: HashSet<Key>,
    loop_regions: HashMap<Key, Option<Key>>,
    loops: Vec<(Span, Option<Key>)>,
    spans: Vec<Span>,
}

// Separate the choice of reaching the current statement from the choice of
// reaching its later siblings. A return or break inside a statement can affect the latter.
struct BlockFlow {
    span: Span,
    alternate: bool,
    later_alternate: bool,
    reaches_statement: bool,
    statement_diverges: bool,
}

const FIELDS: [&str; 4] = ["ok", "pass", "passed", "accepted"];
const BRANCH_DECISIONS: u8 = 1 << FIELDS.len();
const FIELD_BITS: u8 = BRANCH_DECISIONS - 1;

#[derive(Clone, Copy)]
struct Link {
    target: Key,
    chosen: bool,
}

impl Link {
    fn new(expr: &Expr, chosen: bool) -> Self {
        Self {
            target: Key::from(expr.span),
            chosen,
        }
    }
}

enum Source {
    Paths(Vec<Link>),
    Local(LocalId),
    Literal {
        fields: [Option<Span>; FIELDS.len()],
        written: u8,
        spread: Option<Key>,
    },
}

impl Decisions<'_, '_, '_> {
    fn stated(&self, span: Span) -> bool {
        self.table
            .stated
            .get(&Key::from(span))
            .is_some_and(|flow| flow.value)
    }

    fn stated_selection(&self, key: Key) -> bool {
        self.table.stated_selections.contains(&key)
    }

    fn bool_at(&self, span: Span) -> bool {
        self.table
            .type_at(span)
            .is_some_and(|ty| matches!(self.input.checked.types.get(ty), Ty::Bool))
    }

    // The checker records the operands of these condition forms individually.
    fn stated_condition(&mut self, condition: &Expr) -> bool {
        let mut pending = vec![condition];
        while let Some(expr) = pending.pop() {
            if !charge(self.work, 1) {
                return false;
            }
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

    fn record_source(&mut self, record: &RecordLit) -> Source {
        let mut fields = [None; FIELDS.len()];
        let mut written = 0;
        let mut spread = None;
        if charge(self.work, record.fields.len() as u64) {
            for field in &record.fields {
                let (name, span) = match field {
                    FieldInit::Field { name, value } => (name.name.as_str(), value.span),
                    FieldInit::Shorthand(name) => (name.name.as_str(), name.span),
                    FieldInit::Spread(base) => {
                        spread = Some(Key::from(base.span));
                        continue;
                    }
                };
                if let Some(index) = FIELDS.iter().position(|&field| field == name) {
                    // Explicit fields override spread fields in either source order.
                    written |= 1 << index;
                    fields[index] = self.bool_at(span).then_some(span);
                }
            }
        }
        Source::Literal {
            fields,
            written,
            spread,
        }
    }

    fn enter_region(&mut self, span: Span) {
        while self
            .blocks
            .last()
            .is_some_and(|block| !contains(block.span, span))
        {
            self.blocks.pop();
        }
        while self
            .callables
            .last()
            .is_some_and(|&body| !contains(body, span))
        {
            self.callables.pop();
        }
        while self
            .loops
            .last()
            .is_some_and(|&(body, _)| !contains(body, span))
        {
            self.loops.pop();
        }
        if let Some(result) = self.loop_regions.remove(&Key::from(span)) {
            self.loops.push((span, result));
        }
    }

    fn begins_alternate(&self) -> bool {
        self.blocks
            .last()
            .is_some_and(|block| block.alternate && self.own_region(block.span))
    }

    fn reachable(&self) -> bool {
        self.blocks
            .last()
            .is_none_or(|block| block.reaches_statement)
    }

    fn select_fallthrough(&mut self, boundary: Option<Span>) {
        for block in self.blocks.iter_mut().rev() {
            if boundary.is_some_and(|scope| !contains(scope, block.span)) || !charge(self.work, 1) {
                break;
            }
            if block.reaches_statement && !block.statement_diverges {
                block.later_alternate = true;
            }
        }
    }

    fn branch_condition(&mut self, cond: &Condition) -> Option<Span> {
        let expr = match cond {
            Condition::Expr(expr) => expr,
            Condition::Let { value, .. } if !self.exempt_choice(value) => value,
            Condition::Let { .. } => return None,
        };
        self.stated_condition(expr).then_some(expr.span)
    }

    fn exempt_choice(&self, expr: &Expr) -> bool {
        self.table.exempt_choices.contains(&Key::from(expr.span))
    }

    fn if_expr(
        &mut self,
        key: Key,
        cond: &Condition,
        then: &Block,
        other: Option<&Else>,
    ) -> Source {
        let condition = self.branch_condition(cond);
        let stated = condition.is_some();
        let other_value = match other {
            Some(Else::Block(block)) => tail(block),
            Some(Else::If(expr)) => Some(expr),
            None => None,
        };
        let then_value = tail(then);
        if let Some(span) = condition
            && self.opposite(then_value, other_value)
        {
            let exit = corresponding_exit(then_value.into_iter().chain(other_value));
            self.note_decision(key, span, exit);
        }
        let selects = stated && then_value.is_none_or(yields) && other_value.is_none_or(yields);
        Source::Paths(
            then_value
                .into_iter()
                .chain(other_value)
                .map(|value| Link::new(value, selects))
                .collect(),
        )
    }

    fn match_expr(&mut self, key: Key, scrutinee: &Expr, arms: &[Arm]) -> Source {
        if !charge(self.work, arms.len() as u64) {
            return Source::Paths(Vec::new());
        }
        let selects_arm =
            arms.len() > 1 && self.stated(scrutinee.span) && !self.exempt_choice(scrutinee);
        let mut paths = Vec::with_capacity(arms.len());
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
            paths.push(Link::new(&arm.body, multiple_values && selects));
        }
        let exit = if opposite_outcomes {
            corresponding_exit(arms.iter().map(|arm| &arm.body))
        } else {
            None
        };
        if selects_arm && opposite_outcomes {
            self.note_decision(key, scrutinee.span, exit);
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
            self.note_decision(key, guard.span, exit);
        }
        Source::Paths(paths)
    }

    fn note_decision(&mut self, key: Key, span: Span, exit: Option<Exit>) {
        // Pure variant values matter only when their result is used. Explicit returns
        // already leave the callable; explicit breaks use the enclosing loop's result.
        let result = match exit {
            Some(Exit::Return) => {
                self.spans.push(span);
                return;
            }
            Some(Exit::Break) => self.active_loop().map_or(key, |(_, target)| target),
            None => key,
        };
        self.decision_sites.entry(result).or_default().push(span);
    }

    fn opposite(&mut self, left: Option<&Expr>, right: Option<&Expr>) -> bool {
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
    fn outcome(&mut self, mut expr: Option<&Expr>) -> Option<(EnumId, Outcome)> {
        while let Some(value) = expr {
            if !charge(self.work, 1) {
                return None;
            }
            match &value.kind {
                ExprKind::Paren(inner)
                | ExprKind::Return(Some(inner))
                | ExprKind::Break(Some(inner)) => expr = Some(inner),
                ExprKind::Block(block) | ExprKind::Do(block) => expr = tail(block),
                _ => {
                    let Res::Variant(id, index) = self.table.res.get(&Key::from(value.span))?
                    else {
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

    fn early_decision(&mut self, block: &Block) {
        let [.., early, last] = block.stmts.as_slice() else {
            return;
        };
        let (StmtKind::Expr(early), StmtKind::Expr(alternative)) = (&early.kind, &last.kind) else {
            return;
        };
        let ExprKind::If {
            cond,
            then,
            else_: None,
        } = &bare(early).kind
        else {
            return;
        };
        if let Some((Exit::Return, returned)) = tail(then).and_then(explicit_exit)
            && self.opposite(Some(returned), Some(alternative))
            && let Some(span) = self.branch_condition(cond)
        {
            self.note_decision(Key::from(alternative.span), span, None);
        }
    }

    fn trace_returns(&mut self) {
        if *self.work > MAX_WORK {
            return;
        }
        let mut visited = HashMap::<(Key, bool), u8>::new();
        let mut pending = std::mem::take(&mut self.returned);
        while let Some((link, demand)) = pending.pop() {
            if !charge(self.work, 1) {
                return;
            }
            // Some paths were registered before the syntax walk reached a block's tail.
            if self.dead_values.contains(&link.target) {
                continue;
            }
            let link = Link {
                chosen: link.chosen || self.alternate_values.contains(&link.target),
                ..link
            };
            // Each field and choice bit traverses a shared origin at most once.
            let seen = visited.entry((link.target, link.chosen)).or_default();
            let needed = demand & !*seen;
            if needed == 0 {
                continue;
            }
            *seen |= needed;
            if needed & BRANCH_DECISIONS != 0
                && let Some(spans) = self.decision_sites.get(&link.target)
            {
                self.spans.extend(spans);
            }
            self.trace_source(link, needed, &mut pending);
        }
    }

    fn trace_source(&mut self, link: Link, needed: u8, pending: &mut Vec<(Link, u8)>) {
        match self.sources.get(&link.target) {
            Some(Source::Paths(paths)) if charge(self.work, paths.len() as u64) => {
                pending.extend(paths.iter().map(|&path| {
                    let chosen = link.chosen || path.chosen;
                    (Link { chosen, ..path }, needed)
                }));
            }
            Some(Source::Local(local)) => {
                if let Some(&target) = self.initializers.get(local) {
                    pending.push((Link { target, ..link }, needed));
                }
            }
            Some(Source::Literal {
                fields,
                written,
                spread,
            }) => {
                for (index, field) in fields.iter().enumerate() {
                    if needed & (1 << index) != 0
                        && let Some(span) = *field
                        && (link.chosen || self.stated(span))
                    {
                        self.spans.push(span);
                    }
                }
                let inherited = needed & FIELD_BITS & !*written;
                if inherited != 0
                    && let Some(target) = *spread
                {
                    pending.push((Link { target, ..link }, inherited));
                }
            }
            Some(Source::Paths(_)) | None => {}
        }
    }

    fn own_region(&self, span: Span) -> bool {
        self.callables
            .last()
            .is_none_or(|&callable| contains(callable, span) && callable != span)
    }

    fn source(&mut self, expr: &Expr) -> Option<Source> {
        let key = Key::from(expr.span);
        let source = match &expr.kind {
            ExprKind::Record(record)
                if self.table.type_at(expr.span).is_some_and(|ty| {
                    matches!(self.input.checked.types.get(ty), Ty::Record(_))
                }) =>
            {
                self.record_source(record)
            }
            ExprKind::Name(_) => {
                let Res::Local(local) = self.table.res.get(&Key::from(expr.span))? else {
                    return None;
                };
                Source::Local(*local)
            }
            ExprKind::Paren(inner) => Source::Paths(vec![Link::new(inner, false)]),
            ExprKind::Block(block) | ExprKind::Do(block) | ExprKind::With { body: block, .. } => {
                Source::Paths(
                    tail(block)
                        .into_iter()
                        .map(|value| Link::new(value, false))
                        .collect(),
                )
            }
            ExprKind::If { cond, then, else_ } => self.if_expr(key, cond, then, else_.as_deref()),
            ExprKind::Match { scrutinee, arms } => self.match_expr(key, scrutinee, arms),
            ExprKind::Try { body, catch } => {
                self.try_source(body, catch, self.stated_selection(key))
            }
            ExprKind::WithTimeout { body, else_, .. } => Source::Paths(
                tail(body)
                    .into_iter()
                    .chain(else_.as_ref().and_then(tail))
                    .map(|value| Link::new(value, false))
                    .collect(),
            ),
            _ => return None,
        };
        Some(source)
    }

    fn try_source(&mut self, body: &Block, catch: &Catch, chosen: bool) -> Source {
        let mut paths: Vec<_> = tail(body)
            .into_iter()
            .map(|value| Link::new(value, chosen))
            .collect();
        match catch {
            Catch::Bind { body, .. } => {
                paths.extend(tail(body).map(|value| Link::new(value, chosen)));
            }
            Catch::Arms(arms) if charge(self.work, arms.len() as u64) => {
                paths.extend(arms.iter().map(|arm| Link::new(&arm.body, chosen)));
            }
            Catch::Arms(_) => {}
        }
        Source::Paths(paths)
    }

    fn active_loop(&self) -> Option<(Span, Key)> {
        let &(body, target) = self.loops.last()?;
        self.own_region(body).then_some((body, target?))
    }

    fn break_value(&mut self, key: Key, value: &Expr) {
        if let Some((body, target)) = self.active_loop() {
            let exits_on_stated_choice = self.stated_selection(key);
            let chosen = exits_on_stated_choice || self.begins_alternate();
            if exits_on_stated_choice {
                self.select_fallthrough(Some(body));
            }
            let edge = Link::new(value, chosen);
            if let Some(Source::Paths(paths)) = self.sources.get_mut(&target) {
                paths.push(edge);
            }
        }
    }
}

impl Visit for Decisions<'_, '_, '_> {
    fn block(&mut self, block: &Block) {
        self.enter_region(block.span);
        let alternate = self.begins_alternate();
        let reachable = self.reachable();
        self.blocks.push(BlockFlow {
            span: block.span,
            alternate,
            later_alternate: alternate,
            reaches_statement: reachable,
            statement_diverges: false,
        });
        if charge(self.work, 1) && reachable {
            self.early_decision(block);
        }
    }

    fn stmt(&mut self, stmt: &ratio_syntax::ast::Stmt) {
        if !charge(self.work, 1) {
            return;
        }
        self.enter_region(stmt.span);
        let expr = match &stmt.kind {
            StmtKind::Expr(expr) => Some(expr),
            _ => None,
        };
        let evaluated_value = match &stmt.kind {
            StmtKind::Let { value, .. }
            | StmtKind::Var { value, .. }
            | StmtKind::Assign { value, .. }
            | StmtKind::Bind { value, .. } => Some(value),
            _ => expr,
        };
        let diverges = evaluated_value
            .and_then(|expr| self.table.type_at(expr.span))
            .is_some_and(|ty| matches!(self.input.checked.types.get(ty), Ty::Never));
        if let Some(block) = self.blocks.last_mut() {
            block.reaches_statement &= !block.statement_diverges;
            if !block.reaches_statement {
                return;
            }
            block.alternate = block.later_alternate;
            block.statement_diverges = diverges;
            if block.alternate
                && let Some(expr) = expr
            {
                self.alternate_values.insert(Key::from(expr.span));
            }
        }
        if let StmtKind::Let { pattern, value, .. } = &stmt.kind
            && matches!(&pattern.kind, PatternKind::Name(_))
            && let Some(&PatRes::Bind(local)) = self.table.patterns.get(&Key::from(pattern.span))
        {
            self.initializers.insert(local, Key::from(value.span));
        }
    }

    fn expr(&mut self, expr: &Expr) -> bool {
        if !charge(self.work, 1) {
            return false;
        }
        self.enter_region(expr.span);
        let key = Key::from(expr.span);
        if !self.reachable() {
            self.dead_values.insert(key);
            return false;
        }
        if let Some(source) = self.source(expr) {
            self.sources.insert(key, source);
            return true;
        }
        match &expr.kind {
            // Nested callables have their own branch decisions. Their output is separate
            // from the enclosing harness or named function's verdict.
            ExprKind::Closure { body, .. } => {
                self.callables.push(expr.span);
                self.returned
                    .push((Link::new(body, false), BRANCH_DECISIONS));
            }
            ExprKind::FnExpr { body, .. } => {
                self.callables.push(expr.span);
                self.returned
                    .extend(tail(body).map(|value| (Link::new(value, false), BRANCH_DECISIONS)));
            }
            ExprKind::Implicit { .. } => return false,
            ExprKind::Member { object, name, .. } if name.name == "ok" => {
                self.read_scorer_ok(expr, object);
            }
            ExprKind::Return(Some(value)) => {
                let exits_on_stated_choice = self.stated_selection(key);
                let chosen = exits_on_stated_choice || self.begins_alternate();
                if exits_on_stated_choice {
                    self.select_fallthrough(self.callables.last().copied());
                }
                let needed = if self.callables.is_empty() {
                    FIELD_BITS | BRANCH_DECISIONS
                } else {
                    BRANCH_DECISIONS
                };
                self.returned.push((Link::new(value, chosen), needed));
            }
            ExprKind::Break(Some(value)) => self.break_value(key, value),
            ExprKind::Loop(body) => {
                self.loop_regions.insert(Key::from(body.span), Some(key));
                self.sources.insert(key, Source::Paths(Vec::new()));
            }
            ExprKind::For { body, .. }
            | ExprKind::While { body, .. }
            | ExprKind::Repeat { body, .. } => {
                self.loop_regions.insert(Key::from(body.span), None);
            }
            _ => {}
        }
        true
    }

    fn too_deep(&mut self) {
        *self.work = MAX_WORK + 1;
    }
}

fn charge(work: &mut u64, units: u64) -> bool {
    *work = work.saturating_add(units).min(MAX_WORK + 1);
    *work <= MAX_WORK
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Accept,
    RetryOrEscalate,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Exit {
    Return,
    Break,
}

fn corresponding_exit<'a>(mut branches: impl Iterator<Item = &'a Expr>) -> Option<Exit> {
    let (first, _) = explicit_exit(branches.next()?)?;
    branches
        .all(|branch| explicit_exit(branch).is_some_and(|(exit, _)| exit == first))
        .then_some(first)
}

fn explicit_exit(mut expr: &Expr) -> Option<(Exit, &Expr)> {
    loop {
        match &expr.kind {
            ExprKind::Paren(inner) => expr = inner,
            ExprKind::Block(block) | ExprKind::Do(block) => expr = tail(block)?,
            ExprKind::Return(Some(value)) => return Some((Exit::Return, value)),
            ExprKind::Break(Some(value)) => return Some((Exit::Break, value)),
            _ => return None,
        }
    }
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
