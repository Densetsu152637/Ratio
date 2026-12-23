//! The obligation-guard lint (RR6-O6, `C0063`, lint `obligation_guard`): in a package that
//! declares an obligation or an invariant, a gate a patch or an overlay could weaken without
//! touching a protected region.
//!
//! A **gate** is the condition of an `if` or `while` whose body or `else` decides something:
//! it leaves the block (`return`, `raise`, `break`, `continue`, so a skip of what follows, as in
//! `if not ok { return }`), refuses a tool call (`tools.refuse`), or holds a watched effect.
//! The lint uses control dependence, not dataflow (Ratio's taint tracks no implicit flow,
//! chapter 03), and reuses the guarded-effect analysis's derived bit (`C0039`). It warns where
//! a gate is decided by
//!
//! - a **constant**: literals, `const` items and locals bound to constants, through records,
//!   lists, maps (fields, indexes, pure built-ins of constants) and operators;
//! - a **closure that captures a constant** (conservatively, any constant its body names);
//! - a **model or agent result** (the model-facing instructions are the check), when the analysis also finds the
//!   condition derived; the author covers it with an effect-kind obligation. A gate that calls an
//!   obligation's own check is not reported: the check's region is protected.
//!
//! The lint is heuristic; the canary suite is the backstop.

use std::collections::HashSet;

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{
    self, Block, Condition, Else, Expr, ExprKind, ItemKind, PatternKind, StmtKind,
};

use crate::analysis::{Effects, Results};
use crate::check::{Checker, ItemSig};
use crate::tables::{ItemRef, Key, LocalId, Origin, PatRes, Res};

use super::guard_flow::{GuardFlow, ValueId};

fn bare(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}

/// What the lint found in one item: each gate's span, and whether a model or agent result decides it.
pub(super) struct Found {
    pub(super) warnings: Vec<(Span, String)>,
    /// Gates decided by a model or agent result (for the verdict's `assumed` list).
    pub(super) result_gates: Vec<Span>,
    pub(super) tune_failures: Vec<Span>,
    pub(super) protected_refs: Vec<ItemRef>,
}

/// The state of the lint over one item.
struct Lint<'c, 'a> {
    ck: &'c Checker<'a>,
    results: &'c Results,
    module: ModuleId,
    checks: &'c [ItemRef],
    /// Offsets of the watched effects and `tools.refuse` calls of the module, sorted.
    deciders: &'c [usize],
    constants: HashSet<LocalId>,
    capturing: HashSet<LocalId>,
    external_results: HashSet<LocalId>,
    tune_deps: Option<&'c HashSet<ItemRef>>,
    flow: GuardFlow,
    found: Found,
}

impl Checker<'_> {
    /// The offsets of module `m`'s watched effects (writes, commands, the network, delegation,
    /// any tool) and `tools.refuse` calls, sorted.
    pub(super) fn deciders(&self, m: ModuleId) -> Vec<usize> {
        let mut out: Vec<usize> = self
            .table_of(m)
            .res
            .iter()
            .filter_map(|(k, r)| match r {
                Res::Item(
                    r @ ItemRef {
                        origin: Origin::Std(s),
                        ..
                    },
                ) => {
                    let ItemSig::Fn(sig) = self.sig(*r) else {
                        return None;
                    };
                    let refuse =
                        self.std[*s].name == "tools" && self.item_name_of(*r) == Some("refuse");
                    (refuse || sig.traits.effects.intersects(Effects::GUARDED)).then_some(k.start)
                }
                _ => None,
            })
            .chain(
                self.records
                    .harness_calls
                    .iter()
                    .filter(|(mm, _)| *mm == m)
                    .map(|(_, s)| s.start),
            )
            .collect();
        out.sort_unstable();
        out
    }

    fn item_name_of(&self, r: ItemRef) -> Option<&str> {
        crate::check::item_name(&self.item(r).kind).map(|i| i.name.as_str())
    }

    /// Runs the lint over item `index` of module `m`.
    pub(super) fn guard_lint(
        &self,
        results: &Results,
        m: ModuleId,
        item: &ast::Item,
        checks: &[ItemRef],
        deciders: &[usize],
        tune_deps: Option<&HashSet<ItemRef>>,
    ) -> Found {
        let mut l = Lint {
            ck: self,
            results,
            module: m,
            checks,
            deciders,
            constants: HashSet::new(),
            capturing: HashSet::new(),
            external_results: HashSet::new(),
            tune_deps,
            flow: GuardFlow::new(tune_deps.is_none_or(|deps| !deps.is_empty())),
            found: Found {
                warnings: Vec::new(),
                result_gates: Vec::new(),
                tune_failures: Vec::new(),
                protected_refs: Vec::new(),
            },
        };
        match &item.kind {
            ItemKind::Fn(d) => {
                if let Some(w) = &d.where_ {
                    l.block(w);
                }
                l.block(&d.body);
            }
            ItemKind::Harness(d) => {
                if let Some(config) = &d.config {
                    l.tune_config(config);
                }
                if let Some(w) = &d.where_ {
                    l.block(w);
                }
                l.block(&d.body);
            }
            _ => {}
        }
        l.finish()
    }
}

