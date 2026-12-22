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
//! - a **model call** (the prompt text is the check), when the analysis also finds the
//!   condition derived; the author covers it with an effect-kind obligation. A gate that calls an
//!   obligation's own check is not reported: the check's region is protected.
//!
//! The lint is heuristic; the canary suite is the backstop.

use std::collections::{HashMap, HashSet};

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{
    self, Block, Condition, Else, Expr, ExprKind, ItemKind, PatternKind, StmtKind,
};

use crate::analysis::{Effects, Results};
use crate::check::{Checker, ItemSig};
use crate::tables::{ItemRef, Key, LocalId, Origin, PatRes, Res};

fn bare(mut e: &Expr) -> &Expr {
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    e
}

/// What the lint found in one item: each gate's span, and whether a model call decides it.
pub(super) struct Found {
    pub(super) warnings: Vec<(Span, String)>,
    /// Gates decided by a model call (for the verdict's `assumed` list).
    pub(super) model_gates: Vec<Span>,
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
    models: HashSet<LocalId>,
    tune_deps: Option<&'c HashSet<ItemRef>>,
    local_refs: HashMap<LocalId, Vec<Res>>,
    guard_refs: Vec<(Span, Vec<Res>)>,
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
            models: HashSet::new(),
            tune_deps,
            local_refs: HashMap::new(),
            guard_refs: Vec::new(),
            found: Found {
                warnings: Vec::new(),
                model_gates: Vec::new(),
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
                        if self.model(value) {
                            self.models.insert(l);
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
                StmtKind::Assign { target, value, .. } => {
                    self.expr(target);
                    self.expr(value);
                    self.assign_refs(target, value);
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
        } else if self.model(c) && self.derived(c) {
            self.found.model_gates.push(c.span);
            self.found.warnings.push((
                c.span,
                "a model call decides this gate: the prompt text is the check, which no static \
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
            // Keep every possible write across branches and loop iterations.
            self.local_refs.entry(local).or_default().extend(refs);
        }
    }

    fn assign_refs(&mut self, target: &Expr, value: &Expr) {
        let mut root = target;
        while let ExprKind::Member { object, .. } | ExprKind::Index { object, .. } = &root.kind {
            root = object;
        }
        if let Some(Res::Local(local)) = self.res(root) {
            let local = *local;
            self.bind_refs(local, value);
            if !std::ptr::eq(root, target) {
                // An index can decide which part of the local was changed.
                self.bind_refs(local, target);
            }
        }
    }

    fn refuse_tuned(&mut self, expr: &Expr) {
        if self.track_tune_refs() {
            self.guard_refs.push((expr.span, self.refs(expr)));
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
        let guards = std::mem::take(&mut self.guard_refs);
        if let Some(deps) = self.tune_deps {
            let tuned = self.tuned_locals(deps);
            for (span, refs) in guards {
                if refs.iter().any(|reference| match reference {
                    Res::Item(item) => deps.contains(item),
                    Res::Local(local) => tuned.contains(local),
                    _ => false,
                }) {
                    self.found.tune_failures.push(span);
                }
            }
            return self.found;
        }

        let mut pending: Vec<_> = guards.into_iter().flat_map(|(_, refs)| refs).collect();
        while let Some(reference) = pending.pop() {
            match reference {
                Res::Item(item) => self.found.protected_refs.push(item),
                Res::Local(local) => {
                    pending.extend(self.local_refs.remove(&local).into_iter().flatten());
                }
                _ => {}
            }
        }
        self.found
    }

    fn tuned_locals(&self, deps: &HashSet<ItemRef>) -> HashSet<LocalId> {
        let mut readers: HashMap<_, Vec<_>> = HashMap::new();
        let mut tuned = HashSet::new();
        for (&local, refs) in &self.local_refs {
            for reference in refs {
                match reference {
                    Res::Item(item) if deps.contains(item) => {
                        tuned.insert(local);
                    }
                    Res::Local(other) => readers.entry(*other).or_default().push(local),
                    _ => {}
                }
            }
        }
        let mut pending: Vec<_> = tuned.iter().copied().collect();
        while let Some(local) = pending.pop() {
            if let Some(dependents) = readers.get(&local) {
                pending.extend(
                    dependents
                        .iter()
                        .copied()
                        .filter(|&reader| tuned.insert(reader)),
                );
            }
        }
        tuned
    }

    fn tune_config(&mut self, config: &ast::RecordLit) {
        for field in &config.fields {
            if let ast::FieldInit::Field { value, .. } | ast::FieldInit::Spread(value) = field {
                self.refuse_tuned(value);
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

    /// Whether `e` holds a model call, directly or through a local bound to one.
    fn model(&self, e: &Expr) -> bool {
        let mut found = false;
        visit(e, &mut |x| match &x.kind {
            ExprKind::Call { callee, .. } => {
                if let Some(Res::Item(r)) = self.res(callee) {
                    found |= self.makes_model_call(*r);
                }
            }
            ExprKind::Name(_) => {
                if let Some(Res::Local(l)) = self.res(x) {
                    found |= self.models.contains(l);
                }
            }
            _ => {}
        });
        found
    }

    fn makes_model_call(&self, r: ItemRef) -> bool {
        match r.origin {
            Origin::Std(_) => {
                matches!(self.ck.sig(r), ItemSig::Fn(sig) if sig.traits.effects.intersects(Effects::MODEL))
            }
            Origin::Module(m) => self
                .results
                .summaries
                .get(&(m, r.index))
                .is_some_and(|s| s.effects.intersects(Effects::MODEL)),
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::If { cond, then, else_ } => {
                let decides = self.decides(then)
                    || matches!(else_.as_deref(), Some(Else::Block(b)) if self.decides(b));
                match &**cond {
                    Condition::Expr(c) => {
                        self.gate(c, decides);
                        self.expr(c);
                    }
                    Condition::Let { value, .. } => {
                        if decides {
                            self.refuse_tuned(value);
                        }
                        self.expr(value);
                    }
                }
                self.block(then);
                match else_.as_deref() {
                    Some(Else::If(x)) => self.expr(x),
                    Some(Else::Block(b)) => self.block(b),
                    None => {}
                }
            }
            ExprKind::While { cond, body } => {
                let decides = self.decides(body);
                match &**cond {
                    Condition::Expr(c) => {
                        self.gate(c, decides);
                        self.expr(c);
                    }
                    Condition::Let { value, .. } => {
                        if decides {
                            self.refuse_tuned(value);
                        }
                        self.expr(value);
                    }
                }
                self.block(body);
            }
            ExprKind::Block(b) | ExprKind::Do(b) | ExprKind::Loop(b) => self.block(b),
            ExprKind::For { iter, body, .. } => {
                if self.decides(body) {
                    self.refuse_tuned(iter);
                }
                self.expr(iter);
                self.block(body);
            }
            ExprKind::Repeat { count, body } => {
                if self.decides(body) {
                    self.refuse_tuned(count);
                }
                self.expr(count);
                self.block(body);
            }
            ExprKind::Try { body, catch } => {
                self.block(body);
                match catch {
                    ast::Catch::Arms(arms) => {
                        for a in arms {
                            self.expr(&a.body);
                        }
                    }
                    ast::Catch::Bind { body, .. } => self.block(body),
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for a in arms {
                    self.expr(&a.body);
                }
            }
            ExprKind::With { config, body } => {
                self.tune_config(config);
                self.block(body);
            }
            ExprKind::WithOverride { call, config } => {
                self.tune_config(config);
                self.expr(call);
            }
            ExprKind::FnExpr { body, .. } | ExprKind::WithTimeout { body, .. } => self.block(body),
            ExprKind::Closure { body, .. } | ExprKind::Implicit { body, .. } => self.expr(body),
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
