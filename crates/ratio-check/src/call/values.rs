//! Calls of function values, and the type parameters left open.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg};

use crate::body::Body;
use crate::check::{Checker, FnSig};
use crate::diag::Code;
use crate::tables::{ArgSource, CallInfo, Key};
use crate::types::{ParamId, Ty, TypeId};

use super::carries_data;

impl Checker<'_> {
    /// Notes a call of a function value: a harness value makes effects; any other is noted
    /// for the rule on harness defaults and configuration.
    fn log_value_call(&mut self, b: &mut Body, span: Span, harness: bool) {
        // Inside `model.stream`'s callbacks a function value's effects cannot be checked, so
        // calling one is refused (conservatively).
        if b.callback.last().is_some() {
            self.report(
                b.origin(),
                Code::EffectfulCallback,
                span,
                "calling a function value, whose effects cannot be checked, in a callback of `model.stream`, which may make no effect (`on_text`: but `session.stream` and logging)"
                    .to_owned(),
            );
        }
        if harness {
            b.log
                .direct
                .push((span, "calling a harness makes effects".to_owned()));
            b.log.harness_values.push(span);
            self.records.harness_calls.push((b.module, span));
        } else {
            b.log.values.push(span);
        }
    }

    /// Notes a harness value flowing where a function value is expected (`harness <: fn`):
    /// its later calls are calls of a function value, so the flow itself is recorded as a
    /// harness call, a site of every obligation and an effect of the item (fails closed).
    pub(crate) fn harness_erased(&mut self, b: &Body, span: Span) {
        self.records.harness_calls.push((b.module, span));
    }

    /// A call of a function value. It adds nothing to the body's effects: every function value
    /// was noted where it was made (a closure's body is checked in place) or named (a
    /// declaration, a built-in), so its effects are already counted there.
    pub(super) fn call_value(
        &mut self,
        b: &mut Body,
        span: Span,
        t: TypeId,
        receiver: Option<(TypeId, Span)>,
        type_args: &[ast::Type],
        args: &[Arg],
    ) -> TypeId {
        let origin = b.origin();
        let Some((params, ret, harness)) = self.value_shape(b, span, t, args) else {
            return TypeId::ERROR;
        };
        if !type_args.is_empty() {
            self.report(
                origin,
                Code::TypeArguments,
                span,
                "a function value takes no type arguments".to_owned(),
            );
        }
        let given = args.len() + usize::from(receiver.is_some());
        if given != params.len() {
            self.report(
                origin,
                Code::Arguments,
                span,
                format!(
                    "this function takes {} argument(s), not {given}",
                    params.len()
                ),
            );
        }
        let slots = self.value_args(b, receiver, args, &params);
        self.log_value_call(b, span, harness);
        let ret = self.secret_carrying_return(b, receiver, args, ret);
        self.table(b.module).calls.insert(
            Key::from(span),
            CallInfo {
                callee: None,
                type_args: Vec::new(),
                args: slots,
            },
        );
        ret
    }

    /// The parameters, return type and harness-ness of a callable value's type; `None` (after
    /// the report and the unchecked arguments) where it cannot be called.
    fn value_shape(
        &mut self,
        b: &mut Body,
        span: Span,
        t: TypeId,
        args: &[Arg],
    ) -> Option<(Vec<TypeId>, TypeId, bool)> {
        let t = self.types.resolve(t);
        match self.types.get(t).clone() {
            Ty::Fn(ps, r) => Some((ps.to_vec(), r, false)),
            Ty::Harness(ps, r) => Some((ps.to_vec(), r, true)),
            Ty::Error => {
                self.unchecked_args(b, args);
                None
            }
            _ => {
                let shown = self.types.display(t);
                self.report(
                    b.origin(),
                    Code::NotCallable,
                    span,
                    format!("a value of type `{shown}` cannot be called"),
                );
                self.unchecked_args(b, args);
                None
            }
        }
    }

    /// Checks the arguments of a call of a function value against its parameters, and gives each
    /// argument's source.
    fn value_args(
        &mut self,
        b: &mut Body,
        receiver: Option<(TypeId, Span)>,
        args: &[Arg],
        params: &[TypeId],
    ) -> Vec<ArgSource> {
        let origin = b.origin();
        let mut slots = Vec::new();
        let mut want = params.iter().copied();
        if let Some((rt, at)) = receiver {
            slots.push(ArgSource::Receiver);
            if let Some(p) = want.next() {
                self.mismatch(b, at, rt, p);
            }
        }
        for (k, arg) in args.iter().enumerate() {
            if let Some(n) = &arg.name {
                self.report(
                    origin,
                    Code::Arguments,
                    n.span,
                    "a function value takes positional arguments only".to_owned(),
                );
            }
            slots.push(ArgSource::Arg(k));
            match want.next() {
                Some(p) => {
                    self.expect(b, &arg.value, p);
                }
                None => {
                    self.expr(b, &arg.value, None);
                }
            }
        }
        slots
    }

    /// The return type of a call of a function value: wrapped in `Secret` when an argument holds
    /// a secret and the result can carry data.
    fn secret_carrying_return(
        &mut self,
        b: &Body,
        receiver: Option<(TypeId, Span)>,
        args: &[Arg],
        ret: TypeId,
    ) -> TypeId {
        let given: Vec<TypeId> = receiver
            .map(|(rt, _)| rt)
            .into_iter()
            .chain(
                args.iter()
                    .filter_map(|a| self.table_of(b.module).type_at(a.value.span)),
            )
            .collect();
        let secret_arg = given.into_iter().any(|t| {
            let t = self.types.resolve(t);
            self.types.secret_inside(t)
        });
        if secret_arg && carries_data(ret) && !self.types.secret_inside(ret) {
            self.types.secret(ret)
        } else {
            ret
        }
    }

    /// The type a `state.*` call works at: the declared `state` type of the calling module's
    /// package. Without a declaration, or with a turbofish (the type is never the caller's to
    /// choose: `state.get::<Str>()` would read untrusted state as trusted text), the call is
    /// refused and typed as an error.
    pub(super) fn state_type_at(
        &mut self,
        b: &Body,
        span: Span,
        name: &str,
        turbofish: bool,
    ) -> TypeId {
        let origin = b.origin();
        if turbofish {
            self.report(
                origin,
                Code::TypeArguments,
                span,
                format!(
                    "`state.{name}` takes no type arguments: its type is the package's declared \
                     `state` type"
                ),
            );
            return TypeId::ERROR;
        }
        if let Some(t) = self.package_state(b.module) {
            return t;
        }
        self.report(
            origin,
            Code::UnknownName,
            span,
            format!("`state.{name}` needs a `state` declaration in the package, and it has none"),
        );
        TypeId::ERROR
    }

    /// Closes to `()` each still-open type parameter of a built-in that only parameters left to
    /// their defaults mention, and not its result (`log.info("done")`'s `data: T?`): no value of
    /// it comes from the call and none goes back, so nothing is guessed (`()` rather than
    /// `Never`, so a `@schema(T)` parameter stays satisfied).
    pub(super) fn close_unused_params(
        &mut self,
        sig: &FnSig,
        pairs: &[(ParamId, TypeId)],
        slots: &[Option<ArgSource>],
    ) {
        for (p, t) in pairs {
            let resolved = self.types.resolve(*t);
            let Ty::Var(v) = *self.types.get(resolved) else {
                continue;
            };
            let probe = [(*p, TypeId::ERROR)];
            let mentions =
                |types: &mut crate::types::Types, ty: TypeId| types.substitute(ty, &probe) != ty;
            if mentions(&mut self.types, sig.ret) {
                continue;
            }
            let given = sig
                .params
                .iter()
                .zip(slots)
                .any(|(param, slot)| slot.is_some() && mentions(&mut self.types, param.ty));
            if !given {
                self.types.bind_var(v, TypeId::UNIT);
            }
        }
    }
}
