//! Expressions, checked bidirectionally: each is checked with the type expected where it
//! stands, when there is one, which literals, closures, records, lists, `none`, contextual
//! variants and generic calls use; the result is the expression's own type, which the caller
//! relates to what it expected.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ExprKind};

use crate::body::Body;
use crate::check::Checker;
use crate::diag::Code;
use crate::types::{Erase, TypeId};

mod control;
mod functional;
mod literals;
mod operators;
mod prompts;

impl Checker<'_> {
    /// Checks `e`, with the type expected where it stands if there is one, and records its
    /// type.
    pub(crate) fn expr(&mut self, b: &mut Body, e: &Expr, expected: Option<TypeId>) -> TypeId {
        let origin = b.origin();
        if !self.enter(origin, e.span) {
            return TypeId::ERROR;
        }
        let expected = expected.map(|t| self.types.resolve(t));
        let ty = self.expr_inner(b, e, expected);
        self.leave();
        self.check_limits(origin, e.span);
        self.record_type(b.module, e.span, ty);
        ty
    }

    /// Checks `e` against `want`, reporting a mismatch; returns `e`'s own type.
    pub(crate) fn expect(&mut self, b: &mut Body, e: &Expr, want: TypeId) -> TypeId {
        let got = self.expr(b, e, Some(want));
        self.mismatch(b, e.span, got, want);
        got
    }

    /// [`crate::types::Types::join`] of `x` and `y` at `span`. A join that takes a harness value to a
    /// function type (`harness <: fn`) is a flow of the harness into a plain function value, so
    /// it is noted like `mismatch_at` notes one (`C0062`).
    pub(crate) fn join_at(&mut self, b: &Body, span: Span, x: TypeId, y: TypeId) -> Option<TypeId> {
        let erased_before = std::mem::take(&mut self.types.erased_harness);
        let joined = self.types.join(&mut self.memo, x, y);
        let erased = std::mem::replace(&mut self.types.erased_harness, erased_before);
        if joined.is_some() && erased {
            self.harness_erased(b, span);
        }
        joined
    }

    /// Reports `got` where `want` was expected, unless `got` is a subtype of it.
    pub(crate) fn mismatch(&mut self, b: &Body, span: Span, got: TypeId, want: TypeId) -> bool {
        self.mismatch_at(b, span, got, want, None)
    }

    /// [`Checker::mismatch`] for a position the message names ("the `system` section").
    /// A value that would fit but for its trust labels is a taint error (`C0035`), and one
    /// that would fit but for a secrecy label a secrecy error (`C0037`): the sinks of chapter
    /// 03 are trusted (or unlabelled) positions, so this is where they are refused.
    pub(crate) fn mismatch_at(
        &mut self,
        b: &Body,
        span: Span,
        got: TypeId,
        want: TypeId,
        position: Option<&str>,
    ) -> bool {
        let erased_before = std::mem::take(&mut self.types.erased_harness);
        let fits = self.types.subtype(&mut self.memo, got, want);
        let erased = std::mem::replace(&mut self.types.erased_harness, erased_before);
        if fits {
            if erased {
                self.harness_erased(b, span);
            }
            return true;
        }
        let want = self.types.resolve(want);
        let got = self.types.resolve(got);
        let code = self.classify(got, want);
        let (shown_got, shown_want) = (self.types.display(got), self.types.display(want));
        let at = position.map_or_else(String::new, |p| format!(" in {p}"));
        let message = match code {
            Code::Untrusted => format!(
                "expected `{shown_want}`{at}, found `{shown_got}`: untrusted text cannot reach a \
                 trusted position (convert it with an audited `trust` or `as_task`, or frame it \
                 in a `data` section)"
            ),
            Code::Secret => format!(
                "expected `{shown_want}`{at}, found `{shown_got}`: a secret cannot reach a \
                 position that is not labelled secret (`declassify` asks the user)"
            ),
            _ => format!("expected `{shown_want}`{at}, found `{shown_got}`"),
        };
        self.report(b.origin(), code, span, message);
        false
    }

    /// Why `got` does not fit `want`: only its trust labels (`C0035`), only its secrecy
    /// labels (`C0037`), or its shape (`C0004`).
    fn classify(&mut self, got: TypeId, want: TypeId) -> Code {
        if self.types.has_vars(got) || self.types.has_vars(want) {
            return Code::Mismatch;
        }
        let (g, w) = (
            self.types.erase(got, Erase::Trust),
            self.types.erase(want, Erase::Trust),
        );
        let untrusted = (g != got || w != want) && self.types.subtype_quiet(&mut self.memo, g, w);
        if untrusted {
            return Code::Untrusted;
        }
        if self.types.secret_inside(got) {
            let (g, w) = (
                self.types.erase(g, Erase::Secret),
                self.types.erase(w, Erase::Secret),
            );
            if self.types.subtype_quiet(&mut self.memo, g, w) {
                return Code::Secret;
            }
        }
        Code::Mismatch
    }

    /// A `do` block: a chain block when it binds, else a plain block.
    fn do_expr(&mut self, b: &mut Body, block: &ast::Block, expected: Option<TypeId>) -> TypeId {
        b.in_do += 1;
        let t = if block
            .stmts
            .iter()
            .any(|s| matches!(s.kind, ast::StmtKind::Bind { .. }))
        {
            self.chain_block(b, block, expected)
        } else {
            self.block(b, block, expected)
        };
        b.in_do -= 1;
        t
    }

    /// `par`: a tuple of the parts' types, each checked as a branch.
    fn par_expr(
        &mut self,
        b: &mut Body,
        items: &[Expr],
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        if items.len() > 8 {
            self.report(
                b.origin(),
                Code::TupleArity,
                span,
                format!(
                    "`par` gives a tuple, of at most 8 values, not {}",
                    items.len()
                ),
            );
        }
        let wants = self.tuple_expectation(expected, items.len());
        b.branch += 1;
        let ts = items
            .iter()
            .zip(wants)
            .map(|(x, want)| self.expr(b, x, want))
            .collect();
        b.branch -= 1;
        self.types.tuple(ts)
    }

    /// `with_timeout`: the body and its `else` block joined into one type.
    fn with_timeout_expr(
        &mut self,
        b: &mut Body,
        (duration, body, else_): (&Expr, &ast::Block, Option<&ast::Block>),
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        self.expect(b, duration, TypeId::DURATION);
        let first = self.block(b, body, expected);
        match else_ {
            Some(other) => {
                let second = self.block(b, other, expected);
                self.join_all(
                    b,
                    &[(first, body.span), (second, other.span)],
                    expected,
                    span,
                )
            }
            None => first,
        }
    }

    /// `with`: the configuration is a harness configuration; the body is a block.
    fn with_expr(
        &mut self,
        b: &mut Body,
        config: &ast::RecordLit,
        body: &ast::Block,
        expected: Option<TypeId>,
    ) -> TypeId {
        let want = self.known_type("HarnessConfig");
        let got = self.record_lit(b, config, Some(want), Code::RecordFields);
        self.mismatch(b, config.span, got, want);
        self.config_rules(b, config, false);
        let outer = b.capped;
        b.capped |= crate::body::caps_a_loop(config);
        let ty = self.block(b, body, expected);
        b.capped = outer;
        ty
    }

    /// `continue`: refused outside a loop, and where a sugar's body has become a closure.
    fn continue_expr(&mut self, b: &mut Body, span: Span) -> TypeId {
        if let Some(what) = b
            .fns
            .last()
            .filter(|f| f.loops.is_empty())
            .and_then(|f| f.sugar.clone())
        {
            self.report(
                b.origin(),
                Code::MisplacedJump,
                span,
                format!(
                    "`continue` cannot leave {what}, whose body becomes a closure; use a `for` loop"
                ),
            );
        } else if b.fns.last().is_none_or(|f| f.loops.is_empty()) {
            self.report(
                b.origin(),
                Code::MisplacedJump,
                span,
                "`continue` outside a loop".to_owned(),
            );
        }
        TypeId::NEVER
    }

    /// `_`: the hole of the innermost implicit closure.
    fn placeholder_expr(&mut self, b: &mut Body, span: Span) -> TypeId {
        if let Some(id) = b.holes.last().copied() {
            self.res(b, span, crate::tables::Res::Local(id));
            self.local_info(b, id).ty
        } else {
            self.report(
                b.origin(),
                Code::UnknownName,
                span,
                "`_` here belongs to no implicit closure".to_owned(),
            );
            TypeId::ERROR
        }
    }

    /// `for`: the pattern binds an element of the iterated value, in a scope of its own.
    fn for_expr(
        &mut self,
        b: &mut Body,
        pattern: &ast::Pattern,
        iter: &Expr,
        body: &ast::Block,
    ) -> TypeId {
        b.push_scope();
        let elem = self.iterated(b, iter);
        self.irrefutable_binding(b, pattern, elem);
        self.loop_body(b, body, false, None);
        b.pop_scope();
        TypeId::UNIT
    }

    fn while_expr(&mut self, b: &mut Body, cond: &ast::Condition, body: &ast::Block) -> TypeId {
        b.push_scope();
        self.condition(b, cond);
        self.loop_body(b, body, false, None);
        b.pop_scope();
        TypeId::UNIT
    }

    fn repeat_expr(&mut self, b: &mut Body, count: &Expr, body: &ast::Block) -> TypeId {
        self.expect(b, count, TypeId::INT);
        self.loop_body(b, body, false, None);
        TypeId::UNIT
    }

    fn race_expr(
        &mut self,
        b: &mut Body,
        items: &[Expr],
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        b.branch += 1;
        let found: Vec<(TypeId, Span)> = items
            .iter()
            .map(|x| (self.expr(b, x, expected), x.span))
            .collect();
        b.branch -= 1;
        self.join_all(b, &found, expected, span)
    }

    fn raise_expr(&mut self, b: &mut Body, value: &Expr) -> TypeId {
        let error = self.known_type("Error");
        self.expect(b, value, error);
        TypeId::NEVER
    }

    /// The type of one expression, by kind: the larger forms are checked by their own methods.
    fn expr_inner(&mut self, b: &mut Body, e: &Expr, expected: Option<TypeId>) -> TypeId {
        match &e.kind {
            ExprKind::Error => TypeId::ERROR,
            ExprKind::Lit(lit) => self.literal(b, lit, expected, e.span),
            ExprKind::Name(id) => self.name_expr(b, id, expected, e.span),
            ExprKind::Paren(inner) => self.expr(b, inner, expected),
            ExprKind::Tuple(items) => self.tuple(b, items, expected, e.span),
            ExprKind::List(items) => self.list(b, items, expected, e.span),
            ExprKind::Record(lit) => self.record_lit(b, lit, expected, Code::RecordFields),
            ExprKind::Variant { path, fields } => {
                self.variant_lit(b, path, fields, expected, e.span)
            }
            ExprKind::Block(block) => self.block(b, block, expected),
            ExprKind::Do(block) => self.do_expr(b, block, expected),
            ExprKind::Unary { op, operand } => self.unary(b, *op, operand),
            ExprKind::Binary { op, lhs, rhs } => self.binary(b, e, *op, lhs, rhs, expected),
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => self.call(b, e, callee, type_args, args, expected),
            ExprKind::Member {
                object,
                name,
                optional,
            } => self.member(b, e, object, name, *optional, expected),
            ExprKind::Index { object, index } => self.index(b, object, index, e.span),
            ExprKind::WithOverride { call, config } => {
                self.with_override(b, call, config, expected)
            }
            ExprKind::If { cond, then, else_ } => {
                self.if_expr(b, cond, then, else_.as_deref(), expected, e.span)
            }
            ExprKind::Match { scrutinee, arms } => {
                self.match_expr(b, scrutinee, arms, expected, e.span)
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => self.for_expr(b, pattern, iter, body),
            ExprKind::While { cond, body } => self.while_expr(b, cond, body),
            ExprKind::Loop(body) => self
                .loop_body(b, body, true, expected)
                .unwrap_or(TypeId::NEVER),
            ExprKind::Repeat { count, body } => self.repeat_expr(b, count, body),
            ExprKind::Try { body, catch } => self.try_expr(b, body, catch, expected, e.span),
            ExprKind::Par(items) => self.par_expr(b, items, expected, e.span),
            ExprKind::Race(items) => self.race_expr(b, items, expected, e.span),
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => self.with_timeout_expr(b, (duration, body, else_.as_ref()), expected, e.span),
            ExprKind::With { config, body } => self.with_expr(b, config, body, expected),
            ExprKind::Closure { params, body } => self.closure(b, params, body, expected),
            ExprKind::FnExpr { params, ret, body } => self.fn_expr(b, params, ret.as_ref(), body),
            ExprKind::Prompt(body) => self.prompt_body(b, body),
            ExprKind::Return(value) => {
                self.return_expr(b, value.as_deref(), e.span);
                TypeId::NEVER
            }
            ExprKind::Break(value) => {
                self.break_expr(b, value.as_deref(), e.span);
                TypeId::NEVER
            }
            ExprKind::Continue => self.continue_expr(b, e.span),
            ExprKind::Raise(value) => self.raise_expr(b, value),
            ExprKind::Comprehension { element, clauses } => {
                self.comprehension(b, element, clauses, expected)
            }
            ExprKind::Placeholder => self.placeholder_expr(b, e.span),
            ExprKind::Implicit { hole, body } => self.implicit(b, *hole, body, expected, None),
            ExprKind::Receiver => b.stages.last().copied().unwrap_or(TypeId::ERROR),
            ExprKind::Propagate(inner) => self.propagate(b, e.span, inner, expected),
        }
    }
}
