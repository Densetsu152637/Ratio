//! A call of a declared function: its type parameters, arguments and result.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, Expr, ExprKind};

use crate::body::{Body, is_closure};
use crate::builtins::{self, TrustKind};
use crate::check::{Checker, FnKind, FnSig, ItemSig, item_name};
use crate::diag::Code;
use crate::tables::{ArgSource, CallInfo, ItemRef, Key, Origin, Res};
use crate::types::{Bound, ParamId, Ty, TypeId};

use super::refinement::RefineKind;
use super::{carries_data, first_literal, plain_questions};

/// A call of a declared function, as `call_sig` takes it: where it is written, what it calls
/// and what it is given.
#[derive(Clone, Copy)]
pub(super) struct CallSite<'a> {
    pub(super) span: Span,
    /// The declaration called, when it is one (a built-in or an item).
    pub(super) r: Option<ItemRef>,
    pub(super) sig: &'a FnSig,
    /// The receiver's type and span (a method call, or a pipe's left side).
    pub(super) receiver: Option<(TypeId, Span)>,
    pub(super) type_args: &'a [ast::Type],
    pub(super) args: &'a [Arg],
    pub(super) expected: Option<TypeId>,
}

/// The callee's callee, as the messages show them.
struct Callee {
    /// The declaration's name, or "this function".
    name: String,
    /// The module and name of a standard built-in.
    std_name: Option<(&'static str, String)>,
}

impl Callee {
    /// The parameters of a concurrent construct whose function arguments run as branches
    /// (chapter 03, "Branch restrictions").
    fn branching(&self) -> &'static [&'static str] {
        match self.std_name.as_ref().map(|(m, n)| (*m, n.as_str())) {
            Some(("control", "par" | "race")) => &["fs"],
            Some(("control", "par_map" | "par_map_settled")) => &["f"],
            Some(("control", "par_fold")) => &["f", "step"],
            _ => &[],
        }
    }
}

