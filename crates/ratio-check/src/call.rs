//! Names, members, variants and calls.
//!
//! Name resolution is lexical (chapter 03): locals, then the module's items and imports, then
//! the prelude. Where the expected type is an enum, a bare name that is not a local and names
//! one of its unit variants is that variant; where it is a `ToolName` or `ToolSet`, a bare name
//! is a tool (chapter 02, rule 10). `x.f(a)` calls `f` from the module of `x`'s type, else a
//! function `f` in scope whose first parameter accepts `x`.
//!
//! A call of a declared function binds its type parameters locally: from the turbofish, or
//! from inference variables solved by the arguments that are not closures, then by the type
//! expected of the call, then by the closures (whose parameter types come from what is known
//! by then). A type parameter still open is reported (`C0014`) rather than guessed.

use std::collections::HashMap;
use std::rc::Rc;

use ratio_names::prelude::{self, PreludeName};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, Expr, ExprKind, Ident, ItemKind, RecordLit};

use crate::body::{Body, is_closure};
use crate::builtins::{self, TrustKind};
use crate::check::{Checker, FnKind, FnSig, ItemSig, ModRef, item_name};
use crate::diag::Code;
use crate::tables::{ArgSource, CallInfo, ItemRef, Key, LocalId, Origin, Res, Sugar};
use crate::types::{Bound, EnumId, Erase, ParamId, Ty, TypeId};

/// An argument of a call the functional syntax makes (slice F).
pub(crate) enum SArg<'x> {
    /// An expression, checked as a written argument.
    Expr(&'x Expr),
    /// A value already checked (a comprehension's source, a chain's bind source).
    Typed(TypeId, Span),
    /// A closure the syntax makes.
    Lambda(Lambda<'x>),
}

/// A one-parameter closure of the functional syntax: a comprehension's condition or element,
/// or the rest of a chain block after a bind.
pub(crate) struct Lambda<'x> {
    pub(crate) pattern: &'x ast::Pattern,
    pub(crate) body: LambdaBody<'x>,
    /// What it is, for the messages about jumps and `var`s ("a comprehension").
    pub(crate) what: String,
    /// It binds what the previous closure of the call bound (a comprehension's element
    /// closure, after its condition's): the same pattern, once.
    pub(crate) reuse: bool,
}

