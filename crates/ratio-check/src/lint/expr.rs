//! The walk of one expression: derived and stated flows by kind of expression.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, BinaryOp, Catch, Condition, Else, Expr, ExprKind};

use crate::analysis::Effects;
use crate::check::Checker;
use crate::stated::{Dep, Flow, STATED_EFFECTS};
use crate::tables::{Key, Res};

use super::{Guard, St, block_diverges, diverges, span_key};

impl Checker<'_> {
    /// The derived and stated flow of one expression, by kind: the larger forms are walked by
    /// the `ex_*` methods below.
    pub(super) fn ex_inner(&self, st: &mut St<'_>, e: &Expr) -> Flow {
        match &e.kind {
            ExprKind::Lit(ast::Lit::Str(s)) => self.ex_str(st, s),
            ExprKind::Lit(_) | ExprKind::Error | ExprKind::Continue => Flow::CLEAN,
            ExprKind::Receiver => st.stages.last().copied().unwrap_or(Flow::ALL),
            ExprKind::Comprehension { element, clauses } => {
                self.lint_comprehension(st, element, clauses)
            }
            ExprKind::Propagate(x) => self.ex_propagate(st, x, e.span),
            ExprKind::Implicit { hole, body } => self.ex_implicit(st, e, *hole, body),
            ExprKind::Placeholder | ExprKind::Name(_) => self.name_flow(st, e, true),
            ExprKind::Paren(x) => self.ex(st, x),
            ExprKind::Raise(x) => self.ex_raise(st, x),
            ExprKind::Return(x) => self.ex_return(st, e.span, x.as_deref()),
            ExprKind::Break(x) => self.ex_break(st, e.span, x.as_deref()),
            // Every part is walked (for its effects), so no short circuit.
            ExprKind::Tuple(xs) => self.siblings(st, xs.iter()),
            ExprKind::Par(xs) | ExprKind::Race(xs) => self.ex_all(st, xs.iter()),
            ExprKind::List(items) => self.ex_all(st, items.iter().map(|x| &x.expr)),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                self.fields(st, &lit.fields)
            }
            ExprKind::Block(b) | ExprKind::Do(b) => self.lint_block(st, b),
            ExprKind::Loop(b) => self.ex_loop(st, b),
            ExprKind::Unary { operand, .. } => self.ex(st, operand),
            ExprKind::Binary { op, lhs, rhs } => self.ex_binary(st, e, *op, lhs, rhs),
            ExprKind::Call { callee, args, .. }
                if self.table_of(st.module).sugar.get(&Key::from(e.span))
                    == Some(&crate::tables::Sugar::UnwrapOr) =>
            {
                self.ex_unwrap_or(st, callee, args)
            }
            ExprKind::Call { callee, args, .. } => {
                self.lint_call(st, e.span, Some(callee), args, (Flow::CLEAN, None))
            }
            ExprKind::Member { object, name, .. } => self.ex_member(st, e, object, name),
            ExprKind::Index { object, index } => {
                let a = self.ex(st, object);
                self.ex(st, index) | a
            }
            ExprKind::WithOverride { call, config } => {
                let a = self.ex(st, call);
                self.fields(st, &config.fields) | a
            }
            ExprKind::If { cond, then, else_ } => self.ex_if(st, cond, then, else_.as_deref()),
            ExprKind::Match { scrutinee, arms } => self.ex_match(st, scrutinee, arms),
            ExprKind::For {
                pattern,
                iter,
                body,
            } => self.ex_for(st, pattern, iter, body),
            ExprKind::While { cond, body } => self.ex_while(st, cond, body),
            ExprKind::Repeat { count, body } => self.ex_repeat(st, count, body),
            ExprKind::Try { body, catch } => self.ex_try(st, e.span, body, catch),
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => self.ex_timeout(st, duration, body, else_.as_ref()),
            ExprKind::With { config, body } => {
                self.fields(st, &config.fields);
                self.lint_block(st, body)
            }
            ExprKind::Closure { params, body } => self.ex_closure(st, e, params, body),
            ExprKind::FnExpr { params, body, .. } => self.ex_fn_expr(st, e, params, body),
            ExprKind::Prompt(body) => self.prompt(st, body),
        }
    }

    /// The joined flow of expressions that are all walked (for their effects), in order.
    fn ex_all<'e>(&self, st: &mut St<'_>, xs: impl Iterator<Item = &'e Expr>) -> Flow {
        let mut d = Flow::CLEAN;
        for x in xs {
            d |= self.ex(st, x);
        }
        d
    }

    /// `repeat n { … }`: the count's flow guards the body.
    fn ex_repeat(&self, st: &mut St<'_>, count: &Expr, body: &ast::Block) -> Flow {
        let c = self.ex(st, count);
        st.breaks.push(Flow::CLEAN);
        Self::sguarded(st, c.choice(), |st| self.lint_block(st, body));
        st.breaks.pop();
        Flow::CLEAN
    }

    /// `with_timeout d { … } else { … }`.
    fn ex_timeout(
        &self,
        st: &mut St<'_>,
        duration: &Expr,
        body: &ast::Block,
        else_: Option<&ast::Block>,
    ) -> Flow {
        self.ex(st, duration);
        let a = self.lint_block(st, body);
        match else_ {
            Some(b) => self.lint_block(st, b) | a,
            None => a,
        }
    }

    /// `return x`: the value counts into the function's returned flow, under the guards.
    fn ex_return(&self, st: &mut St<'_>, span: Span, x: Option<&Expr>) -> Flow {
        let d = match x {
            Some(x) => self.ex(st, x),
            None => Flow::CLEAN,
        };
        let by = st.sguard();
        st.record_selection(span, by);
        if let Some(top) = st.returned.last_mut() {
            top.d |= d.d;
            top.s |= d.s | by;
            top.q |= d.q | by;
        }
        d
    }
    /// `break x`: the value counts into the loop's break flow, under the guards.
    fn ex_break(&self, st: &mut St<'_>, span: Span, x: Option<&Expr>) -> Flow {
        let d = match x {
            Some(x) => self.ex(st, x),
            None => Flow::CLEAN,
        };
        let by = st.sguard();
        st.record_selection(span, by);
        if let Some(top) = st.breaks.last_mut() {
            *top |= Flow {
                d: false,
                ..d.chosen(by)
            };
        }
        d
    }
    /// A binary operator: a pipe (the left side feeds the stage on the right), the short-circuit
    /// operators (the left side guards the right) and the rest (both sides walked).
    fn ex_binary(&self, st: &mut St<'_>, e: &Expr, op: BinaryOp, lhs: &Expr, rhs: &Expr) -> Flow {
        match op {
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
                        self.lint_call(st, e.span, Some(callee), args, (left, Some(lhs)))
                    }
                    _ => self.lint_call(st, e.span, Some(rhs), &[], (left, Some(lhs))),
                }
            }
            BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce => {
                let (gd, gm, gf) = self.cond(st, lhs);
                let r = Self::guarded(st, Guard::when((gd, gm), lhs.span), |st| {
                    Self::sguarded(st, gf.choice(), |st| self.ex(st, rhs))
                });
                Flow {
                    d: r.d || gd,
                    s: r.s | gf.s,
                    q: r.q | gf.q,
                }
            }
            _ => {
                let a = self.ex(st, lhs);
                self.ex(st, rhs) | a
            }
        }
    }
    /// `x.unwrap_or(d)`, which is `x ?? d`: `x` guards `d`.
    fn ex_unwrap_or(&self, st: &mut St<'_>, callee: &Expr, args: &[ast::Arg]) -> Flow {
        // `x.unwrap_or(d)` is `x ?? d`: `x` guards `d`.
        let (x, d) = match (&callee.kind, args) {
            (_, [x, d]) => (&x.value, &d.value),
            (ExprKind::Member { object, .. }, [d]) => (&**object, &d.value),
            _ => return Flow::ALL,
        };
        let (gd, gm, gf) = self.cond(st, x);
        let r = Self::guarded(st, Guard::when((gd, gm), x.span), |st| {
            Self::sguarded(st, gf.choice(), |st| self.ex(st, d))
        });
        Flow {
            d: r.d || gd,
            s: r.s | gf.s,
            q: r.q | gf.q,
        }
    }
    /// `if`, `if let` and `else`: the condition guards both branches; a branch that returns or
    /// raises gives no value, so the other is no choice.
    fn ex_if(
        &self,
        st: &mut St<'_>,
        cond: &Condition,
        then: &ast::Block,
        else_: Option<&Else>,
    ) -> Flow {
        let (guard, by) = match cond {
            Condition::Expr(c) => {
                let (gd, gm, gf) = self.cond(st, c);
                (Guard::when((gd, gm), c.span), gf.choice())
            }
            Condition::Let { pattern, value } => {
                let f = self.ex(st, value);
                let by = self.choice_of(st, value, f);
                let bind = if self.bind_exempt(st, value) {
                    Dep::NONE
                } else {
                    by
                };
                Self::bind(st, pattern.span, f.chosen(bind));
                (Guard::when((f.d, f.d), value.span), by)
            }
        };
        // A branch that returns or raises gives no value: the other is no choice.
        let gives = |b: Flow, div: bool| if div { Flow::derived(b.d) } else { b };
        let (then_div, else_div) = match else_ {
            Some(Else::Block(b)) => (block_diverges(then), block_diverges(b)),
            Some(Else::If(x)) => (block_diverges(then), diverges(x)),
            None => (false, false),
        };
        let inner = Self::guarded(st, guard, |st| {
            Self::sguarded(st, by, |st| {
                let a = gives(self.lint_block(st, then), then_div);
                let b = match else_ {
                    Some(Else::If(x)) => self.ex(st, x),
                    Some(Else::Block(b)) => self.lint_block(st, b),
                    None => Flow::CLEAN,
                };
                a | gives(b, else_div)
            })
        });
        let chosen = if then_div || else_div {
            inner
        } else {
            inner.chosen(by)
        };
        Flow {
            d: inner.d || guard.derived,
            ..chosen
        }
    }
    /// `while` and `while let`: the condition guards the body.
    fn ex_while(&self, st: &mut St<'_>, cond: &Condition, body: &ast::Block) -> Flow {
        let (guard, by) = match cond {
            Condition::Expr(c) => {
                let (gd, gm, gf) = self.cond(st, c);
                (Guard::when((gd, gm), c.span), gf.choice())
            }
            Condition::Let { pattern, value } => {
                let f = self.ex(st, value);
                let by = self.choice_of(st, value, f);
                Self::bind(st, pattern.span, f.chosen(by));
                (Guard::when((f.d, f.d), value.span), by)
            }
        };
        st.breaks.push(Flow::CLEAN);
        Self::guarded(st, guard, |st| {
            Self::sguarded(st, by, |st| self.lint_block(st, body))
        });
        st.breaks.pop();
        Flow::CLEAN
    }
    /// `try` and its `catch`: whether the body raised is the choice between the body's value and
    /// the catch's.
    fn ex_try(&self, st: &mut St<'_>, span: Span, body: &ast::Block, catch: &Catch) -> Flow {
        st.raised.push(Dep::NONE);
        st.acc.push(Effects::NONE);
        let d = self.lint_block(st, body);
        let made = st.acc.pop().unwrap_or(Effects::ALL);
        if let Some(top) = st.acc.last_mut() {
            *top = top.union(made);
        }
        let raised = st.raised.pop().unwrap_or(Dep::STATED);
        // Whether the body raised is the choice: a model's effect may fail on the
        // model's say, and a raise or a call may depend on what it was given.
        let by = raised
            | if made.intersects(STATED_EFFECTS) {
                Dep::STATED
            } else {
                Dep::NONE
            };
        if let Some(top) = st.raised.last_mut() {
            *top |= raised;
        }
        // A caught error comes from an effect: what it says is derived, and stated.
        let (c, catch_gives) = match catch {
            Catch::Arms(arms) => (
                self.arms(st, (Flow::stated(true), None), (by, by), arms),
                arms.iter().any(|a| !diverges(&a.body)),
            ),
            Catch::Bind { name, body } => {
                Self::bind(st, name.span, Flow::stated(true));
                let guard = Guard {
                    derived: true,
                    model_only: true,
                    subject: None,
                    condition: None,
                };
                let b = Self::guarded(st, guard, |st| {
                    Self::sguarded(st, by, |st| self.lint_block(st, body))
                });
                if block_diverges(body) {
                    (Flow::derived(true), false)
                } else {
                    (Flow { d: true, ..b }, true)
                }
            }
        };
        // Whether the body raised chooses between values only when both the body and
        // a catch give one: a catch that returns or raises is no choice.
        let body_gives = !block_diverges(body);
        let d = if body_gives { d } else { Flow::derived(d.d) };
        let choice = if body_gives && catch_gives {
            by
        } else {
            Dep::NONE
        };
        st.record_selection(span, choice);
        Flow {
            d: d.d || c.d,
            s: d.s | c.s | choice,
            q: d.q | c.q | choice,
        }
    }
    /// A closure: its parameters take the flows its callback row gives, and its body is walked
    /// with its own frames.
    fn ex_closure(
        &self,
        st: &mut St<'_>,
        e: &Expr,
        params: &[ast::ClosureParam],
        body: &Expr,
    ) -> Flow {
        for (i, p) in params.iter().enumerate() {
            let f = Self::cb_param(st, e, i);
            Self::bind(st, p.pattern.span, Flow { d: true, ..f });
        }
        self.closure_body(st, e, |this, st| {
            let local = st.begin_propagation();
            let gives = this.ex(st, body);
            st.discard_propagation(local);
            gives
        });
        Flow::CLEAN
    }

    /// A text literal: its interpolations are walked.
    fn ex_str(&self, st: &mut St<'_>, s: &ast::StringLit) -> Flow {
        let mut d = Flow::CLEAN;
        for part in &s.parts {
            if let ast::StrPart::Interp { expr, .. } = part {
                d |= self.ex(st, expr);
            }
        }
        d
    }

    /// `x?`: a derived error may leave the function, which is a choice on what it was given.
    fn ex_propagate(&self, st: &mut St<'_>, x: &Expr, span: Span) -> Flow {
        let d = self.ex(st, x);
        if d.d {
            st.note_propagation(span);
        }
        let by = d.choice() | st.sguard();
        if let Some(top) = st.raised.last_mut() {
            *top |= by;
        }
        d
    }

    /// An implicit closure (the `_` shorthand): its hole takes its callback parameter's flow.
    fn ex_implicit(&self, st: &mut St<'_>, e: &Expr, hole: Span, body: &Expr) -> Flow {
        let p = Self::cb_param(st, e, 0);
        Self::bind(st, hole, Flow { d: true, ..p });
        self.closure_body(st, e, |this, st| {
            let local = st.begin_propagation();
            let gives = this.ex(st, body);
            st.discard_propagation(local);
            gives
        });
        Flow::CLEAN
    }

    /// `raise x`: what is raised is a choice on the value and the guards.
    fn ex_raise(&self, st: &mut St<'_>, x: &Expr) -> Flow {
        let d = self.ex(st, x);
        let by = d.choice() | st.sguard();
        if let Some(top) = st.raised.last_mut() {
            *top |= by;
        }
        d
    }

    /// `loop`: the value of the body, and what its `break`s carry.
    fn ex_loop(&self, st: &mut St<'_>, b: &ast::Block) -> Flow {
        st.breaks.push(Flow::CLEAN);
        let v = self.lint_block(st, b);
        let broke = st.breaks.pop().unwrap_or(Flow::ALL);
        Flow {
            d: v.d,
            s: v.s | broke.s,
            q: v.q | broke.q,
        }
    }

    /// `match`: the arms are guarded by the choice the scrutinee makes.
    fn ex_match(&self, st: &mut St<'_>, scrutinee: &Expr, arms: &[ast::Arm]) -> Flow {
        let s = self.ex(st, scrutinee);
        let choice = if Self::chooses(arms) {
            self.choice_of(st, scrutinee, s)
        } else {
            Dep::NONE
        };
        let bind = if self.bind_exempt(st, scrutinee) {
            Dep::NONE
        } else {
            choice
        };
        self.arms(st, (s, Some(scrutinee.span)), (choice, bind), arms)
    }

    /// `for`: the pattern takes the iterated flow, and the body is guarded by it.
    fn ex_for(
        &self,
        st: &mut St<'_>,
        pattern: &ast::Pattern,
        iter: &Expr,
        body: &ast::Block,
    ) -> Flow {
        let f = self.ex(st, iter);
        Self::bind(st, pattern.span, f);
        st.breaks.push(Flow::CLEAN);
        Self::sguarded(st, f.choice(), |st| self.lint_block(st, body));
        st.breaks.pop();
        Flow::CLEAN
    }

    /// A member access: a module's item is a name, anything else is a field of the object.
    fn ex_member(&self, st: &mut St<'_>, e: &Expr, object: &Expr, name: &ast::Ident) -> Flow {
        let module = matches!(
            self.table_of(st.module).res.get(&Key::from(object.span)),
            Some(Res::Module(_))
        );
        if module {
            return self.name_flow(st, e, true);
        }
        let obj = self.ex(st, object);
        self.member_flow(st, obj, object, &name.name)
    }

    /// A function expression: its parameters bind with their callback flows; its body is walked
    /// with its own frames.
    fn ex_fn_expr(
        &self,
        st: &mut St<'_>,
        e: &Expr,
        params: &[ast::Param],
        body: &ast::Block,
    ) -> Flow {
        for p in params {
            if let Some(d) = &p.default {
                self.ex(st, d);
            }
        }
        for (i, p) in params.iter().enumerate() {
            let f = Self::cb_param(st, e, i);
            if let Some(l) = self.pattern_local(st, p.name.span) {
                st.add_local(l, f.s, f.q);
            }
        }
        let first_propagation = st.propagation_sites.len();
        self.closure_body(st, e, |this, st| this.lint_block(st, body));
        // A function's body does not contribute source keys to the surrounding expression.
        st.propagation_sites.truncate(first_propagation);
        Flow::CLEAN
    }

    /// The stated bits of parameter `i` of the closure `e`: from the callback row of the
    /// built-in it is passed to, or stated (a closure called anywhere else).
    fn cb_param(st: &St<'_>, e: &Expr, i: usize) -> Flow {
        let key = span_key(e);
        if st.cb_known.contains(&key) {
            let (s, q) = st
                .cb_params
                .get(&key)
                .and_then(|p| p.get(i))
                .copied()
                .unwrap_or_default();
            Flow { d: false, s, q }
        } else {
            Flow::stated(false)
        }
    }

    /// Walks a closure's body with its own effect, `return` and `raise` frames, and records
    /// what it may do and return.
    fn closure_body(
        &self,
        st: &mut St<'_>,
        e: &Expr,
        walk: impl FnOnce(&Self, &mut St<'_>) -> Flow,
    ) {
        if st.collect {
            let choice = st.sguard();
            st.gate_definition_choices.insert(span_key(e), choice);
        }
        st.acc.push(Effects::NONE);
        st.returned.push(Flow::CLEAN);
        st.raised.push(Dep::NONE);
        let breaks = std::mem::take(&mut st.breaks);
        let gives = walk(self, st);
        st.breaks = breaks;
        st.raised.pop();
        let returned = st.returned.pop().unwrap_or(Flow::ALL);
        let made = st.acc.pop().unwrap_or(Effects::ALL);
        st.closures.insert(span_key(e), made);
        st.closure_flow.insert(span_key(e), gives | returned);
    }
}
