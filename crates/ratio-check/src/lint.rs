//! The guarded-effect lint (chapter 03, "What the guarantee covers"): a warning (`C0039`)
//! where a condition derived from an untrusted value (a model-derived scalar) is the only
//! guard on an effect that writes, runs a command, delegates, reaches the network or runs a
//! tool a model chooses. Taint tracks explicit flows only; this shows a reviewer each place
//! where a model's output alone decides such an effect. The same analysis warns (`C0053`) where a trust site (`trust`, `as_task`, `declassify`) has only model-only guards, such
//! as a model's confidence: the site is audited already, and the warning says a model's own
//! signal decided it. `@allow(model_guard)` on the item silences both there (statements take
//! no attributes, chapter 02).
//!
//! **Derived** values, over-approximated (the safe direction for a warning):
//!
//! - a value whose type may hold untrusted text (`Untrusted<…>`, `Brief`, `Json`, a type
//!   parameter), and anything computed from a derived value, including the value of an `if`
//!   or `match` whose condition is derived (implicit flow);
//! - the result of a built-in that makes effects (model and tool output), unless its result
//!   is the person's answer (`session.request_approval`, `session.ask`); of a harness; of a
//!   function that makes effects; and of any call of a function value (`declassify`'s result
//!   is as derived as its argument: the person approves removing the label, not the value's
//!   origin);
//! - a local bound from a derived value, a `var` assigned one or assigned under a derived
//!   condition, a pattern variable of a derived scrutinee, a closure's parameters (their
//!   values come from wherever the closure is called), and a caught error.
//!
//! A function's or harness's own parameters count by their type only: a `Bool` parameter is
//! not derived, even when a caller passes a model's answer (the call site, if itself under a
//! model-derived guard, is where that is reported).
//!
//! **Guards** are the conditions of `if`, `if let` and `while`, `match` and `catch` arms (a
//! refutable pattern of a derived scrutinee, and arm guards), and the left side of `and`, `or`
//! and `??` for their right side. A condition is *model-only* when it is derived and no
//! conjunct of it is trusted: `if v.pass and approved` has a trusted guard as well. An effect is
//! reported when it has at least one guard in its item and every one is model-only. A
//! closure's body counts as running where it is written.
//!
//! Locals can become derived after their first use (a `var` in a loop), so each item is walked
//! until nothing changes, at most [`MAX_ROUNDS`] times; past that every local of the item counts
//! as derived. Each round is linear in the item, so the lint is linear in the program.

use std::collections::{HashMap, HashSet};

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{
    self, BinaryOp, Block, Catch, Condition, Else, Expr, ExprKind, FieldInit, ItemKind,
    PatternKind, StmtKind, UnaryOp,
};

use crate::analysis::{Effects, Results};
use crate::check::{Checker, FnKind, ItemSig};
use crate::diag::Code;
use crate::tables::{ArgSource, ItemRef, Key, LocalId, Origin, PatRes, Res};
use crate::types::{EnumId, Ty, TypeId};

/// Why a generic declaration instantiated at a secret is refused.
const SECRET_INSTANCE: &str = "a generic function that may reach a secrecy sink cannot be \
     instantiated at a type holding a secret: its body cannot see the label (`declassify` asks \
     the user)";

/// How deep [`Checker::holds_fn`] looks into a type before it assumes a function is there.
const MAX_FN_DEPTH: usize = 16;

/// How many times an item is walked for its derived locals to settle.
pub const MAX_ROUNDS: usize = 8;

/// The lint's state over one item.
struct St<'r> {
    module: ModuleId,
    results: &'r Results,
    /// Every binding of the module, by its pattern's span start.
    binds: &'r [(usize, usize, LocalId)],
    derived: HashSet<LocalId>,
    /// The enclosing guards: whether each is derived, and whether it is model-only.
    guards: Vec<(bool, bool)>,
    changed: bool,
    /// Whether this walk reports (the last one).
    collect: bool,
    warnings: Vec<(Span, String)>,
    /// Trust sites under model-only guards (`C0053`), silenced like `C0039`.
    trust: Vec<(Span, String)>,
    /// Secrets passed where the callee cannot see their label (errors, not silenced).
    errors: Vec<(Span, String)>,
    /// Calls of a declaration that may restore a value of its type parameters, with their
    /// type arguments (`C0054` where one holds a `Quote`).
    quotes: Vec<(Span, Vec<TypeId>, u8)>,
    depth: usize,
    /// What the calls written in each enclosing closure body may do, innermost last.
    acc: Vec<Effects>,
    /// What each closure written in the item may do when called, by its span.
    closures: HashMap<(usize, usize), Effects>,
    /// What each local bound to a known function value may do when called.
    fn_locals: HashMap<LocalId, Effects>,
    /// Whether each closure written in the item returns a derived value, by its span.
    closure_derived: HashMap<(usize, usize), bool>,
    /// Whether each local bound to function values may return a derived value when called.
    fn_derived: HashMap<LocalId, bool>,
    /// For each enclosing closure body, whether a `return` in it gave a derived value.
    returned: Vec<bool>,
    /// Whether the statement being walked holds a `?` on a derived `Result`: the
    /// statements after it are guarded by it).
    propagated: bool,
    /// Whether the piped value of each enclosing method stage is derived.
    stages: Vec<bool>,
}

