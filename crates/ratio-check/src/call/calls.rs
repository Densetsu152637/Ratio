//! Calls, pipes, method calls, composition and the functional syntax's calls.

use std::rc::Rc;

use ratio_names::prelude::{self, PreludeName};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, Expr, ExprKind, Ident};

use crate::body::Body;
use crate::builtins::{self};
use crate::check::{Checker, FnSig, ModRef};
use crate::diag::Code;
use crate::tables::{ArgSource, CallInfo, ItemRef, Key, LocalId, Origin, Res, Sugar};
use crate::types::{ParamId, Ty, TypeId};

use super::sig::CallSite;
use super::{Callable, InternalBuiltin, SArg, carries_data, stage_receiver};

/// What a call is given besides its callee: the written type arguments and arguments, and the
/// type expected of the call.
#[derive(Clone, Copy)]
struct CallParts<'a> {
    type_args: &'a [ast::Type],
    args: &'a [Arg],
    expected: Option<TypeId>,
}

impl Checker<'_> {
    /// A call `callee(args)`: a method call, `maybe.unwrap_or` (which is `??`), or a call of a
    /// declaration or a value.
    pub(crate) fn call(
        &mut self,
        b: &mut Body,
        e: &Expr,
        callee: &Expr,
        type_args: &[ast::Type],
        args: &[Arg],
        expected: Option<TypeId>,
    ) -> TypeId {
        if let ExprKind::Member {
            object,
            name,
            optional: false,
        } = &callee.kind
            && name.name == "unwrap_or"
            && type_args.is_empty()
            && let [x, d] = args
            && x.name.is_none()
            && d.name.is_none()
            && matches!(self.module_path(b, object), Some(ModRef::Std(s)) if self.std[s].name == "maybe")
        {
            // `maybe.unwrap_or(x, d)` is `x ?? d`.
            let want = expected.map(|t| self.types.option(t));
            let t = self.expr(b, &x.value, want);
            return self.unwrap_or(b, e.span, t, x.value.span, &d.value, expected);
        }
        if let ExprKind::Member {
            object,
            name,
            optional,
        } = &callee.kind
            && self.module_path(b, object).is_none()
            && self.type_path(b, object).is_none()
        {
            let parts = CallParts {
                type_args,
                args,
                expected,
            };
            return self.method_call(b, e, callee, (object, name, *optional), parts);
        }
        let target = self.callable(b, callee);
        let parts = CallParts {
            type_args,
            args,
            expected,
        };
        self.apply(b, e.span, target, None, parts)
    }

    pub(crate) fn pipe(
        &mut self,
        b: &mut Body,
        e: &Expr,
        lhs: &Expr,
        rhs: &Expr,
        expected: Option<TypeId>,
    ) -> TypeId {
        let left = self.expr(b, lhs, None);
        // A method stage, `x |> .m(a)`: the method call with `x` as its object.
        if stage_receiver(rhs) {
            b.stages.push(left);
            let t = self.expr(b, rhs, expected);
            b.stages.pop();
            return t;
        }
        // A stage that is a closure (a `_` stage, or a closure literal) is called
        // with the piped value, which gives its parameter's type.
        let mut stage = rhs;
        while let ExprKind::Paren(inner) = &stage.kind {
            stage = inner;
        }
        let closure = match &stage.kind {
            ExprKind::Implicit { hole, body } => {
                let t = self.implicit(b, *hole, body, None, Some(left));
                self.record_type(b.module, stage.span, t);
                Some(t)
            }
            ExprKind::Closure { params, .. } if params.len() == 1 && params[0].ty.is_none() => {
                b.closure_hint = Some(left);
                let t = self.expr(b, stage, None);
                b.closure_hint = None;
                Some(t)
            }
            _ => None,
        };
        if let Some(t) = closure {
            if !std::ptr::eq(stage, rhs) {
                self.record_type(b.module, rhs.span, t);
            }
            return self.call_value(b, e.span, t, Some((left, lhs.span)), &[], &[]);
        }
        let (callee, type_args, args): (&Expr, &[ast::Type], &[Arg]) = match &rhs.kind {
            ExprKind::Call {
                callee,
                type_args,
                args,
            } => (callee, type_args, args),
            _ => (rhs, &[], &[]),
        };
        let target = self.callable(b, callee);
        // The call's result is recorded at the pipe expression only (by `expr`).
        let parts = CallParts {
            type_args,
            args,
            expected,
        };
        self.apply(b, e.span, target, Some((left, lhs.span)), parts)
    }

    /// What a call's callee is: a declaration, or a value.
    fn callable(&mut self, b: &mut Body, callee: &Expr) -> Callable {
        let origin = b.origin();
        let found = match &callee.kind {
            ExprKind::Name(id) if b.local(&id.name).is_none() => {
                match self.scope_item(origin, &id.name) {
                    Some(Ok(r)) => Some(r),
                    Some(Err(())) => return Callable::Value(TypeId::ERROR),
                    None => match prelude::lookup(&id.name) {
                        Some(PreludeName::Function(f)) => self.control_function(f),
                        _ => None,
                    },
                }
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => match self.module_path(b, object) {
                Some(m) => {
                    if let Some(o) = m.origin() {
                        self.res(b, object.span, Res::Module(o));
                    }
                    match self.member_item(m, &name.name) {
                        Some(Ok(r)) => Some(r),
                        _ => None,
                    }
                }
                None => None,
            },
            _ => None,
        };
        if let Some(r) = found
            && let Some(sig) = self.fn_sig(r)
        {
            // Comprehension callbacks still need contextual typing for this diagnostic.
            if matches!(
                self.internal_builtin(b, r, callee.span),
                Some(InternalBuiltin::Refinement)
            ) {
                return Callable::Value(TypeId::ERROR);
            }
            self.dialect_use(b.origin(), r, callee.span);
            self.test_only_use(b, r, callee.span);
            self.res(b, callee.span, Res::Item(r));
            let ty = self.sig_type(r, &sig, callee.span);
            self.record_type(b.module, callee.span, ty);
            return Callable::Sig(Some(r), sig);
        }
        let t = self.expr(b, callee, None);
        Callable::Value(t)
    }

    /// Calls what the callee is: a declaration (checked against its signature) or a value.
    fn apply(
        &mut self,
        b: &mut Body,
        span: Span,
        target: Callable,
        receiver: Option<(TypeId, Span)>,
        parts: CallParts<'_>,
    ) -> TypeId {
        let CallParts {
            type_args,
            args,
            expected,
        } = parts;
        match target {
            Callable::Sig(r, sig) => {
                let site = CallSite {
                    span,
                    r,
                    sig: &sig,
                    receiver,
                    type_args,
                    args,
                    expected,
                };
                self.dispatch_refinement(b, &site)
                    .unwrap_or_else(|| self.call_sig(b, &site))
            }
            Callable::Value(t) => self.call_value(b, span, t, receiver, type_args, args),
        }
    }

    /// `object.name(args)` (`object?.name(args)` when `optional`): a field holding a function, or
    /// a method of the object's type, found in the type's module or in scope.
    fn method_call(
        &mut self,
        b: &mut Body,
        e: &Expr,
        callee: &Expr,
        (object, name, optional): (&Expr, &Ident, bool),
        parts: CallParts<'_>,
    ) -> TypeId {
        let CallParts {
            type_args,
            args,
            expected,
        } = parts;
        let origin = b.origin();
        let t = self.expr(b, object, None);
        let t = self.types.resolve(t);
        let base = if optional {
            self.optional_base(b, t, object.span)
        } else {
            t
        };
        let wrap = |this: &mut Self, ty: TypeId| if optional { this.types.option(ty) } else { ty };
        if base == TypeId::ERROR {
            self.unchecked_args(b, args);
            return TypeId::ERROR;
        }
        // `x.unwrap_or(d)` on an option is `x ?? d` (E-8).
        if !optional
            && name.name == "unwrap_or"
            && matches!(self.types.get(base), Ty::Option(_))
            && type_args.is_empty()
            && let [d] = args
            && d.name.is_none()
        {
            return self.unwrap_or(b, e.span, base, object.span, &d.value, expected);
        }
        // `f.then(g)` and `g.compose(f)` on a function value.
        if !optional
            && matches!(name.name.as_str(), "then" | "compose")
            && let Ty::Fn(ps, ret) = self.types.get(base).clone()
            && self.field_type(base, &name.name).is_none()
            && type_args.is_empty()
            && let [other] = args
            && other.name.is_none()
        {
            return self.compose(b, e, name, (ps.to_vec(), ret), &other.value);
        }
        if let Some(field) = self.field_type(base, &name.name) {
            self.res(b, callee.span, Res::Field(name.name.clone()));
            self.record_type(b.module, callee.span, field);
            let ty = self.call_value(b, e.span, field, None, type_args, args);
            return wrap(self, ty);
        }
        let Some(r) = self.method_candidate(origin, base, &name.name) else {
            let shown = self.types.display(base);
            self.report(
                origin,
                Code::NoMember,
                name.span,
                format!("`{shown}` has no method `{}`", name.name),
            );
            self.unchecked_args(b, args);
            return TypeId::ERROR;
        };
        let Some(sig) = self.fn_sig(r) else {
            return TypeId::ERROR;
        };
        if matches!(
            self.internal_builtin(b, r, name.span),
            Some(InternalBuiltin::Refinement)
        ) {
            return TypeId::ERROR;
        }
        self.dialect_use(b.origin(), r, name.span);
        self.test_only_use(b, r, callee.span);
        self.res(b, callee.span, Res::Item(r));
        let ty = self.sig_type(r, &sig, callee.span);
        self.record_type(b.module, callee.span, ty);
        let ty = self.call_sig(
            b,
            &CallSite {
                span: e.span,
                r: Some(r),
                sig: &sig,
                receiver: Some((base, object.span)),
                type_args,
                args,
                expected,
            },
        );
        wrap(self, ty)
    }

    /// The declaration a method call names: in the module of the object's type, else a function
    /// in scope (or of the prelude) that accepts the object as its first argument.
    fn method_candidate(&mut self, origin: Origin, base: TypeId, name: &str) -> Option<ItemRef> {
        let in_module =
            builtins::method_module(&self.types, base).and_then(|m| match self.std_module(m) {
                ModRef::Std(s) => self.std[s].scope.get(name).map(|&index| ItemRef {
                    origin: Origin::Std(s),
                    index,
                }),
                _ => None,
            });
        in_module.or_else(|| {
            let r = match self.scope_item(origin, name) {
                Some(Ok(r)) => Some(r),
                Some(Err(())) => None,
                None => match prelude::lookup(name) {
                    Some(PreludeName::Function(f)) => self.control_function(f),
                    _ => None,
                },
            }?;
            let sig = self.fn_sig(r)?;
            self.accepts(&sig, base).then_some(r)
        })
    }

    /// `x ?? d` for `x.unwrap_or(d)` and `maybe.unwrap_or(x, d)` (`t` is `x`'s type), checked
    /// as the coalescing it lowers to and recorded as [`Sugar::UnwrapOr`] at the call.
    fn unwrap_or(
        &mut self,
        b: &mut Body,
        span: Span,
        t: TypeId,
        at: Span,
        d: &Expr,
        expected: Option<TypeId>,
    ) -> TypeId {
        let resolved = self.types.resolve(t);
        let inner = match self.types.get(resolved) {
            Ty::Option(inner) => *inner,
            Ty::Error => TypeId::ERROR,
            _ => {
                let shown = self.types.display(t);
                self.report(
                    b.origin(),
                    Code::Mismatch,
                    at,
                    format!("`maybe.unwrap_or` takes an option, not `{shown}`"),
                );
                TypeId::ERROR
            }
        };
        let r = self.expr(b, d, expected.or(Some(inner)));
        self.table(b.module)
            .sugar
            .insert(Key::from(span), Sugar::UnwrapOr);
        self.join_all(b, &[(inner, at), (r, d.span)], expected, span)
    }

    /// `f.then(g)` (`|a| g(f(a))`) and `g.compose(f)` (the same), on function values: the
    /// receiver's type is `(ps, ret)`. `g` takes one argument.
    fn compose(
        &mut self,
        b: &mut Body,
        e: &Expr,
        name: &Ident,
        (ps, ret): (Vec<TypeId>, TypeId),
        other: &Expr,
    ) -> TypeId {
        let then = name.name == "then";
        // `f.then(g)` gives `g`'s parameter type: `f`'s result (`parse.then(_.score)`).
        let o = match &other.kind {
            ExprKind::Implicit { hole, body } if then => {
                let t = self.implicit(b, *hole, body, None, Some(ret));
                self.record_type(b.module, other.span, t);
                t
            }
            ExprKind::Closure { .. } if then => {
                b.closure_hint = Some(ret);
                let t = self.expr(b, other, None);
                b.closure_hint = None;
                t
            }
            _ => self.expr(b, other, None),
        };
        let o = self.types.resolve(o);
        let Ty::Fn(ops, oret) = self.types.get(o).clone() else {
            if o != TypeId::ERROR {
                let shown = self.types.display(o);
                self.report(
                    b.origin(),
                    Code::NotCallable,
                    other.span,
                    format!("`{}` composes with a function, not `{shown}`", name.name),
                );
            }
            return TypeId::ERROR;
        };
        // `then`: the receiver runs first; `compose`: the argument does.
        let (first, second) = if then {
            ((ps, ret), (ops.to_vec(), oret))
        } else {
            ((ops.to_vec(), oret), (ps, ret))
        };
        let [middle] = second.0.as_slice() else {
            self.report(
                b.origin(),
                Code::Arguments,
                if then { other.span } else { e.span },
                format!(
                    "`{}` composes with a function of one parameter, which receives the other's \
                     result",
                    name.name
                ),
            );
            return TypeId::ERROR;
        };
        self.mismatch(b, other.span, first.1, *middle);
        self.table(b.module).sugar.insert(
            Key::from(e.span),
            if then { Sugar::Then } else { Sugar::Compose },
        );
        self.table(b.module).calls.insert(
            Key::from(e.span),
            CallInfo {
                callee: None,
                type_args: Vec::new(),
                args: vec![ArgSource::Receiver, ArgSource::Arg(0)],
            },
        );
        self.types.function(first.0, second.1)
    }

    /// A built-in's declaration and signature, by module and name.
    fn std_signature(&self, module: &'static str, name: &str) -> Option<(ItemRef, Rc<FnSig>)> {
        let ModRef::Std(s) = self.std_module(module) else {
            return None;
        };
        let r = self.std[s].scope.get(name).map(|&index| ItemRef {
            origin: Origin::Std(s),
            index,
        })?;
        Some((r, self.fn_sig(r)?))
    }

    /// Checks the arguments of a functional-syntax call against the parameters, the closures
    /// last (after the expected type has been related to the return type); gives the arguments
    /// to check again against their final parameter types, and whether one had the error type.
    fn sugar_place(
        &mut self,
        b: &mut Body,
        args: &[SArg<'_>],
        params: &[TypeId],
        ret: TypeId,
        expected: Option<TypeId>,
    ) -> (Vec<(TypeId, Span, usize)>, bool) {
        let mut placed: Vec<(TypeId, Span, usize)> = Vec::new();
        let mut saw_error = false;
        for (i, arg) in args.iter().enumerate() {
            let Some(&want) = params.get(i) else {
                continue;
            };
            let (got, at) = match arg {
                SArg::Expr(x) => (self.expr(b, x, Some(want)), x.span),
                SArg::Typed(t, at) => (*t, *at),
                SArg::Lambda(_) => continue,
            };
            saw_error |= self.types.resolve(got) == TypeId::ERROR;
            if self.mismatch(b, at, got, want) {
                placed.push((got, at, i));
            }
        }
        if let Some(want) = expected
            && self.types.has_vars(ret)
        {
            self.types.subtype_quiet(&mut self.memo, ret, want);
        }
        let mut prev: Vec<(String, LocalId)> = Vec::new();
        for (i, arg) in args.iter().enumerate() {
            let (SArg::Lambda(lam), Some(&want)) = (arg, params.get(i)) else {
                continue;
            };
            let (got, bound) = self.lambda(b, lam, Some(want), &prev);
            prev = bound;
            saw_error |= self.types.resolve(got) == TypeId::ERROR;
            if self.mismatch(b, lam.pattern.span, got, want) {
                placed.push((got, lam.pattern.span, i));
            }
        }
        (placed, saw_error)
    }

    /// A call of the built-in `module.name` that the functional syntax makes, checked as the
    /// written call would be (as [`Checker::call_sig`] does for a built-in without special
    /// attributes): the type parameters as inference variables, the arguments that are not
    /// closures, then what the call is expected to give, then the closures; then every
    /// argument again against its final parameter type. Recorded at `key` as a call with the
    /// arguments in order (parameters past them take their defaults).
    pub(crate) fn sugar_call(
        &mut self,
        b: &mut Body,
        key: Span,
        (module, name): (&'static str, &'static str),
        args: &[SArg<'_>],
        expected: Option<TypeId>,
    ) -> TypeId {
        let Some((r, sig)) = self.std_signature(module, name) else {
            return self.no_signature(b.origin(), key, &format!("{module}.{name}"));
        };
        let pairs: Vec<(ParamId, TypeId)> = sig
            .type_params
            .iter()
            .map(|p| (*p, self.types.new_var(*p)))
            .collect();
        let params: Vec<TypeId> = sig
            .params
            .iter()
            .map(|p| self.types.substitute(p.ty, &pairs))
            .collect();
        let ret = self.types.substitute(sig.ret, &pairs);
        let (placed, saw_error) = self.sugar_place(b, args, &params, ret, expected);
        let shown = format!("{module}.{name}");
        self.close_vars(b, &pairs, &shown, key, saw_error);
        let mut secret_arg = false;
        for (got, at, i) in placed {
            let Some(&param) = params.get(i) else {
                continue;
            };
            let want = self.types.resolve(param);
            let got = self.types.resolve(got);
            secret_arg |= self.types.secret_inside(got);
            self.mismatch(b, at, got, want);
        }
        let mut result = self.types.resolve(ret);
        if secret_arg && carries_data(result) && !self.types.secret_inside(result) {
            result = self.types.secret(result);
        }
        let targs: Vec<TypeId> = pairs.iter().map(|(_, t)| self.types.resolve(*t)).collect();
        let sources = (0..params.len())
            .map(|i| {
                if i < args.len() {
                    ArgSource::Arg(i)
                } else {
                    ArgSource::Default
                }
            })
            .collect();
        self.table(b.module).calls.insert(
            Key::from(key),
            CallInfo {
                callee: Some(r),
                type_args: targs,
                args: sources,
            },
        );
        result
    }

    /// The built-in `module.name` and its signature.
    fn std_fn(&self, module: &'static str, name: &str) -> Option<(ItemRef, Rc<FnSig>)> {
        let r = match self.std_module(module) {
            ModRef::Std(s) => self.std[s].scope.get(name).map(|&index| ItemRef {
                origin: Origin::Std(s),
                index,
            }),
            _ => None,
        }?;
        let sig = self.fn_sig(r)?;
        Some((r, sig))
    }

    /// An `examples` section (slice S): the call `model.examples(pool, …)` when the pool's type
    /// is an `ExamplePool<Str>`, else `model.examples_framed(pool, …)`, so the checker picks the
    /// safe form by type and an untrusted pool is never put in an instruction position. The pool
    /// is the call's receiver and the named arguments follow; the call is recorded at the
    /// section's span. Whether the section's prompt is trusted.
    pub(crate) fn examples_section(
        &mut self,
        b: &mut Body,
        span: Span,
        pool: &Expr,
        args: &[Arg],
    ) -> bool {
        let t = self.expr(b, pool, None);
        let Some((_, plain)) = self.std_fn("model", "examples") else {
            self.no_signature(b.origin(), span, "model.examples");
            return false;
        };
        let fits = plain
            .params
            .first()
            .is_none_or(|p| self.types.subtype_quiet(&mut self.memo, t, p.ty));
        let name = if fits || self.types.resolve(t) == TypeId::ERROR {
            "examples"
        } else {
            "examples_framed"
        };
        let Some((r, sig)) = self.std_fn("model", name) else {
            self.no_signature(b.origin(), span, &format!("model.{name}"));
            return false;
        };
        let got = self.call_sig(
            b,
            &CallSite {
                span,
                r: Some(r),
                sig: &sig,
                receiver: Some((t, pool.span)),
                type_args: &[],
                args,
                expected: None,
            },
        );
        self.types.resolve(got) == TypeId::TRUSTED_PROMPT
    }

    /// Whether a value of type `t` can be the first argument of `sig`.
    fn accepts(&mut self, sig: &FnSig, t: TypeId) -> bool {
        let Some(first) = sig.params.first() else {
            return false;
        };
        let pairs: Vec<(ParamId, TypeId)> = sig
            .type_params
            .iter()
            .map(|p| (*p, self.types.new_var(*p)))
            .collect();
        let param = self.types.substitute(first.ty, &pairs);
        self.types.subtype_quiet(&mut self.memo, t, param)
    }

    pub(super) fn unchecked_args(&mut self, b: &mut Body, args: &[Arg]) {
        for arg in args {
            self.expr(b, &arg.value, None);
        }
    }
}