impl Lint<'_, '_> {
    fn res(&self, e: &Expr) -> Option<&Res> {
        self.ck.tables[self.module.0].res.get(&Key::from(e.span))
    }

    fn block(&mut self, b: &Block) {
        for s in &b.stmts {
            match &s.kind {
                StmtKind::Let { pattern, value, .. } => {
                    self.expr(value);
                    if let PatternKind::Name(_) = &pattern.kind
                        && let Some(PatRes::Bind(l)) = self.ck.tables[self.module.0]
                            .patterns
                            .get(&Key::from(pattern.span))
                    {
                        let l = *l;
                        if self.constant(value) {
                            self.constants.insert(l);
                        }
                        self.bind_refs(l, value);
                        if matches!(
                            bare(value).kind,
                            ExprKind::Closure { .. } | ExprKind::FnExpr { .. }
                        ) && self.names_constant(value)
                        {
                            self.capturing.insert(l);
                        }
                        if self.has_external_result(value) {
                            self.external_results.insert(l);
                        }
                    }
                }
                StmtKind::Var { name, value, .. } => {
                    self.expr(value);
                    if let Some(PatRes::Bind(local)) = self.ck.tables[self.module.0]
                        .patterns
                        .get(&Key::from(name.span))
                    {
                        self.bind_refs(*local, value);
                    }
                }
                StmtKind::Bind { value, .. } => self.expr(value),
                StmtKind::Assign { target, op, value } => {
                    self.expr(target);
                    self.expr(value);
                    self.assign_refs(target, *op, value);
                }
                StmtKind::Defer(body) => self.block(body),
                StmtKind::Expr(e) => self.expr(e),
            }
        }
    }

    /// Whether a block decides something: it exits, refuses or holds a watched effect.
    fn decides(&self, b: &Block) -> bool {
        let exits = b.stmts.iter().any(|s| {
            matches!(&s.kind, StmtKind::Expr(e) if matches!(
                bare(e).kind,
                ExprKind::Return(_) | ExprKind::Raise(_) | ExprKind::Break(_) | ExprKind::Continue
            ))
        });
        let i = self.deciders.partition_point(|s| *s < b.span.start);
        exits || self.deciders.get(i).is_some_and(|s| *s < b.span.end)
    }

    fn gate(&mut self, c: &Expr, decides: bool) {
        if decides {
            self.refuse_tuned(c);
        }
        if !decides || self.calls_check(c) {
            return;
        }
        if self.constant(c) {
            self.found.warnings.push((
                c.span,
                "a constant decides this gate (a skip, a `raise`, a `tools.refuse` or an effect): \
                 a patch or an overlay could change it without touching a protected region; \
                 make the check an obligation"
                    .to_owned(),
            ));
        } else if self.captures(c) {
            self.found.warnings.push((
                c.span,
                "a closure that captures a constant decides this gate: a patch or an overlay could \
                 change the constant without touching a protected region"
                    .to_owned(),
            ));
        } else if self.has_external_result(c) && self.derived(c) {
            self.found.result_gates.push(c.span);
            self.found.warnings.push((
                c.span,
                "a model or agent result decides this gate: the instructions are the check, which no static \
                 rule can read; cover the effects it guards with an effect-kind obligation"
                    .to_owned(),
            ));
        }
    }

