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
            self.records.harness_calls.push((b.module, span));
        } else {
            b.log.values.push(span);
        }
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
        let t = self.types.resolve(t);
        let (params, ret, harness) = match self.types.get(t).clone() {
            Ty::Fn(ps, r) => (ps.to_vec(), r, false),
            Ty::Harness(ps, r) => (ps.to_vec(), r, true),
            Ty::Error => {
                self.unchecked_args(b, args);
                return TypeId::ERROR;
            }
            _ => {
                let shown = self.types.display(t);
                self.report(
                    origin,
                    Code::NotCallable,
                    span,
                    format!("a value of type `{shown}` cannot be called"),
                );
                self.unchecked_args(b, args);
                return TypeId::ERROR;
            }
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
        self.log_value_call(b, span, harness);
        let given: Vec<TypeId> = receiver
            .map(|(rt, _)| rt)
            .into_iter()
            .chain(
                args.iter()
                    .filter_map(|a| self.tables[b.module.0].type_at(a.value.span)),
            )
            .collect();
        let secret_arg = given.into_iter().any(|t| {
            let t = self.types.resolve(t);
            self.types.secret_inside(t)
        });
        let ret = if secret_arg && carries_data(ret) && !self.types.secret_inside(ret) {
            self.types.secret(ret)
        } else {
            ret
        };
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
