//! Function values: held functions, callbacks and the arguments of a call.

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ExprKind, FieldInit};

use crate::analysis::Effects;
use crate::check::{Checker, FnKind, FnSig, ItemSig};
use crate::stated::{Dep, Flow, STATED_EFFECTS};
use crate::tables::{ArgSource, CallInfo, Key, LocalId, Origin, Res};
use crate::types::{EnumId, Ty, TypeId};

use super::{Guard, MAX_FN_DEPTH, St, bare, span_key};

impl Checker<'_> {
    /// Whether a value of type `t` may hold a function: a function or harness, or a list,
    /// option, map, tuple, record, task or enum argument that holds one (`[fn() -> T]`,
    /// `Check<T>`'s `run`, `Stop`'s `until`). Deeper than [`MAX_FN_DEPTH`], it may.
    pub(super) fn holds_fn(&self, t: TypeId, depth: usize) -> bool {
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
    pub(super) fn held_fn_effects(&self, st: &St<'_>, e: &Expr, closures: bool) -> Option<Effects> {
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
    pub(super) fn value_fn_effects(&self, st: &St<'_>, span: Span) -> Option<Effects> {
        let table = &self.table_of(st.module);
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
    pub(super) fn combinator(&self, sig: &crate::check::FnSig) -> bool {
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
    pub(super) fn calls_into_args(&self, info: Option<&crate::tables::CallInfo>) -> bool {
        let Some(r) = info.and_then(|i| i.callee) else {
            return true;
        };
        let ItemSig::Fn(sig) = self.sig(r) else {
            return true;
        };
        sig.params.iter().any(|p| self.holds_fn(p.ty, 0))
    }

    /// Records what a local bound by `let` to a function value may do when called.
    pub(super) fn bind_fn_value(&self, st: &mut St<'_>, pattern: Span, value: &Expr) {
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
            let returns = self.cb_result(st, value, None);
            let old = st.fn_flow.get(local).copied();
            if old.map(|o| o.d) != Some(derived) {
                st.changed = true;
            }
            let (s, q) = old.map_or((Dep::NONE, Dep::NONE), |o| (o.s, o.q));
            let next = Flow {
                d: derived,
                s: s | returns.s,
                q: q | returns.q,
            };
            if old.is_none_or(|o| (o.s, o.q) != (next.s, next.q)) {
                st.changed_s = true;
            }
            st.fn_flow.insert(*local, next);
        }
    }

    /// Whether calling a function value `e` holds may return a derived value: a closure whose
    /// result is derived, a local bound to one, a declaration or built-in whose result is (one
    /// that makes effects, other than the person's answers), and any function value of unknown
    /// origin. Lists, tuples and records written out are looked into.
    pub(super) fn held_fn_derived(&self, st: &St<'_>, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Paren(inner) => self.held_fn_derived(st, inner),
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => st
                .closure_flow
                .get(&(e.span.start, e.span.end))
                .is_none_or(|f| f.d),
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
    pub(super) fn value_fn_derived(&self, st: &St<'_>, span: Span) -> bool {
        let table = &self.table_of(st.module);
        let Some(ty) = table.types.get(&Key::from(span)).copied() else {
            return false;
        };
        if !self.holds_fn(ty, 0) {
            return false;
        }
        match table.res.get(&Key::from(span)) {
            Some(Res::Local(l)) => st.fn_flow.get(l).is_none_or(|f| f.d),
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

    /// What calling the function values `e` holds may return (stated bits only; `d` is
    /// [`Checker::held_fn_derived`]'s): a closure written in place, as its body gave in the last
    /// round; a local bound to function values; a declaration, its summary's result with its
    /// parameters given `params` (stated when they are not known) and stated when it makes
    /// stated effects; a built-in, stated when it makes them, else its arguments'. Lists and
    /// records written out are looked into. Any other function value's calls are stated.
    pub(super) fn cb_result(&self, st: &St<'_>, e: &Expr, params: Option<&[(Dep, Dep)]>) -> Flow {
        let e = bare(e);
        match &e.kind {
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => {
                Self::cb_closure_result(st, span_key(e))
            }
            ExprKind::List(items) => items.iter().fold(Flow::CLEAN, |acc, i| {
                acc | self.cb_result(st, &i.expr, params)
            }),
            ExprKind::Record(lit) | ExprKind::Variant { fields: lit, .. } => {
                lit.fields.iter().fold(Flow::CLEAN, |acc, f| {
                    acc | self.cb_field_result(st, f, params)
                })
            }
            _ => self.cb_named_result(st, e.span, params),
        }
    }

    /// The settled result of an inline callback, including its explicit returns.
    pub(super) fn cb_closure_result(st: &St<'_>, key: (usize, usize)) -> Flow {
        st.closure_flow
            .get(&key)
            .map_or(Flow::CLEAN, |f| Flow { d: false, ..*f })
    }

    /// What a field written out in a record holds, for [`Checker::cb_result`]: nothing when its
    /// type holds no function value.
    fn cb_field_result(&self, st: &St<'_>, f: &FieldInit, params: Option<&[(Dep, Dep)]>) -> Flow {
        let value_span = match f {
            FieldInit::Field { value, .. } | FieldInit::Spread(value) => value.span,
            FieldInit::Shorthand(name) => name.span,
        };
        let holds = self
            .table_of(st.module)
            .types
            .get(&Key::from(value_span))
            .is_none_or(|t| self.holds_fn(*t, 0));
        if !holds {
            return Flow::CLEAN;
        }
        match f {
            FieldInit::Field { value, .. } | FieldInit::Spread(value) => {
                self.cb_result(st, value, params)
            }
            FieldInit::Shorthand(_) => Flow::stated(false),
        }
    }

    /// What calling a named function value returns, for [`Checker::cb_result`]: a local's flow,
    /// or a declaration's or built-in's.
    pub(super) fn cb_named_result(
        &self,
        st: &St<'_>,
        span: Span,
        params: Option<&[(Dep, Dep)]>,
    ) -> Flow {
        let table = self.table_of(st.module);
        match table.res.get(&Key::from(span)) {
            Some(Res::Local(l)) => st
                .fn_flow
                .get(l)
                .map_or(Flow::stated(false), |f| Flow { d: false, ..*f }),
            Some(Res::Item(r)) => match (r.origin, self.sig(*r)) {
                (Origin::Module(m), ItemSig::Fn(sig)) => {
                    Self::cb_declared_result(st, (m, r.index), sig, params)
                }
                (Origin::Std(_), ItemSig::Fn(sig)) => {
                    if sig.traits.effects.intersects(STATED_EFFECTS) {
                        return Flow::stated(false);
                    }
                    let joined = params.map_or((Dep::STATED, Dep::STATED), |p| {
                        p.iter()
                            .fold((Dep::NONE, Dep::NONE), |a, b| (a.0 | b.0, a.1 | b.1))
                    });
                    Flow {
                        d: false,
                        s: joined.0,
                        q: joined.1,
                    }
                }
                _ => Flow::stated(false),
            },
            _ => Flow::stated(false),
        }
    }

    /// What calling the declaration `key` returns: its summary's result with its parameters
    /// given `params`, stated when it is a harness or makes stated effects.
    fn cb_declared_result(
        st: &St<'_>,
        key: (ModuleId, usize),
        sig: &FnSig,
        params: Option<&[(Dep, Dep)]>,
    ) -> Flow {
        let stated_effects = st
            .results
            .summaries
            .get(&key)
            .is_none_or(|s| s.effects.intersects(STATED_EFFECTS));
        if sig.kind == FnKind::Harness || stated_effects {
            return Flow::stated(false);
        }
        let Some(sum) = st.global.summaries.get(&key) else {
            return Flow::stated(false);
        };
        let all: Vec<(Dep, Dep)>;
        let args = if let Some(p) = params {
            p
        } else {
            all = vec![(Dep::STATED, Dep::STATED); sig.params.len()];
            &all
        };
        Flow {
            d: false,
            s: sum.result.0.subst(args),
            q: sum.result.1.subst(args),
        }
    }

    /// Walks a call's arguments; what each is, and all of them joined. A branching combinator's
    /// callback runs on one branch of its receiver: it is guarded by it, a model-only guard
    /// when the receiver is derived.
    pub(super) fn walk_args(
        &self,
        st: &mut St<'_>,
        args: &[ast::Arg],
        branching: bool,
        (has_receiver, mut from_receiver, receiver): (bool, Flow, Option<&Expr>),
    ) -> (Flow, Vec<Flow>) {
        let outer = std::mem::take(&mut st.propagated);
        let mut pushed = false;
        let mut d = Flow::CLEAN;
        let mut each = Vec::with_capacity(args.len());
        let mut guard_span = receiver.map(|e| e.span);
        for (k, a) in args.iter().enumerate() {
            let callback = branching && (k > 0 || has_receiver);
            let x = if callback {
                let r = from_receiver;
                let guard = Guard {
                    derived: r.d,
                    model_only: r.d,
                    subject: guard_span.map(Key::from),
                    condition: None,
                };
                Self::guarded(st, guard, |st| {
                    Self::sguarded(st, r.choice(), |st| self.ex(st, &a.value))
                })
            } else {
                self.ex(st, &a.value)
            };
            if branching && k == 0 && !has_receiver {
                from_receiver = x;
                guard_span = Some(a.value.span);
            }
            d |= x;
            each.push(x);
            // An argument after one holding a `?` on a derived `Result` runs only if it held.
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
        (d, each)
    }

    /// The expression that fills parameter `i` of a call, if it is written.
    pub(super) fn param_expr<'e>(
        info: &CallInfo,
        i: usize,
        args: &'e [ast::Arg],
        receiver: Option<&'e Expr>,
    ) -> Option<&'e Expr> {
        match info.args.get(i)? {
            ArgSource::Arg(k) => args.get(*k).map(|a| &a.value),
            ArgSource::Receiver => receiver,
            ArgSource::Default => None,
        }
    }

    /// The index of the parameter called `name`.
    pub(super) fn param_named(sig: &FnSig, name: &str) -> Option<usize> {
        sig.params
            .iter()
            .position(|p| crate::builtins::builtin_name(&p.name) == name)
    }
}
