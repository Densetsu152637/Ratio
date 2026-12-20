//! The walk of record fields, prompts and match arms.

use ratio_syntax::ast::{self, Expr, ExprKind, FieldInit, PatternKind};

use crate::analysis::Effects;
use crate::check::Checker;
use crate::stated::{Dep, Flow};
use crate::tables::{Key, PatRes, Res};

use super::{St, diverges};

impl Checker<'_> {
    pub(super) fn fields(&self, st: &mut St<'_>, fields: &[FieldInit]) -> Flow {
        let mut d = Flow::CLEAN;
        for f in fields {
            d |= match f {
                FieldInit::Field { value, .. } | FieldInit::Spread(value) => self.ex(st, value),
                FieldInit::Shorthand(id) => {
                    let mut flow = match self.table_of(st.module).res.get(&Key::from(id.span)) {
                        Some(Res::Local(l)) => st.local(*l),
                        _ => Flow::CLEAN,
                    };
                    flow.d = flow.d || self.tainted_at(st, id.span);
                    st.seen.insert(Key::from(id.span), flow);
                    flow
                }
            };
        }
        d
    }

    pub(super) fn prompt(&self, st: &mut St<'_>, body: &ast::PromptBody) -> Flow {
        if st.depth >= self.max_depth {
            return Flow::ALL;
        }
        st.depth += 1;
        let d = self.prompt_inner(st, body);
        st.depth -= 1;
        d
    }

    fn prompt_inner(&self, st: &mut St<'_>, body: &ast::PromptBody) -> Flow {
        use ast::SectionKind as S;
        let mut d = Flow::CLEAN;
        for section in &body.sections {
            // A `priority n` decides what `model.fit` drops, so it is read as the section is.
            let level = section
                .priority
                .as_ref()
                .map_or(Flow::CLEAN, |p| self.ex(st, &p.value));
            let flow = match &section.kind {
                S::System(e)
                | S::Instruct(e)
                | S::Task(e)
                | S::Note(e)
                | S::Steps(e)
                | S::Context(e)
                | S::Include(e) => self.ex(st, e),
                S::Examples { pool, args } => {
                    // `include model.examples(…)` written out: a model effect where it runs, a
                    // raise that may depend on its arguments, and a stated result.
                    let mut given = self.ex(st, pool);
                    for arg in args {
                        given |= self.ex(st, &arg.value);
                    }
                    if let Some(top) = st.acc.last_mut() {
                        *top = top.union(Effects::MODEL);
                    }
                    let raises = given.choice() | st.sguard();
                    if let Some(top) = st.raised.last_mut() {
                        *top |= raises;
                    }
                    // `builtin_stated` for a model effect with a `Prompt` result: stated, and no
                    // quotes (`holds_evidence` is false for a prompt).
                    Flow {
                        d: true,
                        s: Dep::STATED,
                        q: Dep::NONE,
                    }
                }
                S::Data { value, label } | S::Image { value, label } => {
                    let v = self.ex(st, value);
                    match label {
                        Some(l) => self.ex(st, l) | v,
                        None => v,
                    }
                }
                S::Example { input, output } => {
                    let a = self.ex(st, input);
                    self.ex(st, output) | a
                }
                S::Format(_) => Flow::CLEAN,
                S::If { cond, then, else_ } => {
                    let (gd, gm, gf) = self.cond(st, cond);
                    let inner = Self::guarded(st, (gd, gm), |st| {
                        Self::sguarded(st, gf.choice(), |st| {
                            let a = self.prompt(st, then);
                            match else_ {
                                Some(x) => self.prompt(st, x) | a,
                                None => a,
                            }
                        })
                    });
                    Flow {
                        d: inner.d || gd,
                        ..inner.chosen(gf.choice())
                    }
                }
                S::For {
                    pattern,
                    iter,
                    body,
                } => {
                    let f = self.ex(st, iter);
                    Self::bind(st, pattern.span, f);
                    let b = self.prompt(st, body);
                    Flow {
                        d: b.d,
                        s: b.s | f.choice(),
                        q: b.q | f.choice(),
                    }
                }
            };
            d |= level | flow;
            // `include model.prioritize(prompt { S }, n)` written out: a priority outside 1 to
            // 9 raises `Invalid`, so whether it raises depends on the priority and the section,
            // as a call on what it is given. A literal in range cannot raise.
            if let Some(p) = &section.priority
                && !matches!(p.value.kind, ExprKind::Lit(ast::Lit::Int(1..=9)))
            {
                let raises = (level | flow).choice() | st.sguard();
                if let Some(top) = st.raised.last_mut() {
                    *top |= raises;
                }
            }
        }
        d
    }

    /// Whether a pattern always matches (a binding or `_`), so it is no guard.
    fn catch_all(&self, st: &St<'_>, p: &ast::Pattern) -> bool {
        match &p.kind {
            PatternKind::Wildcard => true,
            PatternKind::Name(_) => matches!(
                self.table_of(st.module).patterns.get(&Key::from(p.span)),
                Some(PatRes::Bind(_))
            ),
            _ => false,
        }
    }

    /// The arms of a `match` or `catch` over a scrutinee that is derived or not, and whose
    /// choice of arm has the stated bits `choice` (none for one arm without a guard, or for
    /// the tag of a `Formalised` straight from `think.formalise`). A bound variable has the
    /// scrutinee's bits and `bind`'s (the choice's, except where the tag says only whether a
    /// value exists); the value has the arms' and, when more than one arm gives a value, the
    /// choice's. An arm that returns or raises gives no value: what it hands on is chosen
    /// where it goes (the item's result, the enclosing `try`).
    pub(super) fn arms(
        &self,
        st: &mut St<'_>,
        scrutinee: Flow,
        (choice, bind): (Dep, Dep),
        arms: &[ast::Arm],
    ) -> Flow {
        let mut d = Flow::derived(scrutinee.d);
        let giving = arms.iter().filter(|a| !diverges(&a.body)).count();
        for arm in arms {
            Self::bind(st, arm.pattern.span, scrutinee.chosen(bind));
            let catch_all = self.catch_all(st, &arm.pattern);
            let guard = arm.guard.as_ref().map(|g| self.cond(st, g));
            let pushed = match (catch_all, guard) {
                (true, None) => None,
                (true, Some((gd, gm, _))) => Some((gd, gm)),
                (false, None) => Some((scrutinee.d, scrutinee.d)),
                (false, Some((gd, gm, _))) => Some((scrutinee.d || gd, scrutinee.d && gm)),
            };
            let by = choice | guard.map_or(Dep::NONE, |(_, _, f)| f.choice());
            let v = Self::sguarded(st, by, |st| match pushed {
                Some(g) => Self::guarded(st, g, |st| self.ex(st, &arm.body)),
                None => self.ex(st, &arm.body),
            });
            d |= if diverges(&arm.body) {
                Flow::derived(v.d)
            } else if giving > 1 {
                v.chosen(by)
            } else {
                v
            };
        }
        if giving > 1 { d.chosen(choice) } else { d }
    }

    /// Whether choosing among these arms is a choice (more than one arm, or a guard).
    pub(super) fn chooses(arms: &[ast::Arm]) -> bool {
        arms.len() > 1 || arms.iter().any(|a| a.guard.is_some())
    }

    /// The stated bits of a condition that chooses between values.
    pub(super) fn choice_of(&self, st: &St<'_>, scrutinee: &Expr, flow: Flow) -> Dep {
        if self.exempt(st, scrutinee) {
            Dep::NONE
        } else {
            flow.choice()
        }
    }
}
