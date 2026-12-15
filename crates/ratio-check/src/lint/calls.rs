//! The walk of a call: effects, guards and the callee's summary.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ExprKind};

use crate::analysis::Effects;
use crate::check::{Checker, FnKind, ItemSig};
use crate::stated::{self, Dep, Flow, Row};
use crate::tables::{ArgSource, Key, Origin, Res};

use super::{St, callback_exprs, span_key};

impl Checker<'_> {
    /// A call: walks its parts, reports it if it is a watched effect under model-only guards,
    /// and says what its result is.
    #[allow(
        clippy::too_many_lines,
        reason = "one walk of a call: effects, derived, stated, guards, then the instance rules"
    )]
    pub(super) fn lint_call(
        &self,
        st: &mut St<'_>,
        span: Span,
        callee: Option<&Expr>,
        args: &[ast::Arg],
        (receiver, lhs): (Flow, Option<&Expr>),
    ) -> Flow {
        let mut d = receiver;
        let info = self.tables[st.module.0].calls.get(&Key::from(span));
        let has_receiver = info.is_some_and(|i| i.args.contains(&ArgSource::Receiver));
        let branching = info
            .and_then(|i| i.callee)
            .is_some_and(|r| self.branching(r));
        let mut from_receiver = receiver;
        let mut recv_flow = receiver;
        if let Some(c) = callee {
            let dc = match &c.kind {
                ExprKind::Member { object, .. } => {
                    let module = matches!(
                        self.tables[st.module.0].res.get(&Key::from(object.span)),
                        Some(Res::Module(_))
                    );
                    if module {
                        Flow::CLEAN
                    } else {
                        self.ex(st, object)
                    }
                }
                ExprKind::Name(_) => {
                    let f = self.name_flow(st, c, false);
                    Flow {
                        d: f.d,
                        ..Flow::CLEAN
                    }
                }
                _ => self.ex(st, c),
            };
            if has_receiver {
                from_receiver |= dc;
                recv_flow |= dc;
            }
            d |= dc;
        }
        // The receiver as written: a pipe's left side, or a method call's object.
        let receiver_expr: Option<&Expr> = lhs.or(match callee.map(|c| &c.kind) {
            Some(ExprKind::Member { object, .. }) if has_receiver => Some(&**object),
            _ => None,
        });
        // Closures written for a callback whose row gives their parameters.
        let builtin = info
            .and_then(|i| i.callee)
            .and_then(|r| Some((r, self.builtin_names(r)?)));
        if let (Some(info), Some((r, (module, name)))) = (info, builtin)
            && let Some(Row::Callbacks(cbs, _)) = stated::callbacks(module, name)
            && let ItemSig::Fn(sig) = self.sig(r)
        {
            for cb in cbs {
                let Some(e) = Self::param_named(sig, cb.param)
                    .and_then(|i| Self::param_expr(info, i, args, receiver_expr))
                else {
                    continue;
                };
                for c in callback_exprs(e, cb.field) {
                    st.cb_known.insert(span_key(c));
                }
            }
        }
        let (walked, flows) = self.walk_args(st, args, branching, has_receiver, from_receiver);
        d |= walked;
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
                        d.d || (!pure && !sig.traits.user && !self.combinator(sig)),
                    )
                }
                (Origin::Module(m), ItemSig::Fn(sig)) => {
                    let effects = st
                        .results
                        .summaries
                        .get(&(m, r.index))
                        .map_or(Effects::ALL, |s| s.effects);
                    let harness = sig.kind == FnKind::Harness;
                    (effects, d.d || harness || !effects.is_empty())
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
            let receiver_at = lhs.map(|l| l.span).or(match callee.map(|c| &c.kind) {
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
        // A call may raise on what it is given, or on anything when it is unknown.
        let call_raises = match info.and_then(|i| i.callee) {
            Some(_) => d.choice(),
            None => Dep::STATED,
        } | st.sguard();
        if let Some(top) = st.raised.last_mut() {
            *top |= call_raises;
        }
        let (s, q) = self.call_stated(
            st,
            span,
            info,
            args,
            &flows,
            recv_flow,
            receiver_expr,
            effects,
        );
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
                self.secret_into_generic(st, span, receiver_expr, args, info);
            }
            Self::note_quote_instance(st, span, info);
        }
        Flow { d: derived, s, q }
    }
}