impl Checker<'_> {
    /// Runs the lint over every checked module.
    pub(crate) fn lint(&mut self, results: &Results) {
        let mut found: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut trusted: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut errors: Vec<(ModuleId, Span, String)> = Vec::new();
        let mut quotes: Vec<(ModuleId, Span, Vec<TypeId>, u8)> = Vec::new();
        for m in 0..self.loaded.modules.len() {
            if !self.checked[m] {
                continue;
            }
            let module = ModuleId(m);
            let mut binds: Vec<(usize, usize, LocalId)> = self.tables[m]
                .patterns
                .iter()
                .filter_map(|(k, p)| match p {
                    PatRes::Bind(l) => Some((k.start, k.end, *l)),
                    PatRes::Variant(..) => None,
                })
                .collect();
            binds.sort_unstable();
            for item in &self.loaded.modules[m].ast.items {
                let allowed = item.attrs.iter().any(|a| {
                    a.name.name == "allow"
                        && a.args.iter().flatten().any(|x| {
                            matches!(&x.value.kind, ExprKind::Name(id) if id.name == "model_guard")
                        })
                });
                let mut st = St {
                    module,
                    results,
                    binds: &binds,
                    derived: HashSet::new(),
                    guards: Vec::new(),
                    changed: false,
                    collect: false,
                    warnings: Vec::new(),
                    trust: Vec::new(),
                    errors: Vec::new(),
                    quotes: Vec::new(),
                    depth: 0,
                    acc: Vec::new(),
                    closures: HashMap::new(),
                    fn_locals: HashMap::new(),
                    closure_derived: HashMap::new(),
                    fn_derived: HashMap::new(),
                    returned: Vec::new(),
                    propagated: false,
                    stages: Vec::new(),
                };
                let mut settled = false;
                for _ in 0..MAX_ROUNDS {
                    st.changed = false;
                    self.lint_item(&mut st, &item.kind);
                    if !st.changed {
                        settled = true;
                        break;
                    }
                }
                if !settled {
                    for (start, end, l) in &binds {
                        if *start >= item.span.start && *end <= item.span.end {
                            st.derived.insert(*l);
                        }
                    }
                }
                st.collect = true;
                self.lint_item(&mut st, &item.kind);
                errors.extend(st.errors.into_iter().map(|(s, w)| (module, s, w)));
                quotes.extend(st.quotes.into_iter().map(|(s, t, k)| (module, s, t, k)));
                if !allowed {
                    found.extend(st.warnings.into_iter().map(|(s, w)| (module, s, w)));
                    trusted.extend(st.trust.into_iter().map(|(s, w)| (module, s, w)));
                }
            }
        }
        for (module, span, message) in found {
            self.report(Origin::Module(module), Code::ModelGuard, span, message);
        }
        for (module, span, message) in trusted {
            self.report(Origin::Module(module), Code::ModelTrust, span, message);
        }
        // Generic declarations named as values at a type holding a secret.
        for (module, span, r, targs) in &results.value_uses {
            let may_sink = match r.origin {
                Origin::Module(m) => results
                    .summaries
                    .get(&(m, r.index))
                    .is_none_or(|s| s.effects.intersects(Effects::SINK)),
                Origin::Std(_) => true,
            };
            if may_sink && targs.iter().any(|t| self.types.secret_inside(*t)) {
                errors.push((*module, *span, SECRET_INSTANCE.to_owned()));
            }
        }
        self.quote_instances(results, quotes);
        errors.sort_by_key(|(m, s, _)| (*m, s.start, s.end));
        errors.dedup_by_key(|(m, s, _)| (*m, s.start, s.end));
        for (module, span, message) in errors {
            self.report(Origin::Module(module), Code::Secret, span, message);
        }
    }

    /// `C0054` where a generic declaration that may restore a value of its type parameters is
    /// instantiated at a type holding a `Quote`: by a call (`quotes`), or named as a value.
    fn quote_instances(
        &mut self,
        results: &Results,
        mut quotes: Vec<(ModuleId, Span, Vec<TypeId>, u8)>,
    ) {
        for (module, span, r, targs) in &results.value_uses {
            let Origin::Module(m) = r.origin else {
                continue;
            };
            let kinds = results
                .summaries
                .get(&(m, r.index))
                .map_or(0, |s| s.quote_generic);
            if kinds != 0 {
                quotes.push((*module, *span, targs.clone(), kinds));
            }
        }
        quotes.sort_by_key(|(m, s, _, k)| (*m, s.start, s.end, *k));
        quotes.dedup_by_key(|(m, s, _, k)| (*m, s.start, s.end, *k));
        for (module, span, targs, kinds) in quotes {
            if kinds & crate::analysis::VERIFIED_UNCHECKED != 0
                && let Some(t) = targs.iter().find(|t| self.types.holds_verified(**t))
            {
                let shown = self.types.display(*t);
                self.report(
                    Origin::Module(module),
                    Code::VerifiedUnminted,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to `cached`, `memo` or `once` cannot be instantiated at `{shown}`, which holds a `Verified`: nothing there can check one"
                    ),
                );
            }
            if kinds & crate::analysis::COMPUTED_UNCHECKED != 0
                && let Some(t) = targs.iter().find(|t| self.types.holds_computed(**t))
            {
                let shown = self.types.display(*t);
                self.report(
                    Origin::Module(module),
                    Code::ComputedUnminted,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to `json.decode`, a model's reply type, `cached`, `memo` or `once` cannot be instantiated at `{shown}`, which holds a `Computed`: nothing there can check one"
                    ),
                );
            }
            let Some(t) = targs.iter().find(|t| self.types.holds_quote(**t)) else {
                continue;
            };
            let shown = self.types.display(*t);
            for (bit, code, keepers) in [
                (
                    crate::analysis::QUOTE_UNCHECKED,
                    Code::QuoteUnchecked,
                    "`cached`, `memo`, `once` or `json.decode`",
                ),
                (
                    crate::analysis::QUOTE_NO_EVIDENCE,
                    Code::QuoteNoEvidence,
                    "`model.chat_as` or `think.steps`",
                ),
            ] {
                if kinds & bit == 0 {
                    continue;
                }
                self.report(
                    Origin::Module(module),
                    code,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to {keepers}                          cannot be instantiated at `{shown}`, which holds a `Quote`: nothing there                          can check one"
                    ),
                );
            }
        }
    }

    fn lint_item(&self, st: &mut St<'_>, kind: &ItemKind) {
        match kind {
            ItemKind::Fn(decl) => {
                for p in &decl.params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                self.lint_body(st, &decl.body, decl.where_.as_ref());
            }
            ItemKind::Harness(decl) => {
                if let Some(config) = &decl.config {
                    self.fields(st, &config.fields);
                }
                for p in &decl.params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                self.lint_body(st, &decl.body, decl.where_.as_ref());
            }
            ItemKind::Const(decl) => {
                self.ex(st, &decl.value);
            }
            ItemKind::State(decl) => {
                self.ex(st, &decl.value);
            }
            ItemKind::Prompt(decl) => {
                self.prompt(st, &decl.body);
            }
            ItemKind::Test(decl) => {
                self.lint_block(st, &decl.body);
            }
            ItemKind::Import(_) | ItemKind::Type(_) | ItemKind::Enum(_) => {}
        }
    }

    /// Marks every binding inside `span` derived.
    fn bind(st: &mut St<'_>, span: Span) {
        let from = st.binds.partition_point(|(s, _, _)| *s < span.start);
        for (start, end, l) in &st.binds[from..] {
            if *start > span.end {
                break;
            }
            if *end <= span.end && st.derived.insert(*l) {
                st.changed = true;
            }
        }
    }

    /// Whether the expression at `span` has a type that may hold untrusted text (function
    /// types aside: a function is not data).
    fn tainted_at(&self, st: &St<'_>, span: Span) -> bool {
        self.tables[st.module.0]
            .types
            .get(&Key::from(span))
            .is_some_and(|t| {
                !matches!(self.types.get(*t), Ty::Fn(..) | Ty::Harness(..))
                    && self.types.tainted(*t)
            })
    }

    /// A block. A bind of a chain block guards the statements after it by its source (the
    /// closure the rest becomes is the callback of `and_then`), and so does a `?` on a derived
    /// `Result`.
    /// An item's body with its `where` bindings first, as one list of statements (they are
    /// lowered so): a `?` in a binding guards the body.
    fn lint_body(&self, st: &mut St<'_>, body: &Block, where_: Option<&Block>) -> bool {
        let stmts: Vec<&ast::Stmt> = where_
            .map_or(&[][..], |w| &w.stmts[..])
            .iter()
            .chain(&body.stmts)
            .collect();
        self.lint_stmts(st, &stmts)
    }

    fn lint_block(&self, st: &mut St<'_>, block: &Block) -> bool {
        let stmts: Vec<&ast::Stmt> = block.stmts.iter().collect();
        self.lint_stmts(st, &stmts)
    }

    fn lint_stmts(&self, st: &mut St<'_>, stmts: &[&ast::Stmt]) -> bool {
        let mut last = false;
        let mut pushed = 0usize;
        let outer = std::mem::take(&mut st.propagated);
        let mut any = false;
        let mut chain = false;
        for (i, stmt) in stmts.iter().enumerate() {
            st.propagated = false;
            let value = match &stmt.kind {
                StmtKind::Bind { pattern, value } => {
                    let d = self.ex(st, value);
                    chain |= d;
                    // A closure's parameter, as every bound value of a chain.
                    Self::bind(st, pattern.span);
                    st.guards.push((d, d));
                    pushed += 1;
                    false
                }
                StmtKind::Let { pattern, value, .. } => {
                    if self.ex(st, value) {
                        Self::bind(st, pattern.span);
                    }
                    self.bind_fn_value(st, pattern.span, value);
                    false
                }
                StmtKind::Var { name, value, .. } => {
                    if self.ex(st, value) {
                        Self::bind(st, name.span);
                    }
                    false
                }
                StmtKind::Assign { target, value, .. } => {
                    let derived = self.ex(st, value) || st.guards.iter().any(|(d, _)| *d);
                    self.ex(st, target);
                    if derived {
                        let mut root = target;
                        while let ExprKind::Member { object, .. } | ExprKind::Index { object, .. } =
                            &root.kind
                        {
                            root = object;
                        }
                        let local = match self.tables[st.module.0].res.get(&Key::from(root.span)) {
                            Some(Res::Local(l)) => Some(*l),
                            _ => None,
                        };
                        if local.is_some_and(|l| st.derived.insert(l)) {
                            st.changed = true;
                        }
                    }
                    false
                }
                StmtKind::Defer(b) => {
                    self.lint_block(st, b);
                    false
                }
                StmtKind::Expr(e) => self.ex(st, e),
            };
            if st.propagated {
                st.guards.push((true, true));
                pushed += 1;
                any = true;
            }
            if i + 1 == stmts.len() {
                last = value;
            }
        }
        for _ in 0..pushed {
            st.guards.pop();
        }
        st.propagated = outer || any;
        // A chain block's value is decided by every bind (each `and_then` adds its receiver's
        // labels).
        last || chain
    }

    /// Expressions evaluated in order: after one holding a `?` on a derived `Result`, the rest
    /// are guarded by it, as later statements are.
    fn siblings<'e>(&self, st: &mut St<'_>, xs: impl Iterator<Item = &'e Expr>) -> bool {
        let outer = std::mem::take(&mut st.propagated);
        let mut d = false;
        let mut pushed = false;
        for x in xs {
            d |= self.ex(st, x);
            if st.propagated && !pushed {
                st.guards.push((true, true));
                pushed = true;
            }
        }
        if pushed {
            st.guards.pop();
        }
        st.propagated |= outer;
        d
    }

    /// Whether `r` is a combinator that calls its callback on one branch only:
    /// the callback is guarded by the receiver.
    fn branching(&self, r: crate::tables::ItemRef) -> bool {
        let Origin::Std(s) = r.origin else {
            return false;
        };
        let module = self.std[s].name;
        let name = crate::check::item_name(&self.item(r).kind).map(|i| i.name.as_str());
        matches!(
            (module, name),
            (
                "either",
                Some("map" | "and_then" | "map_err" | "or_else" | "unwrap_or_else")
            ) | (
                "maybe",
                Some("map" | "and_then" | "or_else" | "unwrap_or_else" | "filter")
            )
        )
    }

    /// A comprehension: the `for` patterns bind as closure parameters do (derived), and each
    /// `if` clause guards the element and every later clause. Its value is
    /// derived when its source, element or any condition is (filter semantics).
    fn lint_comprehension(
        &self,
        st: &mut St<'_>,
        element: &Expr,
        clauses: &[ast::CompClause],
    ) -> bool {
        let mut d = false;
        let mut pushed = 0usize;
        for clause in clauses {
            match &clause.kind {
                ast::CompClauseKind::For { pattern, iter } => {
                    d |= self.ex(st, iter);
                    Self::bind(st, pattern.span);
                }
                ast::CompClauseKind::If(c) => {
                    let g = self.cond(st, c);
                    d |= g.0;
                    st.guards.push(g);
                    pushed += 1;
                }
            }
        }
        d |= self.ex(st, element);
        for _ in 0..pushed {
            st.guards.pop();
        }
        d
    }

    /// Whether `e` is derived.
    fn ex(&self, st: &mut St<'_>, e: &Expr) -> bool {
        if st.depth >= self.max_depth {
            return true;
        }
        st.depth += 1;
        let derived = self.ex_inner(st, e);
        st.depth -= 1;
        derived || self.tainted_at(st, e.span)
    }

    /// A condition: whether it is derived, and whether it is model-only.
    fn cond(&self, st: &mut St<'_>, e: &Expr) -> (bool, bool) {
        if st.depth >= self.max_depth {
            return (true, true);
        }
        st.depth += 1;
        let out = self.cond_inner(st, e);
        st.depth -= 1;
        out
    }

    fn cond_inner(&self, st: &mut St<'_>, e: &Expr) -> (bool, bool) {
        match &e.kind {
            ExprKind::Paren(inner) => self.cond(st, inner),
            ExprKind::Unary {
                op: UnaryOp::Not,
                operand,
            } => self.cond(st, operand),
            ExprKind::Binary {
                op: op @ (BinaryOp::And | BinaryOp::Or),
                lhs,
                rhs,
            } => {
                let (d1, m1) = self.cond(st, lhs);
                st.guards.push((d1, m1));
                let (d2, m2) = self.cond(st, rhs);
                st.guards.pop();
                let model = if *op == BinaryOp::And {
                    m1 && m2
                } else {
                    m1 || m2
                };
                (d1 || d2, model)
            }
            _ => {
                let d = self.ex(st, e);
                (d, d)
            }
        }
    }

    fn guarded<T>(st: &mut St<'_>, guard: (bool, bool), f: impl FnOnce(&mut St<'_>) -> T) -> T {
        st.guards.push(guard);
        let out = f(st);
        st.guards.pop();
        out
    }

    fn fields(&self, st: &mut St<'_>, fields: &[FieldInit]) -> bool {
        let mut d = false;
        for f in fields {
            d |= match f {
                FieldInit::Field { value, .. } | FieldInit::Spread(value) => self.ex(st, value),
                FieldInit::Shorthand(id) => {
                    matches!(
                        self.tables[st.module.0].res.get(&Key::from(id.span)),
                        Some(Res::Local(l)) if st.derived.contains(l)
                    ) || self.tainted_at(st, id.span)
                }
            };
        }
        d
    }

    fn prompt(&self, st: &mut St<'_>, body: &ast::PromptBody) -> bool {
        if st.depth >= self.max_depth {
            return true;
        }
        st.depth += 1;
        let d = self.prompt_inner(st, body);
        st.depth -= 1;
        d
    }

    fn prompt_inner(&self, st: &mut St<'_>, body: &ast::PromptBody) -> bool {
        use ast::SectionKind as S;
        let mut d = false;
        for section in &body.sections {
            // A `priority n` decides what `model.fit` drops, so it is read as the section is.
            let level = section
                .priority
                .as_ref()
                .is_some_and(|p| self.ex(st, &p.value));
            d |= level;
            d |= match &section.kind {
                S::System(e)
                | S::Instruct(e)
                | S::Task(e)
                | S::Note(e)
                | S::Steps(e)
                | S::Context(e)
                | S::Include(e) => self.ex(st, e),
                S::Examples { pool, args } => {
                    let mut derived = self.ex(st, pool);
                    for arg in args {
                        derived |= self.ex(st, &arg.value);
                    }
                    derived
                }
                S::Data { value, label } | S::Image { value, label } => {
                    let v = self.ex(st, value);
                    label.as_ref().is_some_and(|l| self.ex(st, l)) || v
                }
                S::Example { input, output } => {
                    let a = self.ex(st, input);
                    self.ex(st, output) || a
                }
                S::Format(_) => false,
                S::If { cond, then, else_ } => {
                    let g = self.cond(st, cond);
                    Self::guarded(st, g, |st| {
                        let a = self.prompt(st, then);
                        else_.as_ref().is_some_and(|x| self.prompt(st, x)) || a
                    }) || g.0
                }
                S::For {
                    pattern,
                    iter,
                    body,
                } => {
                    if self.ex(st, iter) {
                        Self::bind(st, pattern.span);
                    }
                    self.prompt(st, body)
                }
            };
        }
        d
    }

    /// Whether a pattern always matches (a binding or `_`), so it is no guard.
    fn catch_all(&self, st: &St<'_>, p: &ast::Pattern) -> bool {
        match &p.kind {
            PatternKind::Wildcard => true,
            PatternKind::Name(_) => matches!(
                self.tables[st.module.0].patterns.get(&Key::from(p.span)),
                Some(PatRes::Bind(_))
            ),
            _ => false,
        }
    }

    /// The arms of a `match` or `catch` over a scrutinee that is derived or not.
    fn arms(&self, st: &mut St<'_>, scrutinee: bool, arms: &[ast::Arm]) -> bool {
        let mut d = scrutinee;
        for arm in arms {
            if scrutinee {
                Self::bind(st, arm.pattern.span);
            }
            let catch_all = self.catch_all(st, &arm.pattern);
            let guard = arm.guard.as_ref().map(|g| self.cond(st, g));
            let pushed = match (catch_all, guard) {
                (true, None) => None,
                (true, Some(g)) => Some(g),
                (false, None) => Some((scrutinee, scrutinee)),
                (false, Some((gd, gm))) => Some((scrutinee || gd, scrutinee && gm)),
            };
            d |= match pushed {
                Some(g) => Self::guarded(st, g, |st| self.ex(st, &arm.body)),
                None => self.ex(st, &arm.body),
            };
        }
        d
    }

    #[allow(clippy::too_many_lines, reason = "one arm per kind of expression")]
    fn ex_inner(&self, st: &mut St<'_>, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Lit(ast::Lit::Str(s)) => {
                let mut d = false;
                for part in &s.parts {
                    if let ast::StrPart::Interp { expr, .. } = part {
                        d |= self.ex(st, expr);
                    }
                }
                d
            }
            ExprKind::Lit(_) | ExprKind::Error | ExprKind::Continue => false,
            ExprKind::Receiver => st.stages.last().copied().unwrap_or(true),
            ExprKind::Comprehension { element, clauses } => {
                self.lint_comprehension(st, element, clauses)
            }
            ExprKind::Propagate(x) => {
                let d = self.ex(st, x);
                if d {
                    st.propagated = true;
                }
                d
            }
            ExprKind::Implicit { hole, body } => {
                Self::bind(st, *hole);
                st.acc.push(Effects::NONE);
                st.returned.push(false);
                let outer = std::mem::take(&mut st.propagated);
                let gives = self.ex(st, body);
                st.propagated = outer;
                let returned = st.returned.pop().unwrap_or(true);
                let made = st.acc.pop().unwrap_or(Effects::ALL);
                st.closures.insert((e.span.start, e.span.end), made);
                st.closure_derived
                    .insert((e.span.start, e.span.end), gives || returned);
                false
            }
            ExprKind::Placeholder | ExprKind::Name(_) => matches!(
                self.tables[st.module.0].res.get(&Key::from(e.span)),
                Some(Res::Local(l)) if st.derived.contains(l)
            ),
            ExprKind::Paren(x) | ExprKind::Raise(x) => self.ex(st, x),
            ExprKind::Return(x) => {
                let d = x.as_ref().is_some_and(|x| self.ex(st, x));
                if d && let Some(top) = st.returned.last_mut() {
                    *top = true;
                }
                d
            }
            ExprKind::Break(x) => x.as_ref().is_some_and(|x| self.ex(st, x)),
            // Every part is walked (for its effects), so no short circuit.
            ExprKind::Tuple(xs) => self.siblings(st, xs.iter()),
            ExprKind::Par(xs) | ExprKind::Race(xs) => {
                let mut d = false;
                for x in xs {
                    d |= self.ex(st, x);
                }
                d
            }
            ExprKind::List(items) => {
                let mut d = false;
                for x in items {
                    d |= self.ex(st, &x.expr);
                }
                d
            }
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                self.fields(st, &lit.fields)
            }
            ExprKind::Block(b) | ExprKind::Do(b) | ExprKind::Loop(b) => self.lint_block(st, b),
            ExprKind::Unary { operand, .. } => self.ex(st, operand),
            ExprKind::Binary { op, lhs, rhs } => match op {
                BinaryOp::Pipe => {
                    let left = self.ex(st, lhs);
                    if crate::call::stage_receiver(rhs) {
                        st.stages.push(left);
                        let d = self.ex(st, rhs);
                        st.stages.pop();
                        return d;
                    }
                    match &rhs.kind {
                        ExprKind::Call { callee, args, .. } => {
                            self.lint_call(st, e.span, Some(callee), args, (left, Some(lhs.span)))
                        }
                        _ => self.lint_call(st, e.span, Some(rhs), &[], (left, Some(lhs.span))),
                    }
                }
                BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce => {
                    let g = self.cond(st, lhs);
                    Self::guarded(st, g, |st| self.ex(st, rhs)) || g.0
                }
                _ => {
                    let a = self.ex(st, lhs);
                    self.ex(st, rhs) || a
                }
            },
            ExprKind::Call { callee, args, .. }
                if self.tables[st.module.0].sugar.get(&Key::from(e.span))
                    == Some(&crate::tables::Sugar::UnwrapOr) =>
            {
                // `x.unwrap_or(d)` is `x ?? d`: `x` guards `d`.
                let (x, d) = match (&callee.kind, args.as_slice()) {
                    (_, [x, d]) => (&x.value, &d.value),
                    (ExprKind::Member { object, .. }, [d]) => (&**object, &d.value),
                    _ => return true,
                };
                let g = self.cond(st, x);
                Self::guarded(st, g, |st| self.ex(st, d)) || g.0
            }
            ExprKind::Call { callee, args, .. } => {
                self.lint_call(st, e.span, Some(callee), args, (false, None))
            }
            ExprKind::Member { object, .. } => {
                let module = matches!(
                    self.tables[st.module.0].res.get(&Key::from(object.span)),
                    Some(Res::Module(_))
                );
                !module && self.ex(st, object)
            }
            ExprKind::Index { object, index } => {
                let a = self.ex(st, object);
                self.ex(st, index) || a
            }
            ExprKind::WithOverride { call, config } => {
                let a = self.ex(st, call);
                self.fields(st, &config.fields) || a
            }
            ExprKind::If { cond, then, else_ } => {
                let g = match &**cond {
                    Condition::Expr(c) => self.cond(st, c),
                    Condition::Let { pattern, value } => {
                        let d = self.ex(st, value);
                        if d {
                            Self::bind(st, pattern.span);
                        }
                        (d, d)
                    }
                };
                Self::guarded(st, g, |st| {
                    let a = self.lint_block(st, then);
                    let b = match else_.as_deref() {
                        Some(Else::If(x)) => self.ex(st, x),
                        Some(Else::Block(b)) => self.lint_block(st, b),
                        None => false,
                    };
                    a || b
                }) || g.0
            }
            ExprKind::Match { scrutinee, arms } => {
                let s = self.ex(st, scrutinee);
                self.arms(st, s, arms)
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                if self.ex(st, iter) {
                    Self::bind(st, pattern.span);
                }
                self.lint_block(st, body);
                false
            }
            ExprKind::While { cond, body } => {
                let g = match &**cond {
                    Condition::Expr(c) => self.cond(st, c),
                    Condition::Let { pattern, value } => {
                        let d = self.ex(st, value);
                        if d {
                            Self::bind(st, pattern.span);
                        }
                        (d, d)
                    }
                };
                Self::guarded(st, g, |st| self.lint_block(st, body));
                false
            }
            ExprKind::Repeat { count, body } => {
                self.ex(st, count);
                self.lint_block(st, body);
                false
            }
            ExprKind::Try { body, catch } => {
                let d = self.lint_block(st, body);
                // A caught error comes from an effect: what it says is derived.
                let c = match catch {
                    Catch::Arms(arms) => self.arms(st, true, arms),
                    Catch::Bind { name, body } => {
                        Self::bind(st, name.span);
                        Self::guarded(st, (true, true), |st| self.lint_block(st, body));
                        true
                    }
                };
                d || c
            }
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => {
                self.ex(st, duration);
                let a = self.lint_block(st, body);
                else_.as_ref().is_some_and(|b| self.lint_block(st, b)) || a
            }
            ExprKind::With { config, body } => {
                self.fields(st, &config.fields);
                self.lint_block(st, body)
            }
            ExprKind::Closure { params, body } => {
                for p in params {
                    Self::bind(st, p.pattern.span);
                }
                st.acc.push(Effects::NONE);
                st.returned.push(false);
                let outer = std::mem::take(&mut st.propagated);
                let gives = self.ex(st, body);
                st.propagated = outer;
                let returned = st.returned.pop().unwrap_or(true);
                let made = st.acc.pop().unwrap_or(Effects::ALL);
                st.closures.insert((e.span.start, e.span.end), made);
                st.closure_derived
                    .insert((e.span.start, e.span.end), gives || returned);
                false
            }
            ExprKind::FnExpr { params, body, .. } => {
                for p in params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                st.acc.push(Effects::NONE);
                st.returned.push(false);
                let gives = self.lint_block(st, body);
                let returned = st.returned.pop().unwrap_or(true);
                let made = st.acc.pop().unwrap_or(Effects::ALL);
                st.closures.insert((e.span.start, e.span.end), made);
                st.closure_derived
                    .insert((e.span.start, e.span.end), gives || returned);
                false
            }
            ExprKind::Prompt(body) => self.prompt(st, body),
        }
    }

    /// Whether a value of type `t` may hold a function: a function or harness, or a list,
    /// option, map, tuple, record, task or enum argument that holds one (`[fn() -> T]`,
    /// `Check<T>`'s `run`, `Stop`'s `until`). Deeper than [`MAX_FN_DEPTH`], it may.
    fn holds_fn(&self, t: TypeId, depth: usize) -> bool {
        self.holds_fn_in(t, depth, &mut Vec::new())
    }

    /// [`Checker::holds_fn`], looking into each enum's variant payloads once (`seen` stops a
    /// recursive enum; a payload's own type parameters are covered by the enum's arguments).
    fn holds_fn_in(&self, t: TypeId, depth: usize, seen: &mut Vec<EnumId>) -> bool {
        if depth > MAX_FN_DEPTH {
            return true;
        }
        let deeper = depth + 1;
        match self.types.get(t) {
            Ty::Fn(..) | Ty::Harness(..) => true,
            Ty::Option(a)
            | Ty::List(a)
            | Ty::Task(a)
            | Ty::Computed(a)
            | Ty::Untrusted(a)
            | Ty::Secret(a) => self.holds_fn_in(*a, deeper, seen),
            Ty::Map(k, v) => {
                self.holds_fn_in(*k, deeper, seen) || self.holds_fn_in(*v, deeper, seen)
            }
            Ty::Tuple(items) => items.iter().any(|i| self.holds_fn_in(*i, deeper, seen)),
            Ty::Record(fields) => fields.iter().any(|f| self.holds_fn_in(f.ty, deeper, seen)),
            Ty::Enum(id, args) => {
                if args.iter().any(|a| self.holds_fn_in(*a, deeper, seen)) {
                    return true;
                }
                if seen.contains(id) {
                    return false;
                }
                seen.push(*id);
                self.types
                    .enum_def(*id)
                    .variants
                    .iter()
                    .filter_map(|v| v.payload)
                    .any(|p| self.holds_fn_in(p, deeper, seen))
            }
            _ => false,
        }
    }

    /// What calling the function values `e` holds may do, joined: a closure's calls (when
    /// `closures`; a closure written as a call's argument is linted in place instead), a
    /// declaration's summary, a built-in's effects, a local bound to such values; everything
    /// for a harness, or for a function value whose origin is unknown (a parameter, a field, a
    /// call's result). Lists, tuples and records written out are looked into. `None` when `e`
    /// holds no function.
    fn held_fn_effects(&self, st: &St<'_>, e: &Expr, closures: bool) -> Option<Effects> {
        let join = |acc: Option<Effects>, more: Option<Effects>| match (acc, more) {
            (Some(a), Some(b)) => Some(a.union(b)),
            (a, b) => a.or(b),
        };
        match &e.kind {
            ExprKind::Paren(inner) => self.held_fn_effects(st, inner, closures),
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => {
                closures.then(|| {
                    st.closures
                        .get(&(e.span.start, e.span.end))
                        .copied()
                        .unwrap_or(Effects::ALL)
                })
            }
            ExprKind::Tuple(items) => items.iter().fold(None, |acc, i| {
                join(acc, self.held_fn_effects(st, i, closures))
            }),
            ExprKind::List(items) => items.iter().fold(None, |acc, i| {
                join(acc, self.held_fn_effects(st, &i.expr, closures))
            }),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                lit.fields.iter().fold(None, |acc, f| {
                    let more = match f {
                        FieldInit::Field { value, .. } | FieldInit::Spread(value) => {
                            self.held_fn_effects(st, value, closures)
                        }
                        FieldInit::Shorthand(name) => self.value_fn_effects(st, name.span),
                    };
                    join(acc, more)
                })
            }
            _ => self.value_fn_effects(st, e.span),
        }
    }

    /// What calling the function values held by the value at `span` may do, from its type and
    /// what it resolved to.
    fn value_fn_effects(&self, st: &St<'_>, span: Span) -> Option<Effects> {
        let table = &self.tables[st.module.0];
        let ty = *table.types.get(&Key::from(span))?;
        if !self.holds_fn(ty, 0) {
            return None;
        }
        if matches!(self.types.get(ty), Ty::Harness(..)) {
            return Some(Effects::ALL);
        }
        let known = match table.res.get(&Key::from(span)) {
            Some(Res::Local(l)) => st.fn_locals.get(l).copied(),
            Some(Res::Item(r)) if matches!(self.types.get(ty), Ty::Fn(..)) => {
                Some(match (r.origin, self.sig(*r)) {
                    (Origin::Std(_), ItemSig::Fn(sig)) => sig.traits.effects,
                    (Origin::Module(m), _) => st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .map_or(Effects::ALL, |s| s.effects),
                    _ => Effects::ALL,
                })
            }
            _ => None,
        };
        Some(known.unwrap_or(Effects::ALL))
    }

    /// Whether a built-in is a callback combinator whose result is its callbacks' (`retry`, the
    /// scheduler's `par`, `race`, `par_map`, `timeout`): `@local`, of no effect kind but
    /// `other`, and taking a function. Its result is derived exactly when a callback's is, as
    /// for a pure combinator (`result`, `fallback`).
    fn combinator(&self, sig: &crate::check::FnSig) -> bool {
        sig.traits.local
            && sig.traits.effects == Effects::OTHER
            && sig.params.iter().any(|p| self.holds_fn(p.ty, 0))
    }

    /// Whether a call may call into its arguments: a call of a function value (its parameters
    /// are not known), or of a declaration one of whose parameters may hold a function
    /// (`retry`'s `f`, `par`'s `fs`, `think.until`'s `stop`, a program's `f: fn(T) -> ()`).
    /// When it may, every argument and the receiver count, by what they actually hold, so a
    /// function inside a generic argument (`each([go], invoke)`) is seen too; a declaration
    /// that cannot call anything (`meta.signature`'s `h: H`) calls none of them.
    fn calls_into_args(&self, info: Option<&crate::tables::CallInfo>) -> bool {
        let Some(r) = info.and_then(|i| i.callee) else {
            return true;
        };
        let ItemSig::Fn(sig) = self.sig(r) else {
            return true;
        };
        sig.params.iter().any(|p| self.holds_fn(p.ty, 0))
    }

    /// Records what a local bound by `let` to a function value may do when called.
    fn bind_fn_value(&self, st: &mut St<'_>, pattern: Span, value: &Expr) {
        let Some(effects) = self.held_fn_effects(st, value, true) else {
            return;
        };
        let from = st.binds.partition_point(|(s, _, _)| *s < pattern.start);
        let inside: Vec<LocalId> = st.binds[from..]
            .iter()
            .take_while(|(start, _, _)| *start <= pattern.end)
            .filter(|(_, end, _)| *end <= pattern.end)
            .map(|(_, _, l)| *l)
            .collect();
        if let [local] = inside.as_slice() {
            st.fn_locals.insert(*local, effects);
            let derived = self.held_fn_derived(st, value);
            if st.fn_derived.insert(*local, derived) != Some(derived) {
                st.changed = true;
            }
        }
    }

    /// Whether calling a function value `e` holds may return a derived value: a closure whose
    /// result is derived, a local bound to one, a declaration or built-in whose result is (one
    /// that makes effects, other than the person's answers), and any function value of unknown
    /// origin. Lists, tuples and records written out are looked into.
    fn held_fn_derived(&self, st: &St<'_>, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Paren(inner) => self.held_fn_derived(st, inner),
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => st
                .closure_derived
                .get(&(e.span.start, e.span.end))
                .copied()
                .unwrap_or(true),
            ExprKind::Tuple(items) => items.iter().any(|i| self.held_fn_derived(st, i)),
            ExprKind::List(items) => items.iter().any(|i| self.held_fn_derived(st, &i.expr)),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                lit.fields.iter().any(|f| match f {
                    FieldInit::Field { value, .. } | FieldInit::Spread(value) => {
                        self.held_fn_derived(st, value)
                    }
                    FieldInit::Shorthand(name) => self.value_fn_derived(st, name.span),
                })
            }
            _ => self.value_fn_derived(st, e.span),
        }
    }

    /// [`Checker::held_fn_derived`] for the value at `span`, from its type and resolution.
    fn value_fn_derived(&self, st: &St<'_>, span: Span) -> bool {
        let table = &self.tables[st.module.0];
        let Some(ty) = table.types.get(&Key::from(span)).copied() else {
            return false;
        };
        if !self.holds_fn(ty, 0) {
            return false;
        }
        match table.res.get(&Key::from(span)) {
            Some(Res::Local(l)) => st.fn_derived.get(l).copied().unwrap_or(true),
            Some(Res::Item(r)) if matches!(self.types.get(ty), Ty::Fn(..)) => {
                match (r.origin, self.sig(*r)) {
                    (Origin::Std(_), ItemSig::Fn(sig)) => {
                        let pure = matches!(sig.kind, FnKind::Builtin { pure: true });
                        !pure && !sig.traits.user
                    }
                    (Origin::Module(m), _) => st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .is_none_or(|s| !s.effects.is_empty()),
                    _ => true,
                }
            }
            _ => true,
        }
    }

    /// Walks a call's arguments; whether one is derived. A branching combinator's callback runs
    /// on one branch of its receiver: it is guarded by it, a model-only guard when the receiver
    /// is derived.
    fn walk_args(
        &self,
        st: &mut St<'_>,
        args: &[ast::Arg],
        branching: bool,
        has_receiver: bool,
        mut from_receiver: bool,
    ) -> bool {
        let outer = std::mem::take(&mut st.propagated);
        let mut pushed = false;
        let mut d = false;
        for (k, a) in args.iter().enumerate() {
            let callback = branching && (k > 0 || has_receiver);
            let x = if callback {
                Self::guarded(st, (from_receiver, from_receiver), |st| {
                    self.ex(st, &a.value)
                })
            } else {
                self.ex(st, &a.value)
            };
            if branching && k == 0 && !has_receiver {
                from_receiver = x;
            }
            d |= x;
            // An argument after one holding a `?` on a derived `Result` runs only if it held.
            if st.propagated && !pushed {
                st.guards.push((true, true));
                pushed = true;
            }
        }
        if pushed {
            st.guards.pop();
        }
        st.propagated |= outer;
        d
    }

    /// A call: walks its parts, reports it if it is a watched effect under model-only guards,
    /// and says whether its result is derived.
    #[allow(
        clippy::too_many_lines,
        reason = "one walk of a call: effects, derived, guards, then the instance rules"
    )]
    fn lint_call(
        &self,
        st: &mut St<'_>,
        span: Span,
        callee: Option<&Expr>,
        args: &[ast::Arg],
        (receiver, lhs): (bool, Option<Span>),
    ) -> bool {
        let mut d = receiver;
        let info = self.tables[st.module.0].calls.get(&Key::from(span));
        let has_receiver = info.is_some_and(|i| i.args.contains(&ArgSource::Receiver));
        let branching = info
            .and_then(|i| i.callee)
            .is_some_and(|r| self.branching(r));
        let mut from_receiver = receiver;
        if let Some(c) = callee {
            let dc = match &c.kind {
                ExprKind::Member { object, .. } => {
                    let module = matches!(
                        self.tables[st.module.0].res.get(&Key::from(object.span)),
                        Some(Res::Module(_))
                    );
                    !module && self.ex(st, object)
                }
                ExprKind::Name(_) => self.ex_inner(st, c),
                _ => self.ex(st, c),
            };
            if has_receiver {
                from_receiver |= dc;
            }
            d |= dc;
        }
        d |= self.walk_args(st, args, branching, has_receiver, from_receiver);
        let model_only = !st.guards.is_empty() && st.guards.iter().all(|(_, model)| *model);
        let (effects, derived) = if let Some(r) = info.and_then(|i| i.callee) {
            match (r.origin, self.sig(r)) {
                (Origin::Std(_), ItemSig::Fn(sig)) => {
                    if let Some(kind) = sig.traits.audited {
                        Self::trust_site(st, span, kind, model_only);
                    }
                    let pure = matches!(sig.kind, FnKind::Builtin { pure: true });
                    (
                        sig.traits.effects,
                        d || (!pure && !sig.traits.user && !self.combinator(sig)),
                    )
                }
                (Origin::Module(m), ItemSig::Fn(sig)) => {
                    let effects = st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .map_or(Effects::ALL, |s| s.effects);
                    let harness = sig.kind == FnKind::Harness;
                    (effects, d || harness || !effects.is_empty())
                }
                _ => (Effects::NONE, true),
            }
        } else {
            // A call of a function value: what the value is known to do (a closure or a
            // declaration bound to a local), else anything.
            let effects = callee
                .and_then(|c| self.held_fn_effects(st, c, true))
                .unwrap_or(Effects::NONE);
            (effects, true)
        };
        // Function values passed to a call run when it calls them (`retry(go)`): what they may
        // do counts here. A closure written at the call is linted in place instead.
        let mut effects = effects;
        let mut derived = derived;
        if self.calls_into_args(info) {
            for a in args {
                if let Some(more) = self.held_fn_effects(st, &a.value, false) {
                    effects = effects.union(more);
                }
                // A combinator's result is what its callbacks return (`fallback`, `result`,
                // `timeout`), whether it is pure or not.
                derived |= self.held_fn_derived(st, &a.value);
            }
            // The receiver: a pipe's left side (`go |> retry()`), or a method call's object.
            let receiver_at = lhs.or(match callee.map(|c| &c.kind) {
                Some(ExprKind::Member { object, .. })
                    if info.is_some_and(|i| i.args.contains(&ArgSource::Receiver)) =>
                {
                    Some(object.span)
                }
                _ => None,
            });
            if let Some(more) = receiver_at.and_then(|at| self.value_fn_effects(st, at)) {
                effects = effects.union(more);
            }
            derived |= receiver_at.is_some_and(|at| self.value_fn_derived(st, at));
        }
        if let Some(top) = st.acc.last_mut() {
            *top = top.union(effects);
        }
        if st.collect && effects.intersects(Effects::GUARDED) && model_only {
            let kinds: Vec<&str> = effects
                .names()
                .into_iter()
                .filter(|n| !matches!(*n, "model" | "other" | "secrecy_sink"))
                .collect();
            st.warnings.push((
                span,
                format!(
                    "this effect ({}) is guarded only by a condition derived from model or tool \
                     output; check the decision is meant to be the model's \
                     (`@allow(model_guard)` on the item silences this)",
                    kinds.join(", ")
                ),
            ));
        }
        if st.collect {
            if effects.intersects(Effects::SINK) {
                self.secret_into_generic(st, span, callee, args, lhs, info);
            }
            Self::note_quote_instance(st, span, info);
        }
        derived
    }

    /// Notes a call of a generic declaration that may restore a value of its type parameters,
    /// for [`Checker::quote_instances`].
    fn note_quote_instance(st: &mut St<'_>, span: Span, info: Option<&crate::tables::CallInfo>) {
        if let Some(info) = info
            && let Some(ItemRef {
                origin: Origin::Module(m),
                index,
            }) = info.callee
            && !info.type_args.is_empty()
            && let Some(kinds) = st
                .results
                .summaries
                .get(&(m, index))
                .map(|s| s.quote_generic)
            && kinds != 0
        {
            st.quotes.push((span, info.type_args.clone(), kinds));
        }
    }

    /// A trust site decided by a model's own signal (`C0053`): the site is audited
    /// already; this tells the reviewer what decided it.
    fn trust_site(st: &mut St<'_>, span: Span, kind: crate::builtins::TrustKind, model_only: bool) {
        if st.collect && model_only {
            st.trust.push((
                span,
                format!(
                    "this `{}` is guarded only by a condition derived from model or tool output                      (a model's confidence or answer decides the conversion); check the                      decision is meant to be the model's (`@allow(model_guard)` on the item                      silences this)",
                    kind.name()
                ),
            ));
        }
    }

    /// A statically secret value passed for a generic parameter of a declaration that may
    /// reach a secrecy sink ([`Effects::SINK`]) is refused (`C0037`): the callee's body is
    /// checked at its type parameter, which carries no label, so it cannot refuse the sink
    /// itself. A call whose type arguments hold a secret some other way (from the expected
    /// type, a turbofish) is refused at the call. (A parameter declared `Secret<…>` is checked
    /// in the callee; the built-in secrecy sinks refuse their own arguments.)
    fn secret_into_generic(
        &self,
        st: &mut St<'_>,
        span: Span,
        callee: Option<&Expr>,
        args: &[ast::Arg],
        lhs: Option<Span>,
        info: Option<&crate::tables::CallInfo>,
    ) {
        let Some(info) = info else {
            return;
        };
        let Some(r) = info.callee else {
            return;
        };
        let (Origin::Module(_), ItemSig::Fn(sig)) = (r.origin, self.sig(r)) else {
            return;
        };
        let table = &self.tables[st.module.0];
        let mut found = false;
        for (param, source) in sig.params.iter().zip(&info.args) {
            if !self.types.has_params(param.ty) {
                continue;
            }
            let at = match source {
                ArgSource::Arg(k) => args.get(*k).map(|a| a.value.span),
                ArgSource::Receiver => lhs.or(match callee.map(|c| &c.kind) {
                    Some(ExprKind::Member { object, .. }) => Some(object.span),
                    _ => None,
                }),
                ArgSource::Default => None,
            };
            let Some(at) = at else {
                continue;
            };
            if table
                .types
                .get(&Key::from(at))
                .is_some_and(|t| self.types.secret_inside(*t))
            {
                found = true;
                st.errors.push((
                    at,
                    format!(
                        "a secret cannot be passed for the generic parameter `{}` of a function \
                         that may reach a secrecy sink (a model, a tool, the network, a \
                         command, a write, delegation): it could send the secret on \
                         (`declassify` asks the user)",
                        param.name
                    ),
                ));
            }
        }
        if !found && info.type_args.iter().any(|t| self.types.secret_inside(*t)) {
            st.errors.push((span, SECRET_INSTANCE.to_owned()));
        }
    }
}
