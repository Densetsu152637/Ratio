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

use std::rc::Rc;

use ratio_names::prelude::{self, PreludeName};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg, Expr, ExprKind, Ident, ItemKind};

use crate::body::Body;
use crate::builtins::{self};
use crate::check::{Checker, FnKind, FnSig, ModRef, item_name};
use crate::diag::Code;
use crate::tables::{ArgSource, ItemRef, Key, Origin, Res};
use crate::types::{Bound, ParamId, Ty, TypeId};

mod audit;
mod calls;
mod lookup;
mod paths;
mod refined_result;
mod refinement;
mod rules;
mod sig;
mod values;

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

/// Builtins that source code may not name directly.
enum InternalBuiltin {
    Comprehension,
    Refinement,
}

/// What a call's callee is.
enum Callable {
    /// A declaration with a signature.
    Sig(Option<ItemRef>, Rc<FnSig>),
    /// A value of some type.
    Value(TypeId),
}

impl Checker<'_> {
    /// The name a model calls the `tool` item `name` in scope at `origin` by
    /// (`ratio__<package>__<tool>`), when `name` is one; `None` for anything else.
    pub(crate) fn tool_item_name(&self, origin: Origin, name: &str) -> Option<String> {
        let Some(Ok(r)) = self.scope_item(origin, name) else {
            return None;
        };
        self.tool_ref_name(r)
    }

    /// The name a model calls the item `r` by, when it is a `tool` declaration.
    pub(crate) fn tool_ref_name(&self, r: ItemRef) -> Option<String> {
        let ItemKind::Harness(decl) = &self.item(r).kind else {
            return None;
        };
        let Origin::Module(m) = r.origin else {
            return None;
        };
        let module = self.loaded.modules.get(m.0)?;
        decl.tool
            .then(|| module.package.name.tool_name(&decl.name.name))
    }

    /// Whether the Ratio tool `tool` may be named at `span`: only as an element of a list
    /// literal written as a `model.chat`'s or `model.loop`'s `tools`. Anywhere else (a constant,
    /// a `let`, a function's result, a configuration) it is refused (`C0060`), since a set built
    /// there could reach a frame's `tools`, where the name would be an engine grant that wins
    /// over the tool and leaves its name to any engine tool that has it.
    pub(crate) fn tool_offer_here(&mut self, origin: Origin, tool: &str, span: Span) -> bool {
        if self.tool_offers.contains(&span) {
            return true;
        }
        self.report(
            origin,
            Code::ToolDecl,
            span,
            format!(
                "`{tool}` is a Ratio tool, named only in the list written as a `model.chat`'s or \
                 `model.loop`'s `tools`: a frame's `tools` grants engine tools, and a set built \
                 elsewhere could reach one"
            ),
        );
        false
    }

    /// A module of `origin`'s import closure that declares a `tool` named `name` (which `name`
    /// alone does not reach): its path, for the message that refuses the bare name.
    fn imported_tool(&self, origin: Origin, name: &str) -> Option<String> {
        let Origin::Module(m) = origin else {
            return None;
        };
        self.reach(m)
            .into_iter()
            .filter(|&t| t != m.0)
            .find_map(|t| {
                let target = self.loaded.modules.get(t)?;
                target
                .ast
                .items
                .iter()
                .any(|i| matches!(&i.kind, ItemKind::Harness(d) if d.tool && d.name.name == name))
                .then(|| target.describe())
            })
    }

    /// A bare name where a `ToolName` is expected (chapter 02, rule 10): a `tool` item in scope
    /// names that Ratio tool, by the name a model calls it (R-HL/S1); a tool of an imported
    /// module is reached by its path (`lib.find`), so its bare name is refused rather than read
    /// as an engine tool's; any other bare name is an engine tool's.
    fn tool_name_expr(&mut self, b: &mut Body, id: &Ident, span: Span) -> TypeId {
        let origin = b.origin();
        let name = if let Some(n) = self.tool_item_name(origin, &id.name) {
            if !self.tool_offer_here(origin, &n, span) {
                return TypeId::ERROR;
            }
            self.dialect_tool(origin, &n, span);
            n
        } else {
            if let Some(module) = self.imported_tool(origin, &id.name) {
                self.report(
                    origin,
                    Code::ToolDecl,
                    span,
                    format!(
                        "`{0}` is not in scope, but `{module}` declares a tool `{0}`: write its \
                         path (`<module>.{0}`) or import the name; a bare name here would mean \
                         an engine tool",
                        id.name
                    ),
                );
                return TypeId::ERROR;
            }
            self.dialect_tool(origin, &id.name, span);
            id.name.clone()
        };
        self.res(b, span, Res::Tool(name));
        TypeId::TOOL_NAME
    }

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
                return self.tool_name_expr(b, id, span);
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

    /// Reports declarations reserved for compiler-generated calls.
    fn internal_builtin(&mut self, b: &Body, r: ItemRef, span: Span) -> Option<InternalBuiltin> {
        let Origin::Std(s) = r.origin else {
            return None;
        };
        let name = item_name(&self.item(r).kind)?;
        let (builtin, message) = match (self.std[s].name, name.name.as_str()) {
            ("list", "comprehend") => (
                InternalBuiltin::Comprehension,
                "`list.comprehend` is internal (what a comprehension with `if` clauses lowers \
                 to): write `[e for x in xs if c]`",
            ),
            ("model", refinement::HIDDEN_REFINEMENT) => (
                InternalBuiltin::Refinement,
                "`model.generate_refined` is internal: use `model.generate_as` with a named `refine` argument",
            ),
            _ => return None,
        };
        self.report(b.origin(), Code::InternalBuiltin, span, message.to_owned());
        Some(builtin)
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

    /// `C0072`: the testing host's scripting built-ins are named only in `test` blocks, so
    /// package code cannot script its own answers or observe that it is under test.
    pub(crate) fn test_only_use(&mut self, b: &Body, r: ItemRef, span: Span) {
        let Origin::Std(s) = r.origin else {
            return;
        };
        if b.test || self.std[s].name != "eval" {
            return;
        }
        let item = self.item(r);
        let Some(name) = item_name(&item.kind).map(|i| i.name.clone()) else {
            return;
        };
        if matches!(
            name.as_str(),
            "script_model" | "script_tool" | "script_agent" | "agent_calls"
        ) {
            self.report(
                b.origin(),
                Code::TestOnly,
                span,
                format!(
                    "`eval.{name}` is test code only: call it inside a `test` block. A helper \
                     returns the replies or takes the calls as a parameter, and the `test` block \
                     makes this call"
                ),
            );
        }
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
                self.dialect_use(origin, r, span);
                self.res(b, span, Res::Item(r));
                if matches!(r.origin, Origin::Module(_)) {
                    b.log.consts.push((r, span));
                }
                let ty = self.const_type(r, span);
                self.dialect_import(origin, r, ty, span);
                ty
            }
            ItemKind::Fn(_) | ItemKind::Harness(_) | ItemKind::Slot(_) | ItemKind::Prompt(_) => {
                self.fn_value(b, r, expected, span, &name)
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
            ItemKind::Import(_)
            | ItemKind::State(_)
            | ItemKind::Test(_)
            | ItemKind::Protocol(_)
            | ItemKind::Obligation(_) => TypeId::ERROR,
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
                b.log.builtins.push((r, span));
            }
            (FnKind::Harness, _) => {
                b.log
                    .direct
                    .push((span, format!("{how} the harness `{name}` makes effects")));
                b.log.harnesses.push(r);
                b.log.harness_sites.push((r, span));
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

    /// The value a function, harness or prompt denotes when named, instantiated by the expected
    /// type.
    fn fn_value(
        &mut self,
        b: &mut Body,
        r: ItemRef,
        expected: Option<TypeId>,
        span: Span,
        name: &str,
    ) -> TypeId {
        let origin = b.origin();
        let Some(sig) = self.fn_sig(r) else {
            return TypeId::ERROR;
        };
        if self.internal_builtin(b, r, span).is_some() {
            return TypeId::ERROR;
        }
        self.dialect_use(origin, r, span);
        if let Origin::Std(s) = r.origin
            && (self.std[s].name, name) == ("model", "generate_watched")
        {
            self.report(
                origin,
                Code::LoopNudge,
                span,
                "`model.generate_watched` must be called directly, not used as a value: its \
                 `nudge` is read where it is written"
                    .to_owned(),
            );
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
                    builtins::builtin_name(name)
                ),
            );
            return TypeId::ERROR;
        }
        self.test_only_use(b, r, span);
        self.res(b, span, Res::Item(r));
        self.dialect_import(origin, r, sig.ret, span);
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
            self.close_vars(b, &pairs, name, span, true);
            return TypeId::ERROR;
        }
        self.close_vars(b, &pairs, name, span, false);
        self.value_form_rules(b, r, &sig, &pairs, name, span);
        self.types.resolve(ty)
    }

    /// The value-form rules of a generic declaration named at the types `pairs` fixed.
    fn value_form_rules(
        &mut self,
        b: &mut Body,
        r: ItemRef,
        sig: &FnSig,
        pairs: &[(ParamId, TypeId)],
        name: &str,
        span: Span,
    ) {
        // The value-form rules: `@schema(T)` holds at the type it is named with, and a
        // generic declaration named at a type holding a secret is checked against what
        // it may do once its summary is known.
        for (p, t) in pairs {
            let pname = self.types.param_def(*p).name.clone();
            if sig.traits.schema.contains(&pname) {
                self.require_schema(b, *t, span, &format!("`{name}`'s type argument `{pname}`"));
            }
        }
        if let Origin::Std(s) = r.origin {
            let named: Vec<(String, TypeId)> = pairs
                .iter()
                .map(|(p, t)| (self.types.param_def(*p).name.clone(), *t))
                .collect();
            let module = self.std[s].name;
            // A built-in named as a value writes no arguments to read, so it stays refused.
            self.quote_call_rules(b, module, name, &named, true, span);
            self.verified_call_rules(b, module, name, &named, span);
            self.computed_call_rules(b, module, name, &named, span);
        }
        if matches!(r.origin, Origin::Module(_)) {
            let targs = pairs.iter().map(|(_, t)| *t).collect();
            self.records.value_uses.push((b.module, span, r, targs));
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
            if matches!(self.types.get(resolved), Ty::Var(_)) {
                if !quiet {
                    self.report(
                        b.origin(),
                        Code::CannotInfer,
                        span,
                        format!(
                            "the type parameter `{pname}` of `{callee}` cannot be inferred; give \
                             it with a turbofish (`{callee}::<…>`)"
                        ),
                    );
                }
                self.types.bind_var(v, TypeId::ERROR);
                continue;
            }
            let at = BoundSite {
                b,
                callee,
                pname: &pname,
                span,
            };
            match self.types.param_def(*param).bound {
                Bound::None => {}
                Bound::Text => {
                    let text = self.text_binding(&at, resolved);
                    self.types.bind_var(v, text);
                }
                Bound::Prompt => {
                    let prompt = self.prompt_binding(&at, resolved);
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

    /// The type a `Text`-bounded parameter closes to: `Str` or `Untrusted<Str>`, else an error.
    fn text_binding(&mut self, at: &BoundSite<'_>, resolved: TypeId) -> TypeId {
        if self.types.subtype(&mut self.memo, resolved, TypeId::STR) {
            TypeId::STR
        } else if self
            .types
            .subtype(&mut self.memo, resolved, TypeId::UNTRUSTED_STR)
        {
            TypeId::UNTRUSTED_STR
        } else {
            let shown = self.types.display(resolved);
            self.report(
                at.b.origin(),
                Code::Mismatch,
                at.span,
                format!(
                    "`{}` takes text for `{}`, not `{shown}`",
                    at.callee, at.pname
                ),
            );
            TypeId::ERROR
        }
    }

    /// The type a `Prompt`-bounded parameter closes to: a trusted prompt or a prompt, else an
    /// error.
    fn prompt_binding(&mut self, at: &BoundSite<'_>, resolved: TypeId) -> TypeId {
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
                at.b.origin(),
                Code::Mismatch,
                at.span,
                format!(
                    "`{}` takes a prompt for `{}`, not `{shown}`",
                    at.callee, at.pname
                ),
            );
            TypeId::ERROR
        }
    }
}

/// Where a type parameter's bound is checked: the body, the callee, the parameter's name and
/// the position.
struct BoundSite<'a> {
    b: &'a Body,
    callee: &'a str,
    pname: &'a str,
    span: Span,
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