    fn track_tune_refs(&self) -> bool {
        self.tune_deps.is_none_or(|deps| !deps.is_empty())
    }

    fn bind_refs(&mut self, local: LocalId, value: &Expr) {
        if self.track_tune_refs() {
            let refs = self.refs(value);
            self.flow.write(local, refs);
        }
    }

    fn assign_refs(&mut self, target: &Expr, op: ast::AssignOp, value: &Expr) {
        let mut root = target;
        while let ExprKind::Member { object, .. } | ExprKind::Index { object, .. } = &root.kind {
            root = object;
        }
        if self.track_tune_refs()
            && let Some(Res::Local(local)) = self.res(root)
        {
            let local = *local;
            let mut refs = self.refs(value);
            // A partial or compound write also depends on the previous local value.
            if op != ast::AssignOp::Set || !std::ptr::eq(root, target) {
                refs.extend(self.refs(target));
            }
            self.flow.write(local, refs);
        }
    }

    fn refuse_tuned(&mut self, expr: &Expr) {
        if self.track_tune_refs() {
            let refs = self.refs(expr);
            self.flow.protect(expr.span, refs);
        }
    }

    fn refs(&self, expr: &Expr) -> Vec<Res> {
        let mut refs = Vec::new();
        visit(expr, &mut |child| {
            if let Some(res @ (Res::Item(_) | Res::Local(_))) = self.res(child) {
                refs.push(res.clone());
            }
        });
        refs
    }

    fn finish(mut self) -> Found {
        let (failures, protected) = self.flow.finish(self.tune_deps);
        self.found.tune_failures = failures;
        self.found.protected_refs = protected;
        self.found
    }

    fn tune_config(&mut self, config: &ast::RecordLit) {
        for field in &config.fields {
            match field {
                // An entry's section policy: its order and its memory cap may be tuned, since an
                // order is always each of the policy's sections (chapter 04).
                ast::FieldInit::Field { name, value }
                    if name.name == ratio_syntax::policy::FIELD =>
                {
                    self.policy_config(value);
                }
                ast::FieldInit::Field { value, .. } | ast::FieldInit::Spread(value) => {
                    self.refuse_tuned(value);
                }
                ast::FieldInit::Shorthand(_) => {}
            }
        }
    }

    fn policy_config(&mut self, value: &Expr) {
        let ExprKind::Record(policy) = &value.kind else {
            return self.refuse_tuned(value);
        };
        for field in &policy.fields {
            match field {
                ast::FieldInit::Field { name, .. }
                    if matches!(name.name.as_str(), "order" | "memories") => {}
                ast::FieldInit::Field { value, .. } | ast::FieldInit::Spread(value) => {
                    self.refuse_tuned(value);
                }
                ast::FieldInit::Shorthand(_) => {}
            }
        }
    }

    /// Whether the guarded-effect analysis found `e`, or a part of it, derived.
    fn derived(&self, e: &Expr) -> bool {
        let mut found = false;
        visit(e, &mut |x| {
            found |= self
                .ck
                .derived_exprs
                .contains(&(self.module.0, Key::from(x.span)));
        });
        found
    }

    fn calls_check(&self, e: &Expr) -> bool {
        let mut found = false;
        visit(e, &mut |x| {
            if let ExprKind::Call { callee, .. } = &x.kind
                && let Some(Res::Item(r)) = self.res(callee)
                && self.checks.contains(r)
            {
                found = true;
            }
        });
        found
    }