impl Checker<'_> {
    /// A call of a declared function: its type arguments, the placing and checking of its
    /// arguments, the rules of its attributes, and its result.
    pub(super) fn call_sig(&mut self, b: &mut Body, site: &CallSite<'_>) -> TypeId {
        self.call_sig_with_refinement(b, site, None)
    }

    /// Check an ordinary or internally specialized call using the same signature policies.
    pub(super) fn call_sig_with_refinement(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        selected: Option<&[(String, RefineKind)]>,
    ) -> TypeId {
        let CallSite {
            span, r, sig, args, ..
        } = *site;
        let name = r.and_then(|r| item_name(&self.item(r).kind)).map_or_else(
            || "this function".to_owned(),
            |i| builtins::builtin_name(&i.name).to_owned(),
        );
        let std_name = r.and_then(|r| match r.origin {
            Origin::Std(s) => Some((self.std[s].name, name.clone())),
            Origin::Module(_) => None,
        });
        let callee = Callee { name, std_name };
        let name = &callee.name;
        self.note_state_write(b, site, &callee);
        let pairs = self.type_arguments(b, site, &callee);
        let params: Vec<TypeId> = sig
            .params
            .iter()
            .map(|p| self.types.substitute(p.ty, &pairs))
            .collect();
        let ret = match self.call_return_type(site, &pairs, selected) {
            Ok(result) => result,
            Err((code, message)) => {
                self.report(b.origin(), code, span, message);
                return TypeId::ERROR;
            }
        };
        // Which argument fills which parameter.
        let (slots, unplaced) = self.place_args(b, site, name, params.len());
        // The receiver and the arguments that are not closures, then what the call is expected
        // to give, then the closures.
        let (placed, saw_error) = self.check_args(b, site, &callee, (&params, ret), &slots);
        for k in unplaced {
            self.expr(b, &args[k].value, None);
        }
        self.report_missing_args(b, site, name, &slots);
        if r.is_some_and(|r| matches!(r.origin, Origin::Std(_))) {
            self.close_unused_params(sig, &pairs, &slots);
        }
        self.close_vars(b, &pairs, name, span, saw_error);
        // A later argument may have widened a type argument past what an earlier one allowed
        // (`apply(id, web)` binds `T` to `Str` from `id`, then widens it to `Untrusted<Str>`
        // for `web`): every argument is checked again against its final parameter type.
        let (secret_arg, fitted) = self.recheck_args(b, placed, &params);
        let mut result = self.types.resolve(ret);
        let mut targs: Vec<TypeId> = pairs.iter().map(|(_, t)| self.types.resolve(*t)).collect();
        let traits = &sig.traits;
        if let Some(kind) = traits.audited {
            result = self.audited(b, site, kind, &mut targs, &slots);
        }
        self.secrecy_rules(b, site, &callee, &targs, &fitted);
        self.std_rules(b, site, &callee, &targs, &slots);
        self.answer_rules(b, site, &callee, &slots, &mut result);
        self.argument_rules(b, site, name, &slots);
        self.call_dialect_rules(b, site, &callee, &slots, result);
        if traits.loads {
            self.loads_rule(b, site, name, &slots, &targs);
        }
        // A result computed from a statically secret argument is secret too (chapter 03,
        // "Propagation"), except where `declassify` removes the label, for prompts, whose
        // sections keep labels at run time, and for `()`, which holds nothing.
        if secret_arg
            && traits.audited != Some(TrustKind::Declassify)
            && sig.kind != FnKind::Prompt
            && carries_data(result)
            && !self.types.secret_inside(result)
        {
            result = self.types.secret(result);
        }
        self.table(b.module).calls.insert(
            Key::from(span),
            CallInfo {
                callee: r,
                type_args: targs,
                args: slots
                    .into_iter()
                    .map(|s| s.unwrap_or(ArgSource::Default))
                    .collect(),
            },
        );
        if let Some(r) = r {
            self.log_use(b, r, sig, span, "calling");
        }
        result
    }

    fn call_return_type(
        &mut self,
        site: &CallSite<'_>,
        pairs: &[(ParamId, TypeId)],
        selected: Option<&[(String, RefineKind)]>,
    ) -> Result<TypeId, (Code, String)> {
        if let Some(selected) = selected {
            let Some(&(_, base)) = pairs.first() else {
                return Err((
                    Code::NoSignature,
                    "refined structured generation requires a schema type parameter".to_owned(),
                ));
            };
            return self.refined_result(base, selected);
        }
        Ok(match (site.sig.kind, site.r) {
            (FnKind::Prompt, Some(r)) => self.prompt_type(r, site.span),
            _ => self.types.substitute(site.sig.ret, pairs),
        })
    }

    fn call_dialect_rules(
        &mut self,
        b: &Body,
        site: &CallSite<'_>,
        callee: &Callee,
        slots: &[Option<ArgSource>],
        result: TypeId,
    ) {
        let given: Vec<(&str, bool)> = site
            .sig
            .params
            .iter()
            .zip(slots)
            .map(|(p, s)| {
                (
                    p.name.as_str(),
                    matches!(s, Some(ArgSource::Arg(_) | ArgSource::Receiver)),
                )
            })
            .collect();
        self.dialect_call(
            b.origin(),
            site.r,
            callee.std_name.as_ref().map(|(m, n)| (*m, n.as_str())),
            &given,
            result,
            site.span,
        );
    }

    /// A write of package state: a `@state` built-in that is not `@local` (only `state.get`
    /// reads); it may not be inside a concurrent branch.
    fn note_state_write(&mut self, b: &mut Body, site: &CallSite<'_>, callee: &Callee) {
        let (span, sig) = (site.span, site.sig);
        let origin = b.origin();
        if sig.traits.state
            && !sig.traits.local
            && let Some(n) = callee.std_name.as_ref().map(|(_, n)| n.as_str())
        {
            b.log.state_writes.push(span);
            if b.branch > 0 {
                self.report(
                    origin,
                    Code::BranchStateWrite,
                    span,
                    format!(
                        "`state.{n}` inside a concurrent branch or `par_fold`'s `step`, which may \
                         not write package state"
                    ),
                );
            }
        }
    }

    /// The type arguments of a call, paired with the callee's type parameters: the package's
    /// state type for `state.*`, the turbofish's, or inference variables.
    fn type_arguments(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        callee: &Callee,
    ) -> Vec<(ParamId, TypeId)> {
        let (span, sig, type_args) = (site.span, site.sig, site.type_args);
        let (origin, name) = (b.origin(), &callee.name);
        let mut pairs: Vec<(ParamId, TypeId)> = Vec::with_capacity(sig.type_params.len());
        if sig.traits.state {
            let state = self.state_type_at(b, span, name, !type_args.is_empty());
            for p in &sig.type_params {
                pairs.push((*p, state));
            }
        } else if type_args.is_empty() {
            for p in &sig.type_params {
                pairs.push((*p, self.types.new_var(*p)));
            }
        } else {
            let tparams = b.tparams.clone();
            let given: Vec<TypeId> = type_args
                .iter()
                .map(|t| self.lower_type(origin, &tparams, t))
                .collect();
            // A parameter bound as `Operands` is the type of an argument (a record the call
            // writes out): a turbofish callee the others, and may name it too.
            let named: Vec<usize> = (0..sig.type_params.len())
                .filter(|i| self.types.param_def(sig.type_params[*i]).bound != Bound::Operands)
                .collect();
            let all = given.len() == sig.type_params.len();
            if !all && given.len() != named.len() {
                self.report(
                    origin,
                    Code::TypeArguments,
                    span,
                    format!(
                        "`{name}` takes {} type argument(s), not {}",
                        named.len(),
                        given.len()
                    ),
                );
            }
            for (i, p) in sig.type_params.iter().enumerate() {
                let at = if all {
                    Some(i)
                } else {
                    named.iter().position(|n| *n == i)
                };
                let t = match at.and_then(|k| given.get(k)) {
                    Some(t) => self.explicit_bound(b, *p, *t, name, span),
                    None => self.types.new_var(*p),
                };
                pairs.push((*p, t));
            }
        }
        pairs
    }

    /// Which argument fills which parameter, and the arguments that fill none (reported).
    fn place_args(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        name: &str,
        nparams: usize,
    ) -> (Vec<Option<ArgSource>>, Vec<usize>) {
        let (span, sig, receiver, args) = (site.span, site.sig, site.receiver, site.args);
        let origin = b.origin();
        let mut slots: Vec<Option<ArgSource>> = vec![None; nparams];
        let mut unplaced: Vec<usize> = Vec::new();
        let mut next = 0usize;
        if receiver.is_some() {
            if nparams == 0 {
                self.report(
                    origin,
                    Code::Arguments,
                    span,
                    format!("`{name}` takes no arguments"),
                );
            } else {
                slots[0] = Some(ArgSource::Receiver);
                next = 1;
            }
        }
        for (k, arg) in args.iter().enumerate() {
            match &arg.name {
                None if next < nparams => {
                    slots[next] = Some(ArgSource::Arg(k));
                    next += 1;
                }
                None => {
                    self.report(
                        origin,
                        Code::Arguments,
                        arg.value.span,
                        format!("too many arguments: `{name}` takes {nparams}"),
                    );
                    unplaced.push(k);
                }
                Some(n) => match sig.param_index(&n.name) {
                    Some(i) if slots[i].is_none() => slots[i] = Some(ArgSource::Arg(k)),
                    Some(_) => {
                        self.report(
                            origin,
                            Code::Arguments,
                            n.span,
                            format!("the argument `{}` is given twice", n.name),
                        );
                        unplaced.push(k);
                    }
                    None => {
                        self.report(
                            origin,
                            Code::Arguments,
                            n.span,
                            format!("`{name}` has no parameter `{}`", n.name),
                        );
                        unplaced.push(k);
                    }
                },
            }
        }
        (slots, unplaced)
    }

    /// Checks the receiver and the arguments against the parameters: the ones that are not
    /// closures first, then what the call is expected to give, then the closures. Returns each
    /// argument that fit (its type, where it is and its parameter) and whether any was an error.
    fn check_args(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        callee: &Callee,
        (params, ret): (&[TypeId], TypeId),
        slots: &[Option<ArgSource>],
    ) -> (Vec<(TypeId, Span, usize)>, bool) {
        let (sig, receiver, args, expected) = (site.sig, site.receiver, site.args, site.expected);
        // Each argument that fit, with its type, where it is and its parameter: re-checked
        // once the type arguments are final.
        let mut placed: Vec<(TypeId, Span, usize)> = Vec::new();
        let mut saw_error = false;
        if let (Some((rt, at)), Some(p)) = (receiver, params.first()) {
            saw_error |= self.types.resolve(rt) == TypeId::ERROR;
            if self.mismatch(b, at, rt, *p) {
                placed.push((rt, at, 0));
            }
        }
        for closures in [false, true] {
            // An audited conversion's type comes from its argument (or turbofish), never
            // from what is expected of it: relating its result to an expected inference
            // variable now would bind that variable to the argument's untrusted type.
            if closures
                && sig.traits.audited.is_none()
                && let Some(want) = expected
                && self.types.has_vars(ret)
            {
                self.types.subtype_quiet(&mut self.memo, ret, want);
            }
            for (i, slot) in slots.iter().enumerate() {
                let Some(ArgSource::Arg(k)) = slot else {
                    continue;
                };
                let value = &args[*k].value;
                if is_closure(value) != closures {
                    continue;
                }
                let got = self.check_arg(b, site, callee, value, (i, params[i]));
                saw_error |= self.types.resolve(got) == TypeId::ERROR;
                if self.mismatch(b, value.span, got, params[i]) {
                    placed.push((got, value.span, i));
                }
            }
        }
        (placed, saw_error)
    }

    /// Checks one argument against its parameter's type, inside the branch or callback
    /// context its parameter gives it; returns its type.
    fn check_arg(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        callee: &Callee,
        value: &Expr,
        (i, want): (usize, TypeId),
    ) -> TypeId {
        let sig = site.sig;
        let branching = callee.branching();
        let in_branch = sig
            .params
            .get(i)
            .is_some_and(|p| branching.contains(&p.name.as_str()));
        b.branch += u32::from(in_branch);
        let callback = match (
            callee.std_name.as_ref().map(|(m, n)| (*m, n.as_str())),
            sig.params.get(i),
        ) {
            (Some(("model", "stream")), Some(p)) if p.name == "until" => Some(2),
            (Some(("model", "stream")), Some(p)) if p.name == "on_text" => Some(1),
            _ => None,
        };
        if let Some(c) = callback {
            b.callback.push(c);
        }
        // The elements of a list literal written as a `model.chat`'s or `model.loop`'s `tools`
        // are where a `tool` item may name its Ratio tool (R-HL/S1).
        let offers = match (
            callee.std_name.as_ref().map(|(m, n)| (*m, n.as_str())),
            sig.params.get(i),
            &value.kind,
        ) {
            (Some(("model", "chat" | "loop")), Some(p), ExprKind::List(items))
                if p.name == "tools" =>
            {
                items
                    .iter()
                    .filter(|it| !it.spread)
                    .map(|it| it.expr.span)
                    .collect()
            }
            _ => Vec::new(),
        };
        let pushed = offers.len();
        self.tool_offers.extend(offers);
        let got = self.expr(b, value, Some(want));
        self.tool_offers
            .truncate(self.tool_offers.len().saturating_sub(pushed));
        if callback.is_some() {
            b.callback.pop();
            // Only a closure written in place (checked where it stands) or a named
            // function (checked through what it calls) may be a callback: any other
            // function value's effects cannot be checked, so it is refused.
            let named = matches!(
                self.table_of(b.module).res.get(&Key::from(value.span)),
                Some(Res::Item(_))
            );
            if !is_closure(value) && !named && !self.is_loop_guard_call(b, value) {
                self.report(
                    b.origin(),
                    Code::EffectfulCallback,
                    value.span,
                    "a function value whose effects cannot be checked, as a callback of `model.stream` (pass a closure written here, or a named function)"
                        .to_owned(),
                );
            }
        }
        b.branch -= u32::from(in_branch);
        got
    }

    /// Whether `value` is a call of `think.loop_guard`, a pure built-in whose function has no
    /// effects to check (R-RT/LOOPV).
    fn is_loop_guard_call(&self, b: &Body, value: &Expr) -> bool {
        let ExprKind::Call { callee, .. } = &value.kind else {
            return false;
        };
        let Some(Res::Item(r)) = self.table_of(b.module).res.get(&Key::from(callee.span)) else {
            return false;
        };
        matches!(r.origin, Origin::Std(s) if self.std[s].name == "think")
            && item_name(&self.item(*r).kind).is_some_and(|i| i.name == "loop_guard")
    }

    /// `C0010`: the parameters without a default that no argument fills.
    fn report_missing_args(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        name: &str,
        slots: &[Option<ArgSource>],
    ) {
        let (span, sig) = (site.span, site.sig);
        let origin = b.origin();
        let missing: Vec<&str> = sig
            .params
            .iter()
            .zip(slots)
            .filter(|(p, s)| s.is_none() && !p.has_default)
            .map(|(p, _)| p.name.as_str())
            .collect();
        if !missing.is_empty() {
            self.report(
                origin,
                Code::Arguments,
                span,
                format!(
                    "`{name}` is missing the argument(s) {}",
                    crate::pattern::quote(&missing)
                ),
            );
        }
    }

    /// Checks each placed argument again against its final parameter type: a later argument
    /// may have widened a type argument past what an earlier one allowed. Returns whether any
    /// holds a secret, and those that fit.
    fn recheck_args(
        &mut self,
        b: &mut Body,
        placed: Vec<(TypeId, Span, usize)>,
        params: &[TypeId],
    ) -> (bool, Vec<(TypeId, Span)>) {
        let mut secret_arg = false;
        let mut fitted: Vec<(TypeId, Span)> = Vec::new();
        for (got, at, i) in placed {
            let want = self.types.resolve(params[i]);
            let got = self.types.resolve(got);
            secret_arg |= self.types.secret_inside(got);
            if self.mismatch(b, at, got, want) {
                fitted.push((got, at));
            }
        }
        (secret_arg, fitted)
    }

    /// A secrecy sink takes no secret; a parameter marked `@schema` takes a schema-able type.
    fn secrecy_rules(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        callee: &Callee,
        targs: &[TypeId],
        fitted: &[(TypeId, Span)],
    ) {
        let (span, sig) = (site.span, site.sig);
        let (origin, name, traits) = (b.origin(), &callee.name, &sig.traits);
        if traits.secrecy_sink {
            for (got, at) in fitted {
                if self.types.secret_inside(*got) {
                    let shown = self.types.display(*got);
                    self.report(
                        origin,
                        Code::Secret,
                        *at,
                        format!(
                            "`{shown}` holds a secret, which cannot reach `{name}` (a secrecy \
                             sink: it can send or keep its arguments outside the machine)"
                        ),
                    );
                }
            }
        }
        for (p, t) in sig.type_params.iter().zip(targs.iter().copied()) {
            let pname = self.types.param_def(*p).name.clone();
            if traits.schema.contains(&pname) {
                self.require_schema(b, t, span, &format!("`{name}`'s type argument `{pname}`"));
                if matches!(callee.std_name.as_ref(), Some(("agents", name)) if matches!(name.as_str(), "spawn_as" | "join_as" | "delegate_as" | "delegate_report"))
                    && self.types.secret_inside(t)
                {
                    self.report(
                        origin,
                        Code::ToolDecl,
                        span,
                        "a subagent report type cannot hold a `Secret`".to_owned(),
                    );
                }
            }
        }
    }

    /// The rules of the standard built-ins that are written out per name (quotes, verified
    /// and computed values, formal evaluation).
    fn std_rules(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        callee: &Callee,
        targs: &[TypeId],
        slots: &[Option<ArgSource>],
    ) {
        let (span, sig) = (site.span, site.sig);
        if let Some((module, fname)) = &callee.std_name {
            let named: Vec<(String, TypeId)> = sig
                .type_params
                .iter()
                .zip(targs.iter())
                .map(|(p, t)| (self.types.param_def(*p).name.clone(), *t))
                .collect();
            let single = self.writes_single_lowering(b, site, slots);
            self.quote_call_rules(b, module, fname, &named, single, span);
            self.verified_call_rules(b, module, fname, &named, span);
            self.computed_call_rules(b, module, fname, &named, span);
            self.formal_call_rules(b, site, (module, fname), &named, slots);
            if (*module, fname.as_str()) == ("model", "loop") {
                self.loop_bound_rule(b, site, slots);
            }
            if (*module, fname.as_str()) == ("model", "generate_watched") {
                self.loop_nudge_rule(b, site, slots);
            }
        }
    }

    /// `C0069`: a `model.loop` with no step cap needs something else that ends it, a `guard` or a
    /// `budget` on a frame written around it. A `max_steps` that may be `none` counts as `none`,
    /// and a `guard` that may be `none` as absent.
    fn loop_bound_rule(&mut self, b: &Body, site: &CallSite<'_>, slots: &[Option<ArgSource>]) {
        if b.capped {
            return;
        }
        let given = |name: &str| {
            let at = site.sig.params.iter().position(|p| p.name == name)?;
            match slots.get(at) {
                Some(Some(ArgSource::Arg(k))) => site.args.get(*k).map(|a| &a.value),
                _ => None,
            }
        };
        let (steps, guard) = (given("max_steps"), given("guard"));
        let uncapped = steps.is_some_and(|e| self.may_be_none(b, e));
        let guarded = guard.is_some_and(|e| !self.may_be_none(b, e));
        if uncapped && !guarded {
            let at = steps.map_or(site.span, |e| e.span);
            self.report(
                b.origin(),
                Code::LoopBound,
                at,
                "`max_steps: none` sets no step cap, so this loop needs a `guard` (such as \
                 `guard: {}`) or a frame whose `budget` caps `tokens`, `cost`, `wall`, \
                 `model_calls` or `tool_calls`"
                    .to_owned(),
            );
        }
    }

    /// `C0071`: the `nudge` of `model.generate_watched` is text the program's author wrote, so it
    /// is a string literal without interpolation or a declared `const`. A computed `Str` is
    /// refused whatever its type says: a trusted text built from a model's choice is one.
    fn loop_nudge_rule(&mut self, b: &Body, site: &CallSite<'_>, slots: &[Option<ArgSource>]) {
        let Some(at) = site.sig.params.iter().position(|p| p.name == "nudge") else {
            return;
        };
        let value = match slots.get(at) {
            Some(Some(ArgSource::Arg(k))) => site.args.get(*k).map(|a| &a.value),
            Some(Some(ArgSource::Receiver)) => None,
            _ => return,
        };
        let written = value.is_some_and(|e| {
            let mut inner = e;
            while let ExprKind::Paren(x) = &inner.kind {
                inner = x;
            }
            match &inner.kind {
                ExprKind::Lit(ast::Lit::Str(s)) => {
                    s.parts.iter().all(|p| matches!(p, ast::StrPart::Text(_)))
                }
                ExprKind::Lit(ast::Lit::None) => true,
                ExprKind::Name(_) | ExprKind::Member { .. } => {
                    matches!(
                        self.table_of(b.module).res.get(&Key::from(inner.span)),
                        Some(Res::Item(r)) if matches!(self.sig(*r), ItemSig::Const(_))
                    )
                }
                _ => false,
            }
        });
        if !written {
            self.report(
                b.origin(),
                Code::LoopNudge,
                value.map_or(site.span, |e| e.span),
                "`nudge` must be a string literal without interpolation or a `const`".to_owned(),
            );
        }
    }

    /// Whether an argument is the literal `none`, or has an optional type.
    fn may_be_none(&mut self, b: &Body, e: &Expr) -> bool {
        let mut inner = e;
        while let ExprKind::Paren(x) = &inner.kind {
            inner = x;
        }
        if matches!(inner.kind, ExprKind::Lit(ast::Lit::None)) {
            return true;
        }
        let Some(t) = self.table_of(b.module).type_at(inner.span) else {
            return false;
        };
        let t = self.types.resolve(t);
        matches!(self.types.get(t), Ty::Option(_))
    }

    /// `@secret_answers` makes the answers secret unless every question is written out plainly;
    /// `context.main` is recorded.
    fn answer_rules(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        callee: &Callee,
        slots: &[Option<ArgSource>],
        result: &mut TypeId,
    ) {
        let (span, sig, args) = (site.span, site.sig, site.args);
        let traits = &sig.traits;
        if traits.secret_answers && !plain_questions(args, slots) {
            // Answers are secret unless every question is written out without `secret: true`.
            if let Ty::List(elem) = *self.types.get(*result) {
                let secret = self.types.secret(elem);
                *result = self.types.list(secret);
            }
        }
        if callee
            .std_name
            .as_ref()
            .is_some_and(|(m, n)| *m == "context" && n == "main")
        {
            self.records.main_calls.push((b.module, span));
        }
    }

    /// The rules of the arguments' values: a setting key, and the parameters of which at least
    /// one must be given.
    fn argument_rules(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        name: &str,
        slots: &[Option<ArgSource>],
    ) {
        let (span, sig, args) = (site.span, site.sig, site.args);
        let (origin, traits) = (b.origin(), &sig.traits);
        if traits.setting_key
            && let Some(key) = first_literal(args, slots)
            && !crate::builtins::is_setting_key(&key)
        {
            self.report(
                origin,
                Code::Arguments,
                span,
                format!(
                    "`{name}`'s key must be an identifier of ASCII letters, digits and `_`, 1 to {} characters",
                    crate::builtins::SETTING_KEY_MAX
                ),
            );
        }
        // `model.cascade` without `accept` and without `min_confidence` would accept its first
        // tier always: refused, as a call that leaves every one of them out.
        if !traits.one_of.is_empty() {
            let given = sig
                .params
                .iter()
                .zip(slots)
                .any(|(p, s)| s.is_some() && traits.one_of.contains(&p.name));
            if !given {
                self.report(
                    origin,
                    Code::Arguments,
                    span,
                    format!(
                        "`{name}` needs at least one of `{}`",
                        traits.one_of.join("`, `")
                    ),
                );
            }
        }
    }

    /// An authored harness's result reaches every caller as deep-`Untrusted<R>` (chapter 07),
    /// and the load's type argument is a harness type.
    fn loads_rule(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
        name: &str,
        slots: &[Option<ArgSource>],
        targs: &[TypeId],
    ) {
        let (span, args) = (site.span, site.args);
        let origin = b.origin();
        let loaded = first_literal(args, slots);
        // An authored harness's result reaches every caller as deep-`Untrusted<R>`
        // (chapter 07): where the load may be authored (an `authored:` name, a computed
        // name) or the caller is authored (whatever it loads), `H`'s result must already
        // be untrusted, so no route returns trusted text into or out of authored code.
        let may_be_authored = self.is_authored(b.module)
            || loaded
                .as_deref()
                .is_none_or(crate::authored::may_name_authored);
        if may_be_authored
            && let Some(&h) = targs.first()
            && let Ty::Harness(_, ret) = self.types.get(h).clone()
            && self.types.holds_trusted_text(ret)
        {
            let shown = self.types.display(ret);
            // `Untrusted<…>` of a function, harness, handle or task is the type itself,
            // still refused: such results cannot cross the authored boundary at all.
            let mapped = self.types.untrusted(ret);
            let message = if self.types.holds_trusted_text(mapped) {
                format!(
                    "`{name}` may load an authored harness here, and its result `{shown}` \
                         holds a function, harness, handle, task or other value that cannot \
                         cross the authored boundary: return data (untrusted) instead"
                )
            } else {
                format!(
                    "`{name}` may load an authored harness here, whose result reaches the \
                         caller untrusted: write the harness type's result as \
                         `Untrusted<{shown}>`"
                )
            };
            self.report(origin, Code::AuthoredResult, span, message);
        }
        self.records.loads.push((b.module, span, loaded));
        let not_harness = targs
            .first()
            .filter(|h| !matches!(self.types.get(**h), Ty::Harness(..) | Ty::Error));
        if let Some(h) = not_harness {
            let shown = self.types.display(*h);
            self.report(
                    origin,
                    Code::TypeArguments,
                    span,
                    format!("`{name}` loads a harness, so its type argument is a harness type, not `{shown}`"),
                );
        }
    }
}
