//! The walk of a call: effects, guards and the callee's summary.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ExprKind};

use crate::analysis::Effects;
use crate::check::{Checker, FnKind, ItemSig};
use crate::stated::{self, Dep, Flow, Row};
use crate::tables::{ArgSource, CallInfo, Key, Origin, Res};

use super::rules::CallParts;
use super::{St, callback_exprs, span_key};

impl Checker<'_> {
    /// A call: walks its parts, reports it if it is a watched effect under model-only guards,
    /// and says what its result is.
    pub(super) fn lint_call(
        &self,
        st: &mut St<'_>,
        span: Span,
        callee: Option<&Expr>,
        args: &[ast::Arg],
        (receiver, lhs): (Flow, Option<&Expr>),
    ) -> Flow {
        let mut d = receiver;
        let info = self.table_of(st.module).calls.get(&Key::from(span));
        let has_receiver = info.is_some_and(|i| i.args.contains(&ArgSource::Receiver));
        let branching = info
            .and_then(|i| i.callee)
            .is_some_and(|r| self.branching(r));
        let mut from_receiver = receiver;
        let mut recv_flow = receiver;
        if let Some(c) = callee {
            let dc = self.callee_flow(st, c);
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
        self.register_callbacks(st, info, args, receiver_expr);
        let (walked, flows) = self.walk_args(
            st,
            args,
            branching,
            (has_receiver, from_receiver, receiver_expr),
        );
        d |= walked;
        let model_only = !st.guards.is_empty() && st.guards.iter().all(|g| g.model_only);
        let (effects, derived) = self.callee_effects(st, span, info, callee, d, model_only);
        let (effects, derived) =
            self.held_fn_contributions(st, info, args, (callee, lhs), (effects, derived));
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
        let parts = CallParts {
            span,
            info,
            args,
            flows: &flows,
            recv: recv_flow,
            receiver: receiver_expr,
        };
        let (s, q) = self.call_stated(st, &parts, effects);
        Self::warn_model_guard(st, span, effects, model_only);
        if st.collect {
            if effects.intersects(Effects::SINK) {
                self.secret_into_generic(st, span, receiver_expr, args, info);
            }
            Self::note_quote_instance(st, span, info);
        }
        Flow { d: derived, s, q }
    }

    /// What the callee expression itself contributes to a call's flow: the object of a member
    /// callee (nothing for a module path), a name's derived bit, or the walk of any other
    /// expression.
    fn callee_flow(&self, st: &mut St<'_>, c: &Expr) -> Flow {
        match &c.kind {
            ExprKind::Member { object, .. } => {
                let module = matches!(
                    self.table_of(st.module).res.get(&Key::from(object.span)),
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
        }
    }

    /// Marks the closures written for a built-in's callback parameters (the row gives their
    /// parameters) as known, so they are linted with those parameters.
    fn register_callbacks(
        &self,
        st: &mut St<'_>,
        info: Option<&CallInfo>,
        args: &[ast::Arg],
        receiver_expr: Option<&Expr>,
    ) {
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
    }

    /// The effects of a call and whether its result is derived, from the callee's signature or
    /// summary; a trust conversion is a trust site.
    fn callee_effects(
        &self,
        st: &mut St<'_>,
        span: Span,
        info: Option<&CallInfo>,
        callee: Option<&Expr>,
        d: Flow,
        model_only: bool,
    ) -> (Effects, bool) {
        let Some(r) = info.and_then(|i| i.callee) else {
            // A call of a function value: what the value is known to do (a closure or a
            // declaration bound to a local), else anything.
            let effects = callee
                .and_then(|c| self.held_fn_effects(st, c, true))
                .unwrap_or(Effects::NONE);
            return (effects, true);
        };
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
    }

    /// Function values passed to a call run when it calls them (`retry(go)`): what they may
    /// do counts in the call's effects. A closure written at the call is linted in place
    /// instead.
    fn held_fn_contributions(
        &self,
        st: &St<'_>,
        info: Option<&CallInfo>,
        args: &[ast::Arg],
        (callee, lhs): (Option<&Expr>, Option<&Expr>),
        (mut effects, mut derived): (Effects, bool),
    ) -> (Effects, bool) {
        if !self.calls_into_args(info) {
            return (effects, derived);
        }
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
        (effects, derived)
    }

    /// `C0039`: an effect that only a model-derived condition guards.
    fn warn_model_guard(st: &mut St<'_>, span: Span, effects: Effects, model_only: bool) {
        if !(st.collect && effects.intersects(Effects::GUARDED) && model_only) {
            return;
        }
        let kinds: Vec<&str> = effects
            .names()
            .into_iter()
            .filter(|n| !matches!(*n, "model" | "other" | "secrecy_sink"))
            .collect();
        st.record_model_guards();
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
}