pub(crate) enum LambdaBody<'x> {
    Expr(&'x Expr),
    /// Conditions joined by `and`.
    Conds(Vec<&'x Expr>),
    /// The rest of a comprehension, from its next `for` clause.
    Comp {
        element: &'x Expr,
        clauses: &'x [ast::CompClause],
    },
    /// The rest of a chain block after a bind (`end`: the bind, where a missing value is
    /// reported).
    Chain {
        stmts: &'x [ast::Stmt],
        kind: crate::body::ChainKind,
        end: Span,
    },
}

/// What a call's callee is.
enum Callable {
    /// A declaration with a signature.
    Sig(Option<ItemRef>, Rc<FnSig>),
    /// A value of some type.
    Value(TypeId),
}

impl Checker<'_> {
    // ---- names ----

    pub(crate) fn name_expr(
        &mut self,
        b: &mut Body,
        id: &Ident,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let origin = b.origin();
        if let Some(local) = b.local(&id.name) {
            self.res(b, span, Res::Local(local));
            return self.local_info(b, local).ty;
        }
        if let Some(target) = expected.map(|t| self.strip_option(t)) {
            if let Some(enum_id) = self.types.as_enum(target)
                && let Some(index) = self.types.enum_def(enum_id).variant(&id.name)
                && !self.types.enum_def(enum_id).variants[index].has_payload
            {
                self.res(b, span, Res::Variant(enum_id, index));
                return match self.types.get(target) {
                    Ty::Untrusted(inner) => *inner,
                    _ => target,
                };
            }
            if target == TypeId::TOOL_NAME {
                self.res(b, span, Res::Tool(id.name.clone()));
                return TypeId::TOOL_NAME;
            }
        }
        match self.scope_item(origin, &id.name) {
            Some(Ok(r)) => return self.item_value(b, r, expected, span),
            Some(Err(())) => return TypeId::ERROR,
            None => {}
        }
        if self.module_of(origin, &id.name).is_some() {
            self.report(
                origin,
                Code::UnknownName,
                span,
                format!(
                    "`{}` is a module, not a value; use one of its members",
                    id.name
                ),
            );
            return TypeId::ERROR;
        }
        if let Some(PreludeName::Function(f)) = prelude::lookup(&id.name) {
            return match self.control_function(f) {
                Some(r) => self.item_value(b, r, expected, span),
                None => self.no_signature(origin, span, f),
            };
        }
        let message = if builtins::primitive(&id.name).is_some()
            || self.std[0].scope.contains_key(&id.name)
        {
            format!("`{}` is a type, not a value", id.name)
        } else {
            format!("no value named `{}` is in scope", id.name)
        };
        self.report(origin, Code::UnknownName, span, message);
        TypeId::ERROR
    }

    /// Reports (`C0052`) `list.comprehend` named in source: what comprehensions lower to.
    fn internal_builtin(&mut self, b: &Body, r: ItemRef, span: Span) -> bool {
        let Origin::Std(s) = r.origin else {
            return false;
        };
        let internal = self.std[s].name == "list"
            && item_name(&self.item(r).kind).is_some_and(|i| i.name == "comprehend");
        if internal {
            self.report(
                b.origin(),
                Code::InternalBuiltin,
                span,
                "`list.comprehend` is internal (what a comprehension with `if` clauses lowers \
                 to): write `[e for x in xs if c]`"
                    .to_owned(),
            );
        }
        internal
    }

    fn no_signature(&mut self, origin: Origin, span: Span, name: &str) -> TypeId {
        self.report(
            origin,
            Code::NoSignature,
            span,
            format!("the checker has no signature for the built-in `{name}` yet"),
        );
        TypeId::ERROR
    }

    /// The built-in `control` function `name`, if the table has it.
    fn control_function(&self, name: &str) -> Option<ItemRef> {
        let ModRef::Std(s) = self.std_module("control") else {
            return None;
        };
        self.std[s].scope.get(name).map(|&index| ItemRef {
            origin: Origin::Std(s),
            index,
        })
    }

    pub(crate) fn res(&mut self, b: &Body, span: Span, res: Res) {
        self.table(b.module).res.insert(Key::from(span), res);
    }

    /// The value an item denotes when named.
    fn item_value(
        &mut self,
        b: &mut Body,
        r: ItemRef,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let origin = b.origin();
        let item = self.item(r);
        let name = item_name(&item.kind).map_or_else(String::new, |i| i.name.clone());
        match &item.kind {
            ItemKind::Const(_) => {
                self.res(b, span, Res::Item(r));
                if matches!(r.origin, Origin::Module(_)) {
                    b.log.consts.push((r, span));
                }
                self.const_type(r, span)
            }
            ItemKind::Fn(_) | ItemKind::Harness(_) | ItemKind::Prompt(_) => {
                let Some(sig) = self.fn_sig(r) else {
                    return TypeId::ERROR;
                };
                if self.internal_builtin(b, r, span) {
                    return TypeId::ERROR;
                }
                if let Some(why) = sig.traits.value_refusal(!sig.type_params.is_empty()) {
                    // Every rule a built-in's attributes impose must hold for a value too;
                    // these are enforced only where it is called, so it may only be called.
                    self.report(
                        origin,
                        Code::NotMonomorphic,
                        span,
                        format!(
                            "`{}` must be called directly, not used as a value: {why}",
                            builtins::builtin_name(&name)
                        ),
                    );
                    return TypeId::ERROR;
                }
                self.res(b, span, Res::Item(r));
                self.log_use(b, r, &sig, span, "referring to");
                let ty = self.sig_type(r, &sig, span);
                if sig.type_params.is_empty() {
                    return ty;
                }
                let pairs: Vec<(ParamId, TypeId)> = sig
                    .type_params
                    .iter()
                    .map(|p| (*p, self.types.new_var(*p)))
                    .collect();
                let ty = self.types.substitute(ty, &pairs);
                // Instantiated by the expected type. When it does not fit, the mismatch is
                // reported here, at the instantiation with its open parameters: closing them
                // to the error type first would make the value's type an error, which the
                // caller would let through silently (`let d: fn(Json) -> Str = json.decode`
                // would launder `Json` into `Str`).
                let fits = expected.is_none_or(|want| self.types.subtype(&mut self.memo, ty, want));
                if let (false, Some(want)) = (fits, expected) {
                    let shown = self.types.resolve(ty);
                    self.mismatch(b, span, shown, want);
                    self.close_vars(b, &pairs, &name, span, true);
                    return TypeId::ERROR;
                }
                self.close_vars(b, &pairs, &name, span, false);
                // The value-form rules: `@schema(T)` holds at the type it is named with, and a
                // generic declaration named at a type holding a secret is checked against what
                // it may do once its summary is known.
                for (p, t) in &pairs {
                    let pname = self.types.param_def(*p).name.clone();
                    if sig.traits.schema.contains(&pname) {
                        self.require_schema(
                            b,
                            *t,
                            span,
                            &format!("`{name}`'s type argument `{pname}`"),
                        );
                    }
                }
                if let Origin::Std(s) = r.origin {
                    let named: Vec<(String, TypeId)> = pairs
                        .iter()
                        .map(|(p, t)| (self.types.param_def(*p).name.clone(), *t))
                        .collect();
                    let module = self.std[s].name;
                    self.quote_call_rules(b, module, &name, &named, span);
                    self.verified_call_rules(b, module, &name, &named, span);
                    self.computed_call_rules(b, module, &name, &named, span);
                }
                if matches!(r.origin, Origin::Module(_)) {
                    let targs = pairs.iter().map(|(_, t)| *t).collect();
                    self.records.value_uses.push((b.module, span, r, targs));
                }
                self.types.resolve(ty)
            }
            ItemKind::Type(_) | ItemKind::Enum(_) => {
                self.report(
                    origin,
                    Code::UnknownName,
                    span,
                    format!("`{name}` is a type, not a value"),
                );
                TypeId::ERROR
            }
            ItemKind::Import(_) | ItemKind::State(_) | ItemKind::Test(_) => TypeId::ERROR,
        }
    }

    /// The function (or harness) type of a declaration.
    fn sig_type(&mut self, r: ItemRef, sig: &FnSig, span: Span) -> TypeId {
        let params = sig.params.iter().map(|p| p.ty).collect();
        let ret = if sig.kind == FnKind::Prompt {
            self.prompt_type(r, span)
        } else {
            sig.ret
        };
        if sig.kind == FnKind::Harness {
            self.types.harness(params, ret)
        } else {
            self.types.function(params, ret)
        }
    }

    /// Notes what using (calling or naming) a declaration means for purity.
    fn log_use(&mut self, b: &mut Body, r: ItemRef, sig: &FnSig, span: Span, how: &str) {
        let name = item_name(&self.item(r).kind).map_or_else(String::new, |i| i.name.clone());
        match (sig.kind, r.origin) {
            (FnKind::Builtin { pure: false }, Origin::Std(s)) => {
                let module = self.std[s].name;
                let shown = if module == "control" {
                    name
                } else {
                    format!("{module}.{name}")
                };
                // `model.stream`'s callbacks: `until` makes no effect, `on_text` only streams
                // and logs.
                if let Some(&level) = b.callback.last() {
                    let output = module == "log" || shown == "session.stream";
                    if level == 2 || !output {
                        let which = if level == 2 { "`until`" } else { "`on_text`" };
                        self.report(
                            b.origin(),
                            Code::EffectfulCallback,
                            span,
                            format!(
                                "{how} `{shown}` makes effects, which `model.stream`'s {which} may not do{}",
                                if level == 2 {
                                    ""
                                } else {
                                    " (only `session.stream` and logging)"
                                }
                            ),
                        );
                    }
                }
                b.log
                    .direct
                    .push((span, format!("{how} `{shown}` makes effects")));
            }
            (FnKind::Harness, _) => {
                b.log
                    .direct
                    .push((span, format!("{how} the harness `{name}` makes effects")));
                b.log.harnesses.push(r);
                if b.callback.last().is_some() {
                    b.log.in_until.push((r, span));
                }
                if b.branch > 0 {
                    b.log.in_branch.push((r, span));
                }
            }
            (FnKind::Fn | FnKind::Prompt, Origin::Module(_)) => {
                b.log.calls.push((r, span));
                if b.callback.last().is_some() {
                    b.log.in_until.push((r, span));
                }
                if b.branch > 0 {
                    b.log.in_branch.push((r, span));
                }
            }
            _ => {}
        }
    }

    /// Reports the type parameters inference left open (binding them to the error type), and
    /// applies the bounds `S` and `Num`.
    /// `quiet` leaves open parameters unreported, where an error already explains them (an
    /// argument of the error type, a mismatch the caller reports).
    fn close_vars(
        &mut self,
        b: &Body,
        pairs: &[(ParamId, TypeId)],
        callee: &str,
        span: Span,
        quiet: bool,
    ) {
        for (param, t) in pairs {
            let Ty::Var(v) = *self.types.get(*t) else {
                continue;
            };
            let resolved = self.types.resolve(*t);
            let pname = self.types.param_def(*param).name.clone();
            if matches!(self.types.get(resolved), Ty::Var(_)) && quiet {
                self.types.bind_var(v, TypeId::ERROR);
                continue;
            }
            if matches!(self.types.get(resolved), Ty::Var(_)) {
                self.report(
                    b.origin(),
                    Code::CannotInfer,
                    span,
                    format!(
                        "the type parameter `{pname}` of `{callee}` cannot be inferred; give it \
                         with a turbofish (`{callee}::<…>`)"
                    ),
                );
                self.types.bind_var(v, TypeId::ERROR);
                continue;
            }
            match self.types.param_def(*param).bound {
                Bound::None => {}
                Bound::Text => {
                    let text = if self.types.subtype(&mut self.memo, resolved, TypeId::STR) {
                        TypeId::STR
                    } else if self
                        .types
                        .subtype(&mut self.memo, resolved, TypeId::UNTRUSTED_STR)
                    {
                        TypeId::UNTRUSTED_STR
                    } else {
                        let shown = self.types.display(resolved);
                        self.report(
                            b.origin(),
                            Code::Mismatch,
                            span,
                            format!("`{callee}` takes text for `{pname}`, not `{shown}`"),
                        );
                        TypeId::ERROR
                    };
                    self.types.bind_var(v, text);
                }
                Bound::Prompt => {
                    let prompt =
                        if self
                            .types
                            .subtype(&mut self.memo, resolved, TypeId::TRUSTED_PROMPT)
                        {
                            TypeId::TRUSTED_PROMPT
                        } else if self.types.subtype(&mut self.memo, resolved, TypeId::PROMPT) {
                            TypeId::PROMPT
                        } else {
                            let shown = self.types.display(resolved);
                            self.report(
                                b.origin(),
                                Code::Mismatch,
                                span,
                                format!("`{callee}` takes a prompt for `{pname}`, not `{shown}`"),
                            );
                            TypeId::ERROR
                        };
                    self.types.bind_var(v, prompt);
                }
                Bound::Countable => {
                    if !self.countable(resolved) {
                        let shown = self.types.display(resolved);
                        self.report(
                            b.origin(),
                            Code::Mismatch,
                            span,
                            format!(
                                "`{callee}` counts text, a `Prompt` or a `Conversation`, not \
                                 `{shown}`"
                            ),
                        );
                        self.types.bind_var(v, TypeId::ERROR);
                    }
                }
                Bound::Operands => self.close_operands(b, resolved, v, callee, &pname, span),
                Bound::Num => {
                    if !matches!(
                        self.types.get(resolved),
                        Ty::Int | Ty::Float | Ty::Duration | Ty::Money | Ty::Error | Ty::Never
                    ) {
                        let shown = self.types.display(resolved);
                        self.report(
                            b.origin(),
                            Code::Mismatch,
                            span,
                            format!("`{callee}` takes a number for `{pname}`, not `{shown}`"),
                        );
                        self.types.bind_var(v, TypeId::ERROR);
                    }
                }
            }
        }
    }

    // ---- paths ----

    /// The module `e` names, when it is a module path (`list`, `critics`, `data.text`) and not
    /// shadowed by a local.
    pub(crate) fn module_path(&self, b: &Body, e: &Expr) -> Option<ModRef> {
        match &e.kind {
            ExprKind::Name(id) if b.local(&id.name).is_none() => {
                self.module_of(b.origin(), &id.name)
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => match &object.kind {
                ExprKind::Name(data)
                    if data.name == "data"
                        && b.local("data").is_none()
                        && self.module_of(b.origin(), "data").is_some() =>
                {
                    let sub = prelude::MODULES.iter().find(|m| **m == name.name)?;
                    Some(self.std_module(sub))
                }
                _ => None,
            },
            _ => None,
        }
    }

    /// The enum a type path in expression position names (`Effort`, `critics.Verdict`).
    pub(crate) fn type_path(&mut self, b: &Body, e: &Expr) -> Option<EnumId> {
        let mut idents: Vec<&Ident> = Vec::new();
        let mut at = e;
        loop {
            match &at.kind {
                ExprKind::Name(id) => {
                    idents.push(id);
                    break;
                }
                ExprKind::Member {
                    object,
                    name,
                    optional: false,
                } => {
                    idents.push(name);
                    at = object;
                }
                _ => return None,
            }
        }
        idents.reverse();
        if b.local(&idents[0].name).is_some() {
            return None;
        }
        let owned: Vec<Ident> = idents.into_iter().cloned().collect();
        self.type_path_idents(b, &owned)
    }

    /// The enum a written type path names, if it names one.
    pub(crate) fn type_path_idents(&mut self, b: &Body, idents: &[Ident]) -> Option<EnumId> {
        let origin = b.origin();
        let r = match idents {
            [one] => match self.scope_item(origin, &one.name) {
                Some(Ok(r)) => r,
                Some(Err(())) => return None,
                None => ItemRef {
                    origin: Origin::Std(0),
                    index: *self.std[0].scope.get(&one.name)?,
                },
            },
            [module, item] => {
                let m = self.module_of(origin, &module.name)?;
                self.member_item(m, &item.name)?.ok()?
            }
            _ => return None,
        };
        match self.sig(r).clone() {
            ItemSig::Enum(id) => Some(id),
            ItemSig::Alias { params, .. } if params.is_empty() => {
                let span = self.item(r).span;
                let t = self.item_type(origin, r, Vec::new(), span);
                match self.types.get(t) {
                    Ty::Enum(id, _) => Some(*id),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The variant a variant literal's path names: qualified, or bare (the expected enum's,
    /// else the one enum in scope that has it).
    pub(crate) fn resolve_variant(
        &mut self,
        b: &Body,
        path: &[Ident],
        target: Option<TypeId>,
        span: Span,
    ) -> Option<(EnumId, usize)> {
        let origin = b.origin();
        let last = path.last()?;
        if path.len() > 1 {
            let Some(id) = self.type_path_idents(b, &path[..path.len() - 1]) else {
                let names: Vec<&str> = path[..path.len() - 1]
                    .iter()
                    .map(|i| i.name.as_str())
                    .collect();
                self.report(
                    origin,
                    Code::UnknownVariant,
                    span,
                    format!("`{}` is not an enum", names.join(".")),
                );
                return None;
            };
            if let Some(index) = self.types.enum_def(id).variant(&last.name) {
                return Some((id, index));
            }
            let name = self.types.enum_def(id).name.clone();
            self.report(
                origin,
                Code::UnknownVariant,
                last.span,
                format!("`{name}` has no variant `{}`", last.name),
            );
            return None;
        }
        if let Some(t) = target
            && let Some(id) = self.types.as_enum(t)
            && let Some(index) = self.types.enum_def(id).variant(&last.name)
        {
            return Some((id, index));
        }
        for scope in [origin, Origin::Std(0)] {
            let found = self.variants_named(scope, &last.name);
            match found.as_slice() {
                [] => {}
                [one] => {
                    let index = self.types.enum_def(*one).variant(&last.name)?;
                    return Some((*one, index));
                }
                many => {
                    let names: Vec<String> = many
                        .iter()
                        .map(|id| self.types.enum_def(*id).name.clone())
                        .collect();
                    let names: Vec<&str> = names.iter().map(String::as_str).collect();
                    self.report(
                        origin,
                        Code::AmbiguousVariant,
                        last.span,
                        format!(
                            "the variant `{}` is in several enums ({}); qualify it",
                            last.name,
                            crate::pattern::quote(&names)
                        ),
                    );
                    return None;
                }
            }
        }
        self.report(
            origin,
            Code::UnknownVariant,
            last.span,
            format!("no enum in scope has a variant `{}`", last.name),
        );
        None
    }

    /// The enums visible at the top level of `origin` that have a variant `name`.
    fn variants_named(&mut self, origin: Origin, name: &str) -> Vec<EnumId> {
        if !self.variant_index.contains_key(&origin) {
            let mut index: HashMap<String, Vec<EnumId>> = HashMap::new();
            let refs: Vec<ItemRef> = match origin {
                Origin::Module(m) => self.loaded.modules[m.0]
                    .scope
                    .iter()
                    .filter_map(|(n, _, _)| self.scope_item(origin, n).and_then(Result::ok))
                    .collect(),
                Origin::Std(s) => self.std[s]
                    .scope
                    .values()
                    .map(|&index| ItemRef { origin, index })
                    .collect(),
            };
            for r in refs {
                if let ItemSig::Enum(id) = self.sig(r) {
                    for v in &self.types.enum_def(*id).variants {
                        let ids = index.entry(v.name.clone()).or_default();
                        if !ids.contains(id) {
                            ids.push(*id);
                        }
                    }
                }
            }
            for ids in index.values_mut() {
                ids.sort_unstable();
            }
            self.variant_index.insert(origin, index);
        }
        self.variant_index[&origin]
            .get(name)
            .cloned()
            .unwrap_or_default()
    }

    // ---- members ----

    pub(crate) fn member(
        &mut self,
        b: &mut Body,
        e: &Expr,
        object: &Expr,
        name: &Ident,
        optional: bool,
        expected: Option<TypeId>,
    ) -> TypeId {
        let origin = b.origin();
        if !optional && let Some(m) = self.module_path(b, object) {
            if let Some(o) = m.origin() {
                self.res(b, object.span, Res::Module(o));
            }
            return self.module_member(b, m, name, expected, e.span);
        }
        if !optional && let Some(enum_id) = self.type_path(b, object) {
            return self.unit_variant(b, enum_id, name, expected, e.span);
        }
        let t = self.expr(b, object, None);
        let t = self.types.resolve(t);
        let base = if optional {
            self.optional_base(b, t, object.span)
        } else {
            t
        };
        let field = self.field_type(base, &name.name);
        let ty = match field {
            Some(f) => {
                self.res(b, e.span, Res::Field(name.name.clone()));
                f
            }
            None if base == TypeId::ERROR => TypeId::ERROR,
            None => {
                let shown = self.types.display(base);
                let hint = if self.method_exists(base, &name.name) {
                    format!("; `{}` is a method, call it", name.name)
                } else {
                    String::new()
                };
                self.report(
                    origin,
                    Code::NoMember,
                    name.span,
                    format!("`{shown}` has no field `{}`{hint}", name.name),
                );
                TypeId::ERROR
            }
        };
        if optional { self.types.option(ty) } else { ty }
    }

    /// The value inside an option for `?.`.
    fn optional_base(&mut self, b: &Body, t: TypeId, span: Span) -> TypeId {
        match self.types.get(t) {
            Ty::Option(inner) => *inner,
            Ty::Error => TypeId::ERROR,
            _ => {
                let shown = self.types.display(t);
                let hint = if self.chain_kind_of(t) == Some(crate::body::ChainKind::Result) {
                    "; for the `Ok` value of a `Result`, write `(r?).f` (`?.` is optional chaining)"
                } else {
                    ""
                };
                self.report(
                    b.origin(),
                    Code::Operator,
                    span,
                    format!("`?.` needs an option on its left, not `{shown}`{hint}"),
                );
                TypeId::ERROR
            }
        }
    }

    /// `C0056`: a `Verified` in the type argument of a built-in that keeps a value past the call
    /// that made it (chapter 03, `Verified`).
    fn verified_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        span: Span,
    ) {
        let param = match (module, fname) {
            ("control", "cached" | "once") => "T",
            ("control", "memo") => "R",
            _ => return,
        };
        let Some((_, t)) = named.iter().find(|(n, _)| n == param) else {
            return;
        };
        let t = self.types.resolve(*t);
        if t != TypeId::ERROR && self.types.has_params(t) {
            // A generic body: refused where the call site that instantiates it is known
            // (`quote_instances`).
            self.records
                .quote_params
                .push((b.module, span, crate::analysis::VERIFIED_UNCHECKED));
        }
        if t != TypeId::ERROR && !self.types.has_vars(t) && self.types.holds_verified(t) {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::VerifiedUnminted,
                span,
                format!(
 "`{module}.{fname}` cannot take `{shown}`, which holds a `Verified`: a kept                      value may be restored from a tape or a store, which cannot check one"
                ),
            );
        }
    }

    /// `C0057`: a `Computed` in the type argument of a built-in that restores a value from
    /// outside the program (`json.decode`, a model reply's type) or keeps one past the call
    /// that made it (`cached`, `memo`, `once`): nothing there can check that an evaluator made it
    /// (chapter 03, `Computed`).
    fn computed_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        span: Span,
    ) {
        let (param, why) = match (module, fname) {
            ("json", "decode") => (
                "T",
                "a `Computed` is made only by an evaluator, never decoded from JSON",
            ),
            ("model", "generate_as" | "chat_as" | "generate_rated" | "cascade" | "extract") => (
                "T",
                "a `Computed` is made only by an evaluator, never written by a model",
            ),
            ("think", "steps") => (
                "A",
                "a `Computed` is made only by an evaluator, never written by a model",
            ),
            ("control", "cached" | "once") => (
                "T",
                "a cached value may be restored from a tape or a store, which cannot check a `Computed`",
            ),
            ("control", "memo") => (
                "R",
                "a memoised value may be restored from a tape, which cannot check a `Computed`",
            ),
            _ => return,
        };
        let Some((_, t)) = named.iter().find(|(n, _)| n == param) else {
            return;
        };
        let t = self.types.resolve(*t);
        if t != TypeId::ERROR && self.types.has_params(t) {
            // A generic body: refused where the call site that instantiates it is known
            // (`quote_instances`).
            self.records
                .quote_params
                .push((b.module, span, crate::analysis::COMPUTED_UNCHECKED));
        }
        if t != TypeId::ERROR && !self.types.has_vars(t) && self.types.holds_computed(t) {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::ComputedUnminted,
                span,
                format!(
                    "`{module}.{fname}` cannot take `{shown}`, which holds a `Computed`: {why}"
                ),
            );
        }
    }

    /// Applies the bound `Operands` to a call's inferred type: a type that is none is reported
    /// (`C0015`) and the parameter closes to the error type.
    fn close_operands(
        &mut self,
        b: &Body,
        resolved: TypeId,
        var: crate::types::VarId,
        callee: &str,
        pname: &str,
        span: Span,
    ) {
        if let Some(why) = self.operands_misfit(resolved) {
            self.report(
                b.origin(),
                Code::TypeArguments,
                span,
                format!("`{callee}`'s `{pname}` must be {why}"),
            );
            self.types.bind_var(var, TypeId::ERROR);
        }
    }

    /// Why `t` is no `Operands` record (chapter 06, `formal`), or `None` when it fits: a record
    /// of at most 64 fields, each an `Int`, `Float`, `Bool`, `Quote`, a `Computed` of an `Int`,
    /// `Float` or `Bool`, a list of one of these, or text (which only a regex takes).
    fn operands_misfit(&mut self, t: TypeId) -> Option<String> {
        let shown = self.types.display(t);
        match self.types.get(t).clone() {
            Ty::Error | Ty::Never => None,
            Ty::Record(fields) => {
                if fields.len() > 64 {
                    return Some(format!(
                        "a record of at most 64 fields, not `{shown}` ({} fields)",
                        fields.len()
                    ));
                }
                for f in &fields {
                    let ok = !f.optional && self.operand_field_fits(f.ty);
                    if !ok {
                        let fshown = self.types.display(f.ty);
                        return Some(format!(
                            "a record of numbers, booleans, `Quote`s, `Computed` numbers and \
                             booleans, or lists of them (text for a regex), but its field `{}` \
                             is `{fshown}`",
                            f.name
                        ));
                    }
                }
                None
            }
            _ => Some(format!(
                "a record of numbers, booleans, `Quote`s, `Computed` numbers and booleans, or \
                 lists of them, not `{shown}`"
            )),
        }
    }

    fn operand_field_fits(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::List(a) => self.operand_scalar_fits(*a),
            _ => self.operand_scalar_fits(t) || self.is_operand_text(t),
        }
    }

    fn operand_scalar_fits(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Quote | Ty::Error => true,
            Ty::Computed(a) => matches!(self.types.get(*a), Ty::Int | Ty::Float | Ty::Bool),
            _ => false,
        }
    }

    /// A text operand: only a `regex`'s subject.
    fn is_operand_text(&self, t: TypeId) -> bool {
        matches!(self.types.get(t), Ty::Str | Ty::UntrustedStr)
    }

    /// Whether a `Computed<T>` may hold a `T`: what an evaluator produces (`Int`, `Float`,
    /// `Bool`, `Sat`, `[Span]`); a type parameter or an unsolved variable is left to its
    /// instantiation.
    pub(crate) fn computed_result_fits(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Error | Ty::Param(_) | Ty::Var(_) => true,
            Ty::Enum(id, _) => {
                self.types.enum_def(*id).name == "Sat" && self.prelude_enum("Sat") == Some(*id)
            }
            Ty::List(a) => match self.types.get(*a) {
                Ty::Record(fields) => {
                    fields.len() == 2
                        && fields.iter().all(|f| !f.optional && f.ty == TypeId::INT)
                        && fields[0].name.as_ref() == "end"
                        && fields[1].name.as_ref() == "start"
                }
                Ty::Param(_) | Ty::Var(_) | Ty::Error => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// `C0015`: what `think.formalise` and `formal.eval` can check when `kind` is written as a
    /// variant: the result type `T` the kind produces, and the operands it takes (chapter 06,
    /// `formal`).
    #[allow(
        clippy::too_many_arguments,
        reason = "the call's pieces, as the other rules take them"
    )]
    fn formal_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        args: &[Arg],
        slots: &[Option<ArgSource>],
        span: Span,
    ) {
        let index = match (module, fname) {
            ("think", "formalise") => 1,
            ("formal", "eval") => 0,
            _ => return,
        };
        let t = named
            .iter()
            .find(|(n, _)| n == "T")
            .map(|(_, t)| self.types.resolve(*t))
            .filter(|t| {
                *t != TypeId::ERROR && !self.types.has_vars(*t) && !self.types.has_params(*t)
            });
        // Whatever the kind, a `Computed` holds only what an evaluator produces.
        if let Some(t) = t
            && !self.computed_result_fits(t)
        {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::TypeArguments,
                span,
                format!("`{module}.{fname}`'s `T` is `{shown}`: an evaluator produces an `Int`, `Float`, `Bool`, `Sat` or `[Span]`"),
            );
            return;
        }
        let Some(Some(ArgSource::Arg(slot))) = slots.get(index) else {
            return;
        };
        let at = args[*slot].value.span;
        let Some(&crate::tables::Res::Variant(kinds, variant)) = self.tables[b.module.0]
            .res
            .get(&crate::tables::Key::from(at))
        else {
            return;
        };
        if self.prelude_enum("FormalKind") != Some(kinds) {
            return;
        }
        let kind = self.types.enum_def(kinds).variants[variant].name.clone();
        if let Some(t) = t {
            let list_of_span = |this: &Self| matches!(this.types.get(t), Ty::List(_));
            let ok = match kind.as_str() {
                "expr" => matches!(self.types.get(t), Ty::Int | Ty::Float | Ty::Bool),
                "regex" => matches!(self.types.get(t), Ty::Int | Ty::Bool) || list_of_span(self),
                "constraint" => {
                    matches!(self.types.get(t), Ty::Bool | Ty::Enum(..))
                }
                _ => true,
            };
            if !ok {
                let shown = self.types.display(t);
                self.report(
                    b.origin(),
                    Code::TypeArguments,
                    span,
                    format!("a `{kind}` formal object cannot produce `{shown}` for `{module}.{fname}`'s `T`"),
                );
            }
        }
        let operands = named
            .iter()
            .find(|(n, _)| n == "Operands")
            .map(|(_, t)| self.types.resolve(*t));
        if let Some(r) = operands
            && let Ty::Record(fields) = self.types.get(r).clone()
        {
            let text = fields.iter().filter(|f| self.is_operand_text(f.ty)).count();
            let bad = match kind.as_str() {
                "regex" => (fields.len() != 1 || text != 1)
                    .then_some("exactly one text field, the subject"),
                _ => (text > 0).then_some("no text field (only a `regex` takes text)"),
            };
            if let Some(want) = bad {
                let shown = self.types.display(r);
                self.report(
                    b.origin(),
                    Code::TypeArguments,
                    span,
                    format!("a `{kind}` formal object takes {want}, not `{shown}`"),
                );
            }
        }
    }

    /// `C0054` and `C0055`: a `Quote` in the type argument of a built-in that cannot check one
    /// (chapter 03, `Quote`; chapter 05, "Quoted fields"). `named` are the call's type
    /// arguments with the names the built-in's signature gives them.
    fn quote_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        span: Span,
    ) {
        let (param, code, why) = match (module, fname) {
            ("json", "decode") => (
                "T",
                Code::QuoteUnchecked,
                "a `Quote` is made only by checking a model's reply against its evidence, never decoded from JSON",
            ),
            ("control", "cached" | "once") => (
                "T",
                Code::QuoteUnchecked,
                "a cached value may be restored from a tape or a store, which cannot check a `Quote`",
            ),
            ("control", "memo") => (
                "R",
                Code::QuoteUnchecked,
                "a memoised value may be restored from a tape, which cannot check a `Quote`",
            ),
            ("model", "chat_as") => (
                "T",
                Code::QuoteNoEvidence,
                "a conversation's messages are not evidence a `Quote` can be checked against",
            ),
            ("think", "steps") => (
                "A",
                Code::QuoteNoEvidence,
                "the steps' notes are not evidence a `Quote` can be checked against",
            ),
            _ => return,
        };
        let Some((_, t)) = named.iter().find(|(n, _)| n == param) else {
            return;
        };
        let t = self.types.resolve(*t);
        if t != TypeId::ERROR && self.types.has_params(t) {
            // A generic body: what the type holds depends on the call site that instantiates
            // it, which `quote_instances` refuses once the summaries are known.
            let bit = if code == Code::QuoteUnchecked {
                crate::analysis::QUOTE_UNCHECKED
            } else {
                crate::analysis::QUOTE_NO_EVIDENCE
            };
            self.records.quote_params.push((b.module, span, bit));
        }
        if t != TypeId::ERROR && !self.types.has_vars(t) && self.types.holds_quote(t) {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                code,
                span,
                format!("`{module}.{fname}` cannot take `{shown}`, which holds a `Quote`: {why}"),
            );
        }
    }

    /// The type a read of field `name` of a value of type `t` gives.
    fn field_type(&mut self, t: TypeId, name: &str) -> Option<TypeId> {
        if matches!(self.types.get(t), Ty::Quote) {
            return self.types.quote_field(name);
        }
        if matches!(self.types.get(t), Ty::Verified) {
            return None;
        }
        if let Ty::Computed(inner) = *self.types.get(t) {
            return match name {
                "value" => Some(inner),
                "kind" => Some(self.known_type("FormalKind")),
                "object" => Some(TypeId::UNTRUSTED_STR),
                "by" => Some(self.known_type("Evaluator")),
                "used" => Some(self.types.list(TypeId::STR)),
                _ => None,
            };
        }
        let Ty::Record(fields) = self.types.get(t).clone() else {
            return None;
        };
        let f = &fields[crate::types::field_index(&fields, name)?];
        Some(if f.optional {
            self.types.option(f.ty)
        } else {
            f.ty
        })
    }

    fn method_exists(&self, t: TypeId, name: &str) -> bool {
        builtins::method_module(&self.types, t).is_some_and(|m| match self.std_module(m) {
            ModRef::Std(s) => self.std[s].scope.contains_key(name),
            _ => false,
        })
    }

    fn module_member(
        &mut self,
        b: &mut Body,
        m: ModRef,
        name: &Ident,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let origin = b.origin();
        match m {
            ModRef::Broken => TypeId::ERROR,
            ModRef::Missing(module) => {
                let full = format!("{module}.{}", name.name);
                self.no_signature(origin, span, &full)
            }
            ModRef::User(_) | ModRef::Std(_) => match self.member_item(m, &name.name) {
                Some(Ok(r)) => self.item_value(b, r, expected, span),
                Some(Err(r)) => {
                    self.private(origin, name, r);
                    TypeId::ERROR
                }
                None => {
                    let internal = match m {
                        ModRef::Std(s) => match (self.std[s].name, name.name.as_str()) {
                            ("maybe", "unwrap_or") => Some(
                                "`maybe.unwrap_or` is not a built-in but `x ?? d` (lazy in \
                                 `d`): write `x.unwrap_or(d)` or `maybe.unwrap_or(x, d)` with \
                                 positional arguments; it is not a value or a pipe stage",
                            ),
                            ("model", "prioritize_inline") => Some(
                                "`model.prioritize_inline` is not a built-in but what a \
                                 section's `priority` clause lowers to: write `context history \
                                 priority 3`, or call `model.prioritize`",
                            ),
                            _ => None,
                        },
                        _ => None,
                    };
                    if let Some(message) = internal {
                        self.report(origin, Code::InternalBuiltin, span, message.to_owned());
                        TypeId::ERROR
                    } else if let ModRef::Std(s) = m {
                        let full = format!("{}.{}", self.std[s].name, name.name);
                        self.no_signature(origin, span, &full)
                    } else {
                        self.report(
                            origin,
                            Code::NoMember,
                            name.span,
                            format!("the module defines no `{}`", name.name),
                        );
                        TypeId::ERROR
                    }
                }
            },
        }
    }

    fn unit_variant(
        &mut self,
        b: &Body,
        enum_id: EnumId,
        name: &Ident,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let origin = b.origin();
        let def = self.types.enum_def(enum_id);
        let Some(index) = def.variant(&name.name) else {
            let shown = def.name.clone();
            self.report(
                origin,
                Code::UnknownVariant,
                name.span,
                format!("`{shown}` has no variant `{}`", name.name),
            );
            return TypeId::ERROR;
        };
        if def.variants[index].has_payload {
            self.report(
                origin,
                Code::UnknownVariant,
                span,
                format!(
                    "the variant `{}` has a payload; write `{} {{ … }}`",
                    name.name, name.name
                ),
            );
            return TypeId::ERROR;
        }
        self.res(b, span, Res::Variant(enum_id, index));
        let target = expected.map(|t| self.strip_option(t));
        let (ty, fresh) = self.enum_instance(enum_id, target);
        if let Some(want) = target {
            self.types.subtype_quiet(&mut self.memo, ty, want);
        }
        let ty = self.types.resolve(ty);
        if fresh {
            self.unbound_args(b, ty, span);
        }
        self.types.resolve(ty)
    }

    // ---- calls ----

    #[allow(clippy::too_many_arguments, reason = "a call's parts")]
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
            return self.method_call(
                b, e, callee, object, name, *optional, type_args, args, expected,
            );
        }
        let target = self.callable(b, callee);
        self.apply(b, e.span, target, None, type_args, args, expected)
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
        self.apply(
            b,
            e.span,
            target,
            Some((left, lhs.span)),
            type_args,
            args,
            expected,
        )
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
            self.internal_builtin(b, r, callee.span);
            self.res(b, callee.span, Res::Item(r));
            let ty = self.sig_type(r, &sig, callee.span);
            self.record_type(b.module, callee.span, ty);
            return Callable::Sig(Some(r), sig);
        }
        let t = self.expr(b, callee, None);
        Callable::Value(t)
    }

    #[allow(clippy::too_many_arguments, reason = "a call's parts")]
    fn apply(
        &mut self,
        b: &mut Body,
        span: Span,
        target: Callable,
        receiver: Option<(TypeId, Span)>,
        type_args: &[ast::Type],
        args: &[Arg],
        expected: Option<TypeId>,
    ) -> TypeId {
        match target {
            Callable::Sig(r, sig) => {
                self.call_sig(b, span, r, &sig, receiver, type_args, args, expected)
            }
            Callable::Value(t) => self.call_value(b, span, t, receiver, type_args, args),
        }
    }

    #[allow(clippy::too_many_arguments, reason = "a method call's parts")]
    fn method_call(
        &mut self,
        b: &mut Body,
        e: &Expr,
        callee: &Expr,
        object: &Expr,
        name: &Ident,
        optional: bool,
        type_args: &[ast::Type],
        args: &[Arg],
        expected: Option<TypeId>,
    ) -> TypeId {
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
        let in_module =
            builtins::method_module(&self.types, base).and_then(|m| match self.std_module(m) {
                ModRef::Std(s) => self.std[s].scope.get(&name.name).map(|&index| ItemRef {
                    origin: Origin::Std(s),
                    index,
                }),
                _ => None,
            });
        let candidate = in_module.or_else(|| {
            let r = match self.scope_item(origin, &name.name) {
                Some(Ok(r)) => Some(r),
                Some(Err(())) => None,
                None => match prelude::lookup(&name.name) {
                    Some(PreludeName::Function(f)) => self.control_function(f),
                    _ => None,
                },
            }?;
            let sig = self.fn_sig(r)?;
            self.accepts(&sig, base).then_some(r)
        });
        let Some(r) = candidate else {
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
        self.internal_builtin(b, r, name.span);
        self.res(b, callee.span, Res::Item(r));
        let ty = self.sig_type(r, &sig, callee.span);
        self.record_type(b.module, callee.span, ty);
        let ty = self.call_sig(
            b,
            e.span,
            Some(r),
            &sig,
            Some((base, object.span)),
            type_args,
            args,
            expected,
        );
        wrap(self, ty)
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
        let r = match self.std_module(module) {
            ModRef::Std(s) => self.std[s].scope.get(name).map(|&index| ItemRef {
                origin: Origin::Std(s),
                index,
            }),
            _ => None,
        };
        let Some((r, sig)) = r.and_then(|r| Some((r, self.fn_sig(r)?))) else {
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
        let shown = format!("{module}.{name}");
        self.close_vars(b, &pairs, &shown, key, saw_error);
        let mut secret_arg = false;
        for (got, at, i) in placed {
            let want = self.types.resolve(params[i]);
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
            span,
            Some(r),
            &sig,
            Some((t, pool.span)),
            &[],
            args,
            None,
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

    fn unchecked_args(&mut self, b: &mut Body, args: &[Arg]) {
        for arg in args {
            self.expr(b, &arg.value, None);
        }
    }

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
    fn call_value(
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
    fn state_type_at(&mut self, b: &Body, span: Span, name: &str, turbofish: bool) -> TypeId {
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
    fn close_unused_params(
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

    #[allow(
        clippy::too_many_arguments,
        clippy::too_many_lines,
        reason = "a call's parts and steps"
    )]
    fn call_sig(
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

    /// A call of `trust`, `as_task` or `declassify`: the type it converts to, which must be
    /// monomorphic (`C0036`), recorded as a trust site. `trust`'s `T`, unless given, is the
    /// argument's type with its trust labels removed (`Untrusted<Verdict>` gives `Verdict`),
    /// never what generic inference would bind (the argument's own, untrusted, type).
    #[allow(clippy::too_many_arguments, reason = "a call's parts")]
    fn audited(
        &mut self,
        b: &Body,
        span: Span,
        kind: TrustKind,
        targs: &mut [TypeId],
        explicit: bool,
        args: &[Arg],
        slots: &[Option<ArgSource>],
    ) -> TypeId {
        let to = match kind {
            TrustKind::Trust => {
                let t = targs.first().copied().unwrap_or(TypeId::ERROR);
                let t = if explicit {
                    t
                } else {
                    self.types.erase(t, Erase::Trust)
                };
                if let Some(slot) = targs.first_mut() {
                    *slot = t;
                }
                t
            }
            TrustKind::Declassify => targs.first().copied().unwrap_or(TypeId::ERROR),
            TrustKind::AsTask => TypeId::BRIEF,
        };
        let reason = match slots.get(1) {
            Some(Some(ArgSource::Arg(k))) => literal_text(&args[*k].value),
            _ => None,
        };
        self.records
            .trust_sites
            .push((b.module, span, kind, to, reason));
        if self.types.has_params(to) || self.types.has_vars(to) {
            let shown = self.types.display(to);
            self.report(
                b.origin(),
                Code::NotMonomorphic,
                span,
                format!(
                    "`{}` converts only at a monomorphic type, and `{shown}` is or holds a type \
                     parameter: a generic helper cannot become a general-purpose launderer",
                    kind.name()
                ),
            );
            return TypeId::ERROR;
        }
        to
    }

    /// Checks an explicit type argument against its parameter's bound.
    /// Whether `t` is chapter 06's `Countable`: text (trusted or not), a prompt, or a
    /// conversation. A secret is none of them.
    fn countable(&mut self, t: TypeId) -> bool {
        matches!(
            self.types.get(t),
            Ty::Error | Ty::Never | Ty::Handle(crate::types::Handle::Conversation)
        ) || self.types.subtype(&mut self.memo, t, TypeId::UNTRUSTED_STR)
            || self.types.subtype(&mut self.memo, t, TypeId::PROMPT)
    }

    fn explicit_bound(
        &mut self,
        b: &Body,
        p: ParamId,
        t: TypeId,
        callee: &str,
        span: Span,
    ) -> TypeId {
        let ok = match self.types.param_def(p).bound {
            Bound::None => true,
            Bound::Text => matches!(self.types.get(t), Ty::Str | Ty::UntrustedStr | Ty::Error),
            Bound::Num => matches!(
                self.types.get(t),
                Ty::Int | Ty::Float | Ty::Duration | Ty::Money | Ty::Error
            ),
            Bound::Countable => self.countable(t),
            Bound::Prompt => matches!(
                self.types.get(t),
                Ty::Prompt | Ty::TrustedPrompt | Ty::Error
            ),
            Bound::Operands => self.operands_misfit(t).is_none(),
        };
        if ok {
            return t;
        }
        let pname = self.types.param_def(p).name.clone();
        let shown = self.types.display(t);
        self.report(
            b.origin(),
            Code::TypeArguments,
            span,
            format!("`{shown}` does not fit `{callee}`'s type parameter `{pname}`"),
        );
        TypeId::ERROR
    }

    pub(crate) fn with_override(
        &mut self,
        b: &mut Body,
        call: &Expr,
        config: &RecordLit,
        expected: Option<TypeId>,
    ) -> TypeId {
        let t = self.expr(b, call, expected);
        let harness = match &call.kind {
            ExprKind::Call { callee, .. } => self.tables[b.module.0]
                .type_at(callee.span)
                .map(|c| self.types.resolve(c))
                .is_some_and(|c| matches!(self.types.get(c), Ty::Harness(..) | Ty::Error)),
            _ => false,
        };
        if !harness {
            self.report(
                b.origin(),
                Code::OverrideNotHarness,
                config.span,
                "`with { … }` overrides apply only to a call of a harness".to_owned(),
            );
        }
        let want = self.known_type("HarnessConfig");
        let got = self.record_lit(b, config, Some(want), Code::RecordFields);
        self.mismatch(b, config.span, got, want);
        self.config_rules(b, config, false);
        t
    }

    /// `x is Variant`.
    pub(crate) fn is_test(&mut self, b: &mut Body, left: TypeId, rhs: &Expr) {
        let origin = b.origin();
        let left = self.types.resolve(left);
        if left == TypeId::ERROR {
            return;
        }
        let Some(enum_id) = self.types.as_enum(left) else {
            let shown = self.types.display(left);
            self.report(
                origin,
                Code::Operator,
                rhs.span,
                format!("`is` tests the variant of an enum value, not of `{shown}`"),
            );
            return;
        };
        let (named_enum, name) = match &rhs.kind {
            ExprKind::Name(id) => (Some(enum_id), id),
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => (self.type_path(b, object), name),
            _ => {
                self.report(
                    origin,
                    Code::UnknownVariant,
                    rhs.span,
                    "`is` takes a variant name".to_owned(),
                );
                return;
            }
        };
        let def = self.types.enum_def(enum_id);
        match def.variant(&name.name) {
            Some(index) if named_enum == Some(enum_id) => {
                self.res(b, rhs.span, Res::Variant(enum_id, index));
            }
            _ => {
                let shown = def.name.clone();
                self.report(
                    origin,
                    Code::UnknownVariant,
                    rhs.span,
                    format!("`{shown}` has no variant `{}` here", name.name),
                );
            }
        }
    }
}

/// Whether `e` is a method stage of a pipe (`.m(a)`, `.f.g()`): its innermost object is the
/// piped value.
pub(crate) fn stage_receiver(mut e: &Expr) -> bool {
    loop {
        match &e.kind {
            ExprKind::Receiver => return true,
            ExprKind::Member { object, .. }
            | ExprKind::Index { object, .. }
            | ExprKind::Propagate(object) => e = object,
            ExprKind::Call { callee, .. } => e = callee,
            _ => return false,
        }
    }
}

/// The text of a string literal without interpolations (possibly parenthesised).
pub(crate) fn literal_text(e: &Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Paren(inner) => literal_text(inner),
        ExprKind::Lit(ast::Lit::Str(s)) => {
            let mut out = String::new();
            for part in &s.parts {
                match part {
                    ast::StrPart::Text(t) => out.push_str(t),
                    ast::StrPart::Interp { .. } => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// The literal text of the argument that fills a call's first parameter, if it is one.
fn first_literal(args: &[Arg], slots: &[Option<ArgSource>]) -> Option<String> {
    match slots.first() {
        Some(Some(ArgSource::Arg(k))) => literal_text(&args[*k].value),
        _ => None,
    }
}

/// Whether `session.ask`'s questions are a list written out whose every question is a record
/// written out without a `secret` field, or with `secret: false`: only then are the answers
/// known not to be secret.
fn plain_questions(args: &[Arg], slots: &[Option<ArgSource>]) -> bool {
    let Some(Some(ArgSource::Arg(k))) = slots.first() else {
        return false;
    };
    let mut e = &args[*k].value;
    while let ExprKind::Paren(inner) = &e.kind {
        e = inner;
    }
    let ExprKind::List(items) = &e.kind else {
        return false;
    };
    items.iter().all(|item| {
        let ExprKind::Record(lit) = &item.expr.kind else {
            return false;
        };
        !item.spread
            && lit.fields.iter().all(|f| match f {
                ast::FieldInit::Field { name, value } if name.name == "secret" => {
                    matches!(value.kind, ExprKind::Lit(ast::Lit::Bool(false)))
                }
                ast::FieldInit::Shorthand(name) => name.name != "secret",
                ast::FieldInit::Spread(_) => false,
                ast::FieldInit::Field { .. } => true,
            })
    })
}

/// Whether a result of type `t` can hold anything a label would protect (`()` and `Never`
/// cannot).
fn carries_data(t: TypeId) -> bool {
    !matches!(t, TypeId::UNIT | TypeId::NEVER | TypeId::ERROR)
}
