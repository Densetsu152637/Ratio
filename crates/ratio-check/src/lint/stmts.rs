//! The walk of blocks, statements, conditions and guards.

use ratio_syntax::ast::{self, BinaryOp, Block, Expr, ExprKind, PatternKind, StmtKind, UnaryOp};

use crate::check::Checker;
use crate::stated::{Dep, Flow};
use crate::tables::{Key, Origin, Res};

use super::{Guard, St};

impl Checker<'_> {
    /// An item's body with its `where` bindings first, as one list of statements (they are
    /// lowered so): a `?` in a binding guards the body.
    pub(super) fn lint_body(&self, st: &mut St<'_>, body: &Block, where_: Option<&Block>) -> Flow {
        let stmts: Vec<&ast::Stmt> = where_
            .map_or(&[][..], |w| &w.stmts[..])
            .iter()
            .chain(&body.stmts)
            .collect();
        self.lint_stmts(st, &stmts)
    }

    /// A block. A bind of a chain block guards the statements after it by its source (the
    /// closure the rest becomes is the callback of `and_then`), and so does a `?` on a derived
    /// `Result`.
    pub(super) fn lint_block(&self, st: &mut St<'_>, block: &Block) -> Flow {
        let stmts: Vec<&ast::Stmt> = block.stmts.iter().collect();
        self.lint_stmts(st, &stmts)
    }

    fn lint_stmts(&self, st: &mut St<'_>, stmts: &[&ast::Stmt]) -> Flow {
        let mut last = Flow::CLEAN;
        let mut pushed = 0usize;
        let mut spushed = 0usize;
        let outer = std::mem::take(&mut st.propagated);
        let mut propagated = None;
        let mut chain = Flow::CLEAN;
        for (i, stmt) in stmts.iter().enumerate() {
            st.propagated = None;
            let value = match &stmt.kind {
                StmtKind::Bind { pattern, value } => {
                    let f = self.ex(st, value);
                    chain |= f;
                    // A closure's parameter, as every bound value of a chain.
                    Self::bind(st, pattern.span, Flow { d: true, ..f });
                    st.guards.push(Guard::when((f.d, f.d), value.span));
                    pushed += 1;
                    st.sguards.push(f.choice());
                    spushed += 1;
                    Flow::CLEAN
                }
                StmtKind::Let { pattern, value, .. } => self.lint_let(st, pattern, value),
                StmtKind::Var { name, value, .. } => self.lint_var(st, name, value),
                StmtKind::Assign { target, value, .. } => self.lint_assign(st, target, value),
                StmtKind::Defer(b) => {
                    self.lint_block(st, b);
                    Flow::CLEAN
                }
                StmtKind::Expr(e) => self.ex(st, e),
            };
            if let Some(span) = st.propagated {
                st.guards.push(Guard::when((true, true), span));
                pushed += 1;
                propagated = Some(span);
            }
            if i + 1 == stmts.len() {
                last = value;
            }
        }
        for _ in 0..pushed {
            st.guards.pop();
        }
        for _ in 0..spushed {
            st.sguards.pop();
        }
        st.propagated = outer.or(propagated);
        // A chain block's value is decided by every bind (each `and_then` adds its receiver's
        // labels).
        last | chain
    }

    /// `let`: the pattern takes the value's flow; a function value and a quote maker are noted.
    fn lint_let(&self, st: &mut St<'_>, pattern: &ast::Pattern, value: &Expr) -> Flow {
        let f = self.ex(st, value);
        Self::bind(st, pattern.span, f);
        self.bind_fn_value(st, pattern.span, value);
        if st.collect
            && matches!(pattern.kind, PatternKind::Name(_))
            && let Some(local) = self.pattern_local(st, pattern.span)
        {
            self.remember_gate_binding(st, local, value);
        }
        if matches!(pattern.kind, PatternKind::Name(_))
            && let Some(m) = self.maker_call(st, value)
            && let Some(l) = self.pattern_local(st, pattern.span)
        {
            st.exempt.insert(l, m);
        }
        Flow::CLEAN
    }

    /// `var`: the name takes the value's flow; a quote maker is noted.
    fn lint_var(&self, st: &mut St<'_>, name: &ast::Ident, value: &Expr) -> Flow {
        let f = self.ex(st, value);
        Self::bind(st, name.span, f);
        if let Some(m) = self.maker_call(st, value)
            && let Some(l) = self.pattern_local(st, name.span)
        {
            st.exempt.insert(l, m);
        }
        Flow::CLEAN
    }

    /// An assignment: the target's root local gains the value's flow, and becomes derived when the
    /// value or an enclosing guard is.
    fn lint_assign(&self, st: &mut St<'_>, target: &Expr, value: &Expr) -> Flow {
        let f = self.ex(st, value);
        let derived = f.d || st.guards.iter().any(|g| g.derived);
        let chosen = f.chosen(st.sguard());
        self.ex(st, target);
        let mut root = target;
        while let ExprKind::Member { object, .. } | ExprKind::Index { object, .. } = &root.kind {
            root = object;
        }
        let local = match self.table_of(st.module).res.get(&Key::from(root.span)) {
            Some(Res::Local(l)) => Some(*l),
            _ => None,
        };
        if derived && local.is_some_and(|l| st.derived.insert(l)) {
            st.changed = true;
        }
        if let Some(l) = local {
            st.add_local(l, chosen.s, chosen.q);
            if st.reassigned.insert(l) {
                st.changed_s = true;
            }
        }
        Flow::CLEAN
    }

    /// Expressions evaluated in order: after one holding a `?` on a derived `Result`, the rest
    /// are guarded by it, as later statements are.
    pub(super) fn siblings<'e>(&self, st: &mut St<'_>, xs: impl Iterator<Item = &'e Expr>) -> Flow {
        let outer = std::mem::take(&mut st.propagated);
        let mut d = Flow::CLEAN;
        let mut pushed = false;
        for x in xs {
            d |= self.ex(st, x);
            if let Some(span) = st.propagated
                && !pushed
            {
                st.guards.push(Guard::when((true, true), span));
                pushed = true;
            }
        }
        if pushed {
            st.guards.pop();
        }
        st.propagated = st.propagated.or(outer);
        d
    }

    /// Whether `r` is a combinator that calls its callback on one branch only:
    /// the callback is guarded by the receiver.
    pub(super) fn branching(&self, r: crate::tables::ItemRef) -> bool {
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

    /// A comprehension: the `for` patterns bind as closure parameters do (derived) with the
    /// stated bits of what they iterate, and each `if` clause guards the element and every
    /// later clause. Its value is derived when its source, element or any condition is
    /// (filter semantics), and stated likewise.
    pub(super) fn lint_comprehension(
        &self,
        st: &mut St<'_>,
        element: &Expr,
        clauses: &[ast::CompClause],
    ) -> Flow {
        let mut d = Flow::CLEAN;
        let mut pushed = 0usize;
        for clause in clauses {
            match &clause.kind {
                ast::CompClauseKind::For { pattern, iter } => {
                    let f = self.ex(st, iter);
                    d |= f;
                    Self::bind(st, pattern.span, Flow { d: true, ..f });
                }
                ast::CompClauseKind::If(c) => {
                    let (gd, gm, gf) = self.cond(st, c);
                    d |= Flow {
                        d: gd,
                        s: gf.choice(),
                        q: gf.choice(),
                    };
                    st.guards.push(Guard::when((gd, gm), c.span));
                    st.sguards.push(gf.choice());
                    pushed += 1;
                }
            }
        }
        d |= self.ex(st, element);
        for _ in 0..pushed {
            st.guards.pop();
            st.sguards.pop();
        }
        d
    }

    /// What `e` is: derived, and its stated bits.
    pub(super) fn ex(&self, st: &mut St<'_>, e: &Expr) -> Flow {
        if st.depth >= self.max_depth {
            return Flow::ALL;
        }
        st.depth += 1;
        let mut f = self.ex_inner(st, e);
        st.depth -= 1;
        f.d = f.d || self.tainted_at(st, e.span);
        st.seen.insert(Key::from(e.span), f);
        f
    }

    /// A condition: whether it is derived, whether it is model-only, and its flow.
    pub(super) fn cond(&self, st: &mut St<'_>, e: &Expr) -> (bool, bool, Flow) {
        if st.depth >= self.max_depth {
            return (true, true, Flow::ALL);
        }
        st.depth += 1;
        let out = self.cond_inner(st, e);
        st.depth -= 1;
        out
    }

    fn cond_inner(&self, st: &mut St<'_>, e: &Expr) -> (bool, bool, Flow) {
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
                let (d1, m1, f1) = self.cond(st, lhs);
                st.guards.push(Guard::when((d1, m1), lhs.span));
                st.sguards.push(f1.choice());
                let (d2, m2, f2) = self.cond(st, rhs);
                st.guards.pop();
                st.sguards.pop();
                let model = if *op == BinaryOp::And {
                    m1 && m2
                } else {
                    m1 || m2
                };
                (d1 || d2, model, f1 | f2)
            }
            _ => {
                let f = self.ex(st, e);
                (f.d, f.d, f)
            }
        }
    }

    pub(super) fn guarded<T>(st: &mut St<'_>, guard: Guard, f: impl FnOnce(&mut St<'_>) -> T) -> T {
        st.guards.push(guard);
        let out = f(st);
        st.guards.pop();
        out
    }

    /// Runs `f` under a stated condition with bits `by`.
    pub(super) fn sguarded<T>(st: &mut St<'_>, by: Dep, f: impl FnOnce(&mut St<'_>) -> T) -> T {
        st.sguards.push(by);
        let out = f(st);
        st.sguards.pop();
        out
    }
}