    /// Whether `e`'s value is decided by constants alone.
    fn constant(&self, e: &Expr) -> bool {
        match &bare(e).kind {
            ExprKind::Lit(ast::Lit::Str(s)) => {
                s.parts.iter().all(|p| matches!(p, ast::StrPart::Text(_)))
            }
            ExprKind::Lit(_) => true,
            ExprKind::Name(_) | ExprKind::Member { .. }
                if matches!(
                    self.res(bare(e)),
                    Some(Res::Item(_) | Res::Local(_) | Res::Variant(..))
                ) =>
            {
                self.constant_name(bare(e))
            }
            ExprKind::Member { object, .. } => self.constant(object),
            ExprKind::Index { object, index } => self.constant(object) && self.constant(index),
            ExprKind::Unary { operand, .. } => self.constant(operand),
            ExprKind::Binary { lhs, rhs, .. } => self.constant(lhs) && self.constant(rhs),
            ExprKind::Tuple(xs) => xs.iter().all(|x| self.constant(x)),
            ExprKind::List(items) => items.iter().all(|i| self.constant(&i.expr)),
            ExprKind::Record(r) => r.fields.iter().all(|f| match f {
                ast::FieldInit::Field { value, .. } | ast::FieldInit::Spread(value) => {
                    self.constant(value)
                }
                ast::FieldInit::Shorthand(_) => false,
            }),
            ExprKind::Call { callee, args, .. } => {
                let pure = match self.res(callee) {
                    Some(Res::Item(r)) if matches!(r.origin, Origin::Std(_)) => {
                        matches!(self.ck.sig(*r), ItemSig::Fn(sig) if sig.traits.effects.is_empty())
                    }
                    _ => false,
                };
                pure && args.iter().all(|a| self.constant(&a.value))
            }
            _ => false,
        }
    }

    fn constant_name(&self, e: &Expr) -> bool {
        match self.res(e) {
            Some(Res::Variant(..)) => true,
            Some(Res::Item(r)) => self.is_const_item(*r),
            Some(Res::Local(l)) => self.constants.contains(l),
            _ => false,
        }
    }

    fn is_const_item(&self, r: ItemRef) -> bool {
        matches!(r.origin, Origin::Module(_)) && matches!(self.ck.item(r).kind, ItemKind::Const(_))
    }

    /// Whether `e` names a constant anywhere (a closure body's captures, conservatively).
    fn names_constant(&self, e: &Expr) -> bool {
        let mut found = false;
        visit(e, &mut |x| {
            if matches!(x.kind, ExprKind::Name(_) | ExprKind::Member { .. })
                && self.constant_name(x)
            {
                found = true;
            }
        });
        found
    }

    /// Whether `c` calls a closure that captures a constant.
    fn captures(&self, c: &Expr) -> bool {
        let mut found = false;
        visit(c, &mut |x| {
            if let ExprKind::Call { callee, .. } = &x.kind {
                let callee = bare(callee);
                let closure = matches!(
                    callee.kind,
                    ExprKind::Closure { .. } | ExprKind::FnExpr { .. }
                ) && self.names_constant(callee);
                let local =
                    matches!(self.res(callee), Some(Res::Local(l)) if self.capturing.contains(l));
                found |= closure || local;
            }
        });
        found
    }

    /// Whether `e` holds a model or agent result, directly or through a local.
    fn has_external_result(&self, e: &Expr) -> bool {
        let mut found = false;
        visit(e, &mut |x| match &x.kind {
            ExprKind::Call { callee, .. } => {
                if let Some(Res::Item(r)) = self.res(callee) {
                    found |= self.reads_external_result(*r);
                }
            }
            ExprKind::Name(_) => {
                if let Some(Res::Local(l)) = self.res(x) {
                    found |= self.external_results.contains(l);
                }
            }
            _ => {}
        });
        found
    }

    fn reads_external_result(&self, r: ItemRef) -> bool {
        match r.origin {
            Origin::Std(_) => {
                matches!(self.ck.sig(r), ItemSig::Fn(sig) if sig.traits.effects.intersects(Effects::MODEL.union(Effects::DELEGATE)))
            }
            Origin::Module(m) => self.results.summaries.get(&(m, r.index)).is_some_and(|s| {
                s.effects
                    .intersects(Effects::MODEL.union(Effects::DELEGATE))
            }),
        }
    }

    fn control_value(&mut self, expression: &Expr) -> Option<ValueId> {
        self.track_tune_refs().then(|| {
            let refs = self.refs(expression);
            self.flow.value(refs)
        })
    }

    fn condition(&mut self, condition: &Condition, decides: bool) -> Option<ValueId> {
        let expression = match condition {
            Condition::Expr(expression) => {
                self.gate(expression, decides);
                expression
            }
            Condition::Let { value, .. } => {
                if decides {
                    self.refuse_tuned(value);
                }
                value
            }
        };
        let control = self.control_value(expression);
        self.expr(expression);
        control
    }

