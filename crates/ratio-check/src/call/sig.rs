//! A call of a declared function: its type parameters, arguments and result.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg};

use crate::body::{Body, is_closure};
use crate::builtins::{self, TrustKind};
use crate::check::{Checker, FnKind, FnSig, item_name};
use crate::diag::Code;
use crate::tables::{ArgSource, CallInfo, ItemRef, Key, Origin, Res};
use crate::types::{Bound, ParamId, Ty, TypeId};

use super::{carries_data, first_literal, plain_questions};

impl Checker<'_> {
    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "a call's parts and steps"
    )]
    pub(super) fn call_sig(
        &mut self,
        b: &mut Body,
        span: Span,
        r: Option<ItemRef>,
        sig: &FnSig,
        receiver: Option<(TypeId, Span)>,
        type_args: &[ast::Type],
        args: &[Arg],
        expected: Option<TypeId>,
    ) -> TypeId {
        let origin = b.origin();
        let name = r.and_then(|r| item_name(&self.item(r).kind)).map_or_else(
            || "this function".to_owned(),
            |i| builtins::builtin_name(&i.name).to_owned(),
        );
        // Type arguments: the package's state type for `state.*`, the turbofish's, or inference
        // variables.
        let mut pairs: Vec<(ParamId, TypeId)> = Vec::with_capacity(sig.type_params.len());
        // A write of package state, and the concurrent constructs whose function arguments run
        // as branches (chapter 03, "Branch restrictions").
        let std_name = r.and_then(|r| match r.origin {
            Origin::Std(s) => Some((self.std[s].name, name.clone())),
            Origin::Module(_) => None,
        });
        // A write: a `@state` built-in that is not `@local` (only `state.get` reads).
        if sig.traits.state
            && !sig.traits.local
            && let Some(n) = std_name.as_ref().map(|(_, n)| n.as_str())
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
        let branching: &[&str] = match std_name.as_ref().map(|(m, n)| (*m, n.as_str())) {
            Some(("control", "par" | "race")) => &["fs"],
            Some(("control", "par_map" | "par_map_settled")) => &["f"],
            Some(("control", "par_fold")) => &["f", "step"],
            _ => &[],
        };
        if sig.traits.state {
            let state = self.state_type_at(b, span, &name, !type_args.is_empty());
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
            // writes out): a turbofish names the others, and may name it too.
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
                    Some(t) => self.explicit_bound(b, *p, *t, &name, span),
                    None => self.types.new_var(*p),
                };
                pairs.push((*p, t));
            }
        }
        let params: Vec<TypeId> = sig
            .params
            .iter()
            .map(|p| self.types.substitute(p.ty, &pairs))
            .collect();
        let ret = match (sig.kind, r) {
            (FnKind::Prompt, Some(r)) => self.prompt_type(r, span),
            _ => self.types.substitute(sig.ret, &pairs),
        };
        // Which argument fills which parameter.
        let mut slots: Vec<Option<ArgSource>> = vec![None; params.len()];
        let mut unplaced: Vec<usize> = Vec::new();
        let mut next = 0usize;
        if receiver.is_some() {
            if params.is_empty() {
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
                None if next < params.len() => {
                    slots[next] = Some(ArgSource::Arg(k));
                    next += 1;
                }
                None => {
                    self.report(
                        origin,
                        Code::Arguments,
                        arg.value.span,
                        format!("too many arguments: `{name}` takes {}", params.len()),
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
        // The receiver and the arguments that are not closures, then what the call is expected
        // to give, then the closures.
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
                let in_branch = sig
                    .params
                    .get(i)
                    .is_some_and(|p| branching.contains(&p.name.as_str()));
                b.branch += u32::from(in_branch);
                let callback = match (
                    std_name.as_ref().map(|(m, n)| (*m, n.as_str())),
                    sig.params.get(i),
                ) {
                    (Some(("model", "stream")), Some(p)) if p.name == "until" => Some(2),
                    (Some(("model", "stream")), Some(p)) if p.name == "on_text" => Some(1),
                    _ => None,
                };
                if let Some(c) = callback {
                    b.callback.push(c);
                }
                let got = self.expr(b, value, Some(params[i]));
                if callback.is_some() {
                    b.callback.pop();
                    // Only a closure written in place (checked where it stands) or a named
                    // function (checked through what it calls) may be a callback: any other
                    // function value's effects cannot be checked, so it is refused.
                    let named = matches!(
                        self.tables[b.module.0].res.get(&Key::from(value.span)),
                        Some(Res::Item(_))
                    );
                    if !is_closure(value) && !named {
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
                saw_error |= self.types.resolve(got) == TypeId::ERROR;
                if self.mismatch(b, value.span, got, params[i]) {
                    placed.push((got, value.span, i));
                }
            }
        }
        for k in unplaced {
            self.expr(b, &args[k].value, None);
        }
        let missing: Vec<&str> = sig
            .params
            .iter()
            .zip(&slots)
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
        if r.is_some_and(|r| matches!(r.origin, Origin::Std(_))) {
            self.close_unused_params(sig, &pairs, &slots);
        }
        self.close_vars(b, &pairs, &name, span, saw_error);
        // A later argument may have widened a type argument past what an earlier one allowed
        // (`apply(id, web)` binds `T` to `Str` from `id`, then widens it to `Untrusted<Str>`
        // for `web`): every argument is checked again against its final parameter type.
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
        let mut result = self.types.resolve(ret);
        let mut targs: Vec<TypeId> = pairs.iter().map(|(_, t)| self.types.resolve(*t)).collect();
        let traits = &sig.traits;
        if let Some(kind) = traits.audited {
            let explicit = !type_args.is_empty();
            result = self.audited(b, span, kind, &mut targs, explicit, args, &slots);
        }
        if traits.secrecy_sink {
            for (got, at) in &fitted {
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
        for (p, t) in sig.type_params.iter().zip(targs.clone()) {
            let pname = self.types.param_def(*p).name.clone();
            if traits.schema.contains(&pname) {
                self.require_schema(b, t, span, &format!("`{name}`'s type argument `{pname}`"));
            }
        }
        if let Some((module, fname)) = &std_name {
            let named: Vec<(String, TypeId)> = sig
                .type_params
                .iter()
                .zip(targs.iter())
                .map(|(p, t)| (self.types.param_def(*p).name.clone(), *t))
                .collect();
            self.quote_call_rules(b, module, fname, &named, span);
            self.verified_call_rules(b, module, fname, &named, span);
            self.computed_call_rules(b, module, fname, &named, span);
            self.formal_call_rules(b, module, fname, &named, args, &slots, span);
        }
        if traits.secret_answers && !plain_questions(args, &slots) {
            // Answers are secret unless every question is written out without `secret: true`.
            if let Ty::List(elem) = *self.types.get(result) {
                let secret = self.types.secret(elem);
                result = self.types.list(secret);
            }
        }
        if std_name
            .as_ref()
            .is_some_and(|(m, n)| *m == "context" && n == "main")
        {
            self.records.main_calls.push((b.module, span));
        }
        if traits.setting_key
            && let Some(key) = first_literal(args, &slots)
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
                .zip(&slots)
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
        if traits.loads {
            let loaded = first_literal(args, &slots);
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
}
