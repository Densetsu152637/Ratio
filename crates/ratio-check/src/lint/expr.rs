//! The walk of one expression: derived and stated flows by kind of expression.

use ratio_syntax::ast::{self, BinaryOp, Catch, Condition, Else, Expr, ExprKind};

use crate::analysis::Effects;
use crate::check::Checker;
use crate::stated::{Dep, Flow, STATED_EFFECTS};
use crate::tables::{Key, Res};

use super::{St, block_diverges, diverges, span_key};

impl Checker<'_> {
    #[allow(clippy::too_many_lines, reason = "one arm per kind of expression")]
    pub(super) fn ex_inner(&self, st: &mut St<'_>, e: &Expr) -> Flow {
        match &e.kind {
            ExprKind::Lit(ast::Lit::Str(s)) => {
                let mut d = Flow::CLEAN;
                for part in &s.parts {
                    if let ast::StrPart::Interp { expr, .. } = part {
                        d |= self.ex(st, expr);
                    }
                }
                d
            }
            ExprKind::Lit(_) | ExprKind::Error | ExprKind::Continue => Flow::CLEAN,
            ExprKind::Receiver => st.stages.last().copied().unwrap_or(Flow::ALL),
            ExprKind::Comprehension { element, clauses } => {
                self.lint_comprehension(st, element, clauses)
            }
            ExprKind::Propagate(x) => {
                let d = self.ex(st, x);
                if d.d {
                    st.propagated = true;
                }
                let by = d.choice() | st.sguard();
                if let Some(top) = st.raised.last_mut() {
                    *top |= by;
                }
                d
            }
            ExprKind::Implicit { hole, body } => {
                let p = Self::cb_param(st, e, 0);
                Self::bind(st, *hole, Flow { d: true, ..p });
                self.closure_body(st, e, |this, st| {
                    let outer = std::mem::take(&mut st.propagated);
                    let gives = this.ex(st, body);
                    st.propagated = outer;
                    gives
                });
                Flow::CLEAN
            }
            ExprKind::Placeholder | ExprKind::Name(_) => self.name_flow(st, e, true),
            ExprKind::Paren(x) => self.ex(st, x),
            ExprKind::Raise(x) => {
                let d = self.ex(st, x);
                let by = d.choice() | st.sguard();
                if let Some(top) = st.raised.last_mut() {
                    *top |= by;
                }
                d
            }
            ExprKind::Return(x) => {
                let d = match x {
                    Some(x) => self.ex(st, x),
                    None => Flow::CLEAN,
                };
                let by = st.sguard();
                if let Some(top) = st.returned.last_mut() {
                    top.d |= d.d;
                    top.s |= d.s | by;
                    top.q |= d.q | by;
                }
                d
            }
            ExprKind::Break(x) => {
                let d = match x {
                    Some(x) => self.ex(st, x),
                    None => Flow::CLEAN,
                };
                let by = st.sguard();
                if let Some(top) = st.breaks.last_mut() {
                    *top |= Flow {
                        d: false,
                        ..d.chosen(by)
                    };
                }
                d
            }
            // Every part is walked (for its effects), so no short circuit.
            ExprKind::Tuple(xs) => self.siblings(st, xs.iter()),
            ExprKind::Par(xs) | ExprKind::Race(xs) => {
                let mut d = Flow::CLEAN;
                for x in xs {
                    d |= self.ex(st, x);
                }
                d
            }
            ExprKind::List(items) => {
                let mut d = Flow::CLEAN;
                for x in items {
                    d |= self.ex(st, &x.expr);
                }
                d
            }
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                self.fields(st, &lit.fields)
            }
            ExprKind::Block(b) | ExprKind::Do(b) => self.lint_block(st, b),
            ExprKind::Loop(b) => {
                st.breaks.push(Flow::CLEAN);
                let v = self.lint_block(st, b);
                let broke = st.breaks.pop().unwrap_or(Flow::ALL);
                Flow {
                    d: v.d,
                    s: v.s | broke.s,
                    q: v.q | broke.q,
                }
            }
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
                            self.lint_call(st, e.span, Some(callee), args, (left, Some(lhs)))
                        }
                        _ => self.lint_call(st, e.span, Some(rhs), &[], (left, Some(lhs))),
                    }
                }
                BinaryOp::And | BinaryOp::Or | BinaryOp::Coalesce => {
                    let (gd, gm, gf) = self.cond(st, lhs);
                    let r = Self::guarded(st, (gd, gm), |st| {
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
            },
            ExprKind::Call { callee, args, .. }
                if self.tables[st.module.0].sugar.get(&Key::from(e.span))
                    == Some(&crate::tables::Sugar::UnwrapOr) =>
            {
                // `x.unwrap_or(d)` is `x ?? d`: `x` guards `d`.
                let (x, d) = match (&callee.kind, args.as_slice()) {
                    (_, [x, d]) => (&x.value, &d.value),
                    (ExprKind::Member { object, .. }, [d]) => (&**object, &d.value),
                    _ => return Flow::ALL,
                };
                let (gd, gm, gf) = self.cond(st, x);
                let r = Self::guarded(st, (gd, gm), |st| {
                    Self::sguarded(st, gf.choice(), |st| self.ex(st, d))
                });
                Flow {
                    d: r.d || gd,
                    s: r.s | gf.s,
                    q: r.q | gf.q,
                }
            }
            ExprKind::Call { callee, args, .. } => {
                self.lint_call(st, e.span, Some(callee), args, (Flow::CLEAN, None))
            }
            ExprKind::Member { object, name, .. } => {
                let module = matches!(
                    self.tables[st.module.0].res.get(&Key::from(object.span)),
                    Some(Res::Module(_))
                );
                if module {
                    return self.name_flow(st, e, true);
                }
                let obj = self.ex(st, object);
                self.member_flow(st, obj, object, &name.name)
            }
            ExprKind::Index { object, index } => {
                let a = self.ex(st, object);
                self.ex(st, index) | a
            }
            ExprKind::WithOverride { call, config } => {
                let a = self.ex(st, call);
                self.fields(st, &config.fields) | a
            }
            ExprKind::If { cond, then, else_ } => {
                let (gd, gm, by) = match &**cond {
                    Condition::Expr(c) => {
                        let (gd, gm, gf) = self.cond(st, c);
                        (gd, gm, gf.choice())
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
                        (f.d, f.d, by)
                    }
                };
                // A branch that returns or raises gives no value: the other is no choice.
                let gives = |b: Flow, div: bool| if div { Flow::derived(b.d) } else { b };
                let (then_div, else_div) = match else_.as_deref() {
                    Some(Else::Block(b)) => (block_diverges(then), block_diverges(b)),
                    Some(Else::If(x)) => (block_diverges(then), diverges(x)),
                    None => (false, false),
                };
                let inner = Self::guarded(st, (gd, gm), |st| {
                    Self::sguarded(st, by, |st| {
                        let a = gives(self.lint_block(st, then), then_div);
                        let b = match else_.as_deref() {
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
                    d: inner.d || gd,
                    ..chosen
                }
            }
            ExprKind::Match { scrutinee, arms } => {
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
                self.arms(st, s, (choice, bind), arms)
            }
            ExprKind::For {
                pattern,
                iter,
                body,
            } => {
                let f = self.ex(st, iter);
                Self::bind(st, pattern.span, f);
                st.breaks.push(Flow::CLEAN);
                Self::sguarded(st, f.choice(), |st| self.lint_block(st, body));
                st.breaks.pop();
                Flow::CLEAN
            }
            ExprKind::While { cond, body } => {
                let (gd, gm, by) = match &**cond {
                    Condition::Expr(c) => {
                        let (gd, gm, gf) = self.cond(st, c);
                        (gd, gm, gf.choice())
                    }
                    Condition::Let { pattern, value } => {
                        let f = self.ex(st, value);
                        let by = self.choice_of(st, value, f);
                        Self::bind(st, pattern.span, f.chosen(by));
                        (f.d, f.d, by)
                    }
                };
                st.breaks.push(Flow::CLEAN);
                Self::guarded(st, (gd, gm), |st| {
                    Self::sguarded(st, by, |st| self.lint_block(st, body))
                });
                st.breaks.pop();
                Flow::CLEAN
            }
            ExprKind::Repeat { count, body } => {
                let c = self.ex(st, count);
                st.breaks.push(Flow::CLEAN);
                Self::sguarded(st, c.choice(), |st| self.lint_block(st, body));
                st.breaks.pop();
                Flow::CLEAN
            }
            ExprKind::Try { body, catch } => {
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
                        self.arms(st, Flow::stated(true), (by, by), arms),
                        arms.iter().any(|a| !diverges(&a.body)),
                    ),
                    Catch::Bind { name, body } => {
                        Self::bind(st, name.span, Flow::stated(true));
                        let b = Self::guarded(st, (true, true), |st| {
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
                Flow {
                    d: d.d || c.d,
                    s: d.s | c.s | choice,
                    q: d.q | c.q | choice,
                }
            }
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            } => {
                self.ex(st, duration);
                let a = self.lint_block(st, body);
                match else_ {
                    Some(b) => self.lint_block(st, b) | a,
                    None => a,
                }
            }
            ExprKind::With { config, body } => {
                self.fields(st, &config.fields);
                self.lint_block(st, body)
            }
            ExprKind::Closure { params, body } => {
                for (i, p) in params.iter().enumerate() {
                    let f = Self::cb_param(st, e, i);
                    Self::bind(st, p.pattern.span, Flow { d: true, ..f });
                }
                self.closure_body(st, e, |this, st| {
                    let outer = std::mem::take(&mut st.propagated);
                    let gives = this.ex(st, body);
                    st.propagated = outer;
                    gives
                });
                Flow::CLEAN
            }
            ExprKind::FnExpr { params, body, .. } => {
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
                self.closure_body(st, e, |this, st| this.lint_block(st, body));
                Flow::CLEAN
            }
            ExprKind::Prompt(body) => self.prompt(st, body),
        }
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