    fn if_flow(&mut self, condition: &Condition, then: &Block, otherwise: Option<&Else>) {
        let decides = self.decides(then)
            || matches!(otherwise, Some(Else::Block(block)) if self.decides(block));
        let condition = self.condition(condition, decides);
        let start = self.flow.current;
        let join = self.flow.block();
        let outer = self.flow.enter_control(condition);
        self.flow.branch(start);
        self.block(then);
        self.flow.link(self.flow.current, join);
        self.flow.branch(start);
        match otherwise {
            Some(Else::If(expression)) => self.expr(expression),
            Some(Else::Block(block)) => self.block(block),
            None => {}
        }
        self.flow.link(self.flow.current, join);
        self.flow.current = join;
        self.flow.control = outer;
    }

    fn loop_flow(&mut self, header: usize, body: &Block, control: Option<ValueId>, may_skip: bool) {
        let entry = self.flow.current;
        let exit = self.flow.block();
        if may_skip {
            self.flow.link(entry, exit);
        }
        self.flow.branch(entry);
        self.flow.loops.push((header, exit));
        let outer = self.flow.enter_control(control);
        self.block(body);
        self.flow.control = outer;
        self.flow.loops.pop();
        self.flow.link(self.flow.current, header);
        self.flow.current = exit;
    }

    fn counted_loop(&mut self, count: &Expr, body: &Block) {
        if self.decides(body) {
            self.refuse_tuned(count);
        }
        let control = self.control_value(count);
        self.expr(count);
        self.flow.branch(self.flow.current);
        self.loop_flow(self.flow.current, body, control, true);
    }

    fn arm_flow(&mut self, arms: &[ast::Arm]) {
        let start = self.flow.current;
        let join = self.flow.block();
        let outer = self.flow.control;
        for arm in arms {
            self.flow.branch(start);
            let control = arm.guard.as_ref().and_then(|condition| {
                let control = self.control_value(condition);
                self.expr(condition);
                control
            });
            let _ = self.flow.enter_control(control);
            self.expr(&arm.body);
            self.flow.link(self.flow.current, join);
        }
        self.flow.current = join;
        self.flow.control = outer;
    }

    fn try_flow(&mut self, body: &Block, catch: &ast::Catch) {
        let handler = self.flow.block();
        let join = self.flow.block();
        let outer = self.flow.handler.replace(handler);
        self.flow.observe_exception();
        self.block(body);
        self.flow.link(self.flow.current, join);
        self.flow.handler = outer;
        self.flow.current = handler;
        match catch {
            ast::Catch::Arms(arms) => self.arm_flow(arms),
            ast::Catch::Bind { body, .. } => self.block(body),
        }
        self.flow.link(self.flow.current, join);
        self.flow.current = join;
        self.flow.observe_exception();
    }

    fn callable_flow(&mut self, body: impl FnOnce(&mut Self)) {
        let declaration = self.flow.current;
        let control = self.flow.control.take();
        let loops = std::mem::take(&mut self.flow.loops);
        let handler = self.flow.handler.take();
        // Both paths start at the declaration. Later outer writes cannot change a capture.
        self.flow.branch(declaration);
        body(self);
        self.flow.branch(declaration);
        self.flow.control = control;
        self.flow.loops = loops;
        self.flow.handler = handler;
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::If { cond, then, else_ } => self.if_flow(cond, then, else_.as_deref()),
            ExprKind::While { cond, body } => {
                self.flow.branch(self.flow.current);
                let header = self.flow.current;
                let control = self.condition(cond, self.decides(body));
                self.loop_flow(header, body, control, true);
            }
            ExprKind::Block(block) | ExprKind::Do(block) => self.block(block),
            ExprKind::Loop(body) => {
                self.flow.branch(self.flow.current);
                self.loop_flow(self.flow.current, body, None, false);
            }
            ExprKind::For { iter, body, .. } | ExprKind::Repeat { count: iter, body } => {
                self.counted_loop(iter, body);
            }
            ExprKind::Break(_) | ExprKind::Continue => {
                if let Some(&(header, exit)) = self.flow.loops.last() {
                    let target = if matches!(e.kind, ExprKind::Continue) {
                        header
                    } else {
                        exit
                    };
                    self.flow.link(self.flow.current, target);
                    self.flow.current = self.flow.block();
                }
            }
            ExprKind::Return(_) => self.flow.current = self.flow.block(),
            ExprKind::Raise(_) => {
                self.flow.observe_exception();
                self.flow.current = self.flow.block();
            }
            ExprKind::Try { body, catch } => self.try_flow(body, catch),
            ExprKind::Match { scrutinee, arms } => {
                let control = self.control_value(scrutinee);
                self.expr(scrutinee);
                let outer = self.flow.enter_control(control);
                self.arm_flow(arms);
                self.flow.control = outer;
            }
            ExprKind::With { config, body } => {
                self.tune_config(config);
                self.block(body);
            }
            ExprKind::WithOverride { call, config } => {
                self.tune_config(config);
                self.expr(call);
            }
            ExprKind::WithTimeout { body, .. } => self.block(body),
            ExprKind::FnExpr { body, .. } => self.callable_flow(|lint| lint.block(body)),
            ExprKind::Closure { body, .. } | ExprKind::Implicit { body, .. } => {
                self.callable_flow(|lint| lint.expr(body));
            }
            ExprKind::Par(xs) | ExprKind::Race(xs) => {
                for x in xs {
                    self.expr(x);
                }
            }
            _ => {}
        }
    }
}

/// Calls `f` on `e` and every expression inside it, prompt bodies and blocks included as far
/// as their expression statements.
fn visit(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    let mut stack = vec![e];
    let mut seen = 0usize;
    while let Some(x) = stack.pop() {
        seen += 1;
        if seen > 100_000 {
            return;
        }
        f(x);
        push_children(x, &mut stack);
    }
}

fn push_block<'e>(b: &'e Block, stack: &mut Vec<&'e Expr>) {
    for s in &b.stmts {
        match &s.kind {
            StmtKind::Let { value, .. }
            | StmtKind::Var { value, .. }
            | StmtKind::Bind { value, .. } => stack.push(value),
            StmtKind::Assign { target, value, .. } => {
                stack.push(target);
                stack.push(value);
            }
            StmtKind::Defer(b) => push_block(b, stack),
            StmtKind::Expr(e) => stack.push(e),
        }
    }
}

fn push_children<'e>(x: &'e Expr, stack: &mut Vec<&'e Expr>) {
    match &x.kind {
        ExprKind::Paren(a)
        | ExprKind::Unary { operand: a, .. }
        | ExprKind::Member { object: a, .. }
        | ExprKind::Raise(a)
        | ExprKind::Propagate(a)
        | ExprKind::Closure { body: a, .. }
        | ExprKind::Implicit { body: a, .. }
        | ExprKind::Return(Some(a))
        | ExprKind::Break(Some(a)) => stack.push(a),
        ExprKind::Binary { lhs, rhs, .. } => {
            stack.push(lhs);
            stack.push(rhs);
        }
        ExprKind::Index { object, index } => {
            stack.push(object);
            stack.push(index);
        }
        ExprKind::Call { callee, args, .. } => {
            stack.push(callee);
            stack.extend(args.iter().map(|a| &a.value));
        }
        ExprKind::Tuple(xs) | ExprKind::Par(xs) | ExprKind::Race(xs) => stack.extend(xs.iter()),
        ExprKind::List(items) => stack.extend(items.iter().map(|i| &i.expr)),
        ExprKind::Record(r) | ExprKind::Variant { fields: r, .. } => {
            for f in &r.fields {
                if let ast::FieldInit::Field { value, .. } | ast::FieldInit::Spread(value) = f {
                    stack.push(value);
                }
            }
        }
        ExprKind::Block(b) | ExprKind::Do(b) | ExprKind::Loop(b) => push_block(b, stack),
        ExprKind::FnExpr { body, .. } => push_block(body, stack),
        ExprKind::If { cond, then, else_ } => {
            match &**cond {
                Condition::Expr(c) => stack.push(c),
                Condition::Let { value, .. } => stack.push(value),
            }
            push_block(then, stack);
            match else_.as_deref() {
                Some(Else::If(e)) => stack.push(e),
                Some(Else::Block(b)) => push_block(b, stack),
                None => {}
            }
        }
        _ => {}
    }
}
