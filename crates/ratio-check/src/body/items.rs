//! Pass 4: the bodies of items, their parameters, constants, prompts and tables.

use std::collections::HashMap;
use std::rc::Rc;

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, ItemKind};

use crate::check::{Checker, FnSig, ItemSig, Lazy, MAX_DEMAND_DEPTH};
use crate::diag::Code;
use crate::effects::EffectLog;
use crate::pattern::Binder;
use crate::tables::{ItemRef, Key, Origin, Res};
use crate::types::{Ty, TypeId};

use super::{Body, Ret, Warn};

impl Checker<'_> {
    pub(crate) fn bodies(&mut self) {
        for module in self.checked_modules() {
            let origin = Origin::Module(module);
            for (index, _) in self.items(origin).iter().enumerate() {
                let r = ItemRef { origin, index };
                self.item_body(module, r);
            }
        }
    }

    fn item_body(&mut self, module: ModuleId, r: ItemRef) {
        let item = self.item(r);
        match &item.kind {
            ItemKind::Const(_) => {
                if !self.logs.contains_key(&r) {
                    self.check_const(r, item.span);
                }
            }
            ItemKind::State(decl) => {
                let mut b = Body::new(module, Ret::Forbidden);
                // A package declares one `state` (chapter 03, "Persistent state").
                if self
                    .package_state_item(module)
                    .is_some_and(|first| first != r)
                {
                    self.report(
                        r.origin,
                        Code::Duplicate,
                        item.span,
                        "the package declares `state` already: a package has one state".to_owned(),
                    );
                }
                let ty = self.state_type(r);
                self.require_schema(&b, ty, decl.ty.span, "the `state` type");
                self.expect(&mut b, &decl.value, ty);
                self.logs.insert(r, b.log);
            }
            ItemKind::Fn(decl) => {
                let Some(sig) = self.fn_sig(r) else {
                    return;
                };
                let mut b = Body::new(module, Ret::Known(sig.ret));
                b.tparams = decl
                    .type_params
                    .iter()
                    .map(|p| p.name.clone())
                    .zip(sig.type_params.iter().copied())
                    .collect();
                self.params(&mut b, &decl.params, &sig);
                b.push_scope();
                self.where_bindings(&mut b, r, decl.where_.as_ref());
                self.expect_block(&mut b, &decl.body, sig.ret);
                b.pop_scope();
                self.logs.insert(r, b.log);
            }
            ItemKind::Harness(decl) => {
                let Some(sig) = self.fn_sig(r) else {
                    return;
                };
                // One body binds the parameters for both: the configuration first, with no
                // `return` and its own effect log, then the defaults and the body.
                let mut b = Body::new(module, Ret::Forbidden);
                self.bind_params(&mut b, &decl.params, &sig);
                // The parameter defaults and the configuration are both evaluated before the
                // frame opens, so both must be effect-free (stage 10): one log for both.
                self.check_defaults(&mut b, &decl.params, &sig);
                if let Some(config) = &decl.config {
                    let want = self.known_type("HarnessConfig");
                    let got = self.record_lit(&mut b, config, Some(want), Code::RecordFields);
                    self.mismatch(&b, config.span, got, want);
                    self.config_rules(&b, config, true);
                }
                self.config_logs.insert(r, std::mem::take(&mut b.log));
                b.fns[0].ret = Ret::Known(sig.ret);
                b.push_scope();
                self.where_bindings(&mut b, r, decl.where_.as_ref());
                self.expect_block(&mut b, &decl.body, sig.ret);
                b.pop_scope();
                self.logs.insert(r, b.log);
            }
            ItemKind::Prompt(_) => {
                self.prompt_type(r, item.span);
            }
            ItemKind::Test(decl) => {
                let mut b = Body::new(module, Ret::Forbidden);
                self.block(&mut b, &decl.body, None);
            }
            ItemKind::Import(_) | ItemKind::Type(_) | ItemKind::Enum(_) => {}
        }
    }

    /// The `let`s of a `where` block, in the scope the body sees, after the
    /// parameters. They are evaluated eagerly, before the body, so they must be effect-free, as
    /// a constant is (`C0016`): an effect written there and a call of a function value are
    /// refused here; a call of a function the call graph finds impure is refused once the call
    /// graph is known (`where_calls`).
    fn where_bindings(&mut self, b: &mut Body, r: ItemRef, where_: Option<&ast::Block>) {
        let Some(block) = where_ else {
            return;
        };
        let outer = std::mem::take(&mut b.log);
        for stmt in &block.stmts {
            self.stmt(b, stmt, None);
        }
        let log = std::mem::replace(&mut b.log, outer);
        for (span, what) in &log.direct {
            self.report(
                b.origin(),
                Code::EffectInConstant,
                *span,
                format!(
                    "{what}, which a `where` binding may not do (it is evaluated before the body)"
                ),
            );
        }
        for span in &log.values {
            self.report(
                b.origin(),
                Code::EffectInConstant,
                *span,
                "calling a function value, which may make effects, in a `where` binding (it is \
                 evaluated before the body)"
                    .to_owned(),
            );
        }
        self.where_calls
            .entry(r)
            .or_default()
            .extend(log.calls.iter().copied());
        let into = &mut b.log;
        into.direct.extend(log.direct);
        into.calls.extend(log.calls);
        into.consts.extend(log.consts);
        into.values.extend(log.values);
        into.state_writes.extend(log.state_writes);
        into.harnesses.extend(log.harnesses);
        into.in_branch.extend(log.in_branch);
        into.in_until.extend(log.in_until);
    }

    pub(crate) fn fn_sig(&self, r: ItemRef) -> Option<Rc<FnSig>> {
        match self.sig(r) {
            ItemSig::Fn(sig) => Some(sig.clone()),
            _ => None,
        }
    }

    /// Binds a declaration's parameters (and checks their defaults).
    fn params(&mut self, b: &mut Body, params: &[ast::Param], sig: &FnSig) {
        self.bind_params(b, params, sig);
        self.check_defaults(b, params, sig);
    }

    fn bind_params(&mut self, b: &mut Body, params: &[ast::Param], sig: &FnSig) {
        for (p, ps) in params.iter().zip(sig.params.iter()) {
            let binder = Binder {
                name: p.name.name.clone(),
                span: p.name.span,
                key: p.name.span,
                ty: ps.ty,
            };
            self.declare(b, &binder, false, Warn::Plain);
        }
    }

    fn check_defaults(&mut self, b: &mut Body, params: &[ast::Param], sig: &FnSig) {
        for (p, ps) in params.iter().zip(sig.params.iter()) {
            if let Some(default) = &p.default {
                self.expect(b, default, ps.ty);
            }
        }
    }

    /// Whether `shapes` cover type `ty`. After one check over the bound (reported), the rest are
    /// skipped: the package is refused already, and each would spend the budget again.
    pub(crate) fn exhaustive(
        &mut self,
        shapes: Vec<crate::exhaust::DPat>,
        ty: TypeId,
    ) -> crate::exhaust::Outcome {
        use crate::exhaust::{Exhaust, Outcome};
        if self.exhaust_refused || self.types.resolve(ty) == TypeId::ERROR {
            return Outcome::Exhaustive;
        }
        let depth = self.max_depth * 4;
        let outcome = Exhaust::new(&mut self.types, depth).check(shapes, ty);
        if outcome == Outcome::TooComplex {
            self.exhaust_refused = true;
        }
        outcome
    }

    /// Checks a body block against its declared result type.
    fn expect_block(&mut self, b: &mut Body, block: &ast::Block, ret: TypeId) {
        let got = self.block(b, block, Some(ret));
        let at = block.stmts.last().map_or(block.span, |s| s.span);
        self.mismatch_at(b, at, got, ret, Some("the result"));
    }

    /// A constant's type: its annotation, or (checked on first use) its value's.
    pub(crate) fn const_type(&mut self, r: ItemRef, at: Span) -> TypeId {
        match self.sig(r) {
            ItemSig::Const(Lazy::Done(t)) => *t,
            ItemSig::Const(Lazy::Todo) => self.check_const(r, at),
            _ => TypeId::ERROR,
        }
    }

    pub(crate) fn check_const(&mut self, r: ItemRef, at: Span) -> TypeId {
        let ItemKind::Const(decl) = &self.item(r).kind else {
            return TypeId::ERROR;
        };
        let Origin::Module(module) = r.origin else {
            return TypeId::ERROR;
        };
        if self.demand_depth >= MAX_DEMAND_DEPTH {
            self.report(
                r.origin,
                Code::TooComplex,
                at,
                format!(
                    "constants depend on each other more than {MAX_DEMAND_DEPTH} deep; \
                     annotate `{}`'s type",
                    decl.name.name
                ),
            );
            self.set_sig(r, ItemSig::Const(Lazy::Done(TypeId::ERROR)));
            self.logs.insert(r, EffectLog::default());
            return TypeId::ERROR;
        }
        self.set_sig(r, ItemSig::Const(Lazy::Busy));
        self.demand_depth += 1;
        let mut b = Body::new(module, Ret::Forbidden);
        let ty = match &decl.ty {
            Some(t) => {
                let t = self.lower_type(r.origin, &[], t);
                self.set_sig(r, ItemSig::Const(Lazy::Done(t)));
                self.expect(&mut b, &decl.value, t);
                t
            }
            None => self.expr(&mut b, &decl.value, None),
        };
        self.demand_depth -= 1;
        self.set_sig(r, ItemSig::Const(Lazy::Done(ty)));
        self.tables[module.0].items[r.index] = Some(ty);
        self.logs.insert(r, b.log);
        ty
    }

    /// A prompt declaration's type, `TrustedPrompt` or `Prompt`, from its body (checked on
    /// first use).
    pub(crate) fn prompt_type(&mut self, r: ItemRef, at: Span) -> TypeId {
        match self.prompt_types.get(&r).copied() {
            Some(Lazy::Done(t)) => return t,
            Some(Lazy::Busy) | None => return TypeId::PROMPT,
            Some(Lazy::Todo) => {}
        }
        let (ItemKind::Prompt(decl), Origin::Module(module)) = (&self.item(r).kind, r.origin)
        else {
            return TypeId::PROMPT;
        };
        let Some(sig) = self.fn_sig(r) else {
            return TypeId::PROMPT;
        };
        if self.demand_depth >= MAX_DEMAND_DEPTH {
            self.report(
                r.origin,
                Code::TooComplex,
                at,
                format!("prompts include each other more than {MAX_DEMAND_DEPTH} deep"),
            );
            self.prompt_types.insert(r, Lazy::Done(TypeId::PROMPT));
            return TypeId::PROMPT;
        }
        self.prompt_types.insert(r, Lazy::Busy);
        self.demand_depth += 1;
        let mut b = Body::new(module, Ret::Forbidden);
        self.params(&mut b, &decl.params, &sig);
        let ty = self.prompt_body(&mut b, &decl.body);
        self.demand_depth -= 1;
        self.prompt_types.insert(r, Lazy::Done(ty));
        let params = sig.params.iter().map(|p| p.ty).collect();
        self.tables[module.0].items[r.index] = Some(self.types.function(params, ty));
        self.logs.insert(r, b.log);
        ty
    }

    /// `C0060`: a Ratio tool named in a configuration's `tools` (R-HL/S1). A frame's `tools`
    /// grants engine tools; a Ratio tool is offered by a `model.chat`'s `tools`, never granted,
    /// and naming it in a frame would make its name an engine grant that wins over the tool.
    fn config_tools(&mut self, b: &Body, config: &ast::RecordLit) {
        let Some(value) = config.fields.iter().find_map(|f| match f {
            ast::FieldInit::Field { name, value } if name.name == "tools" => Some(value),
            _ => None,
        }) else {
            return;
        };
        let mut lists: Vec<&ast::Expr> = vec![value];
        if let ast::ExprKind::Record(r) = &value.kind {
            lists = r
                .fields
                .iter()
                .filter_map(|f| match f {
                    ast::FieldInit::Field { name, value }
                        if matches!(name.name.as_str(), "need" | "want") =>
                    {
                        Some(value)
                    }
                    _ => None,
                })
                .collect();
        }
        for list in lists {
            let ast::ExprKind::List(items) = &list.kind else {
                continue;
            };
            for item in items {
                if item.spread {
                    continue;
                }
                let e = &item.expr;
                let named = match &e.kind {
                    ast::ExprKind::Name(id) if b.local(&id.name).is_none() => {
                        self.tool_item_name(b.origin(), &id.name)
                    }
                    ast::ExprKind::Member { object, name, .. } => self
                        .module_path(b, object.as_ref())
                        .and_then(|m| self.member_item(m, &name.name)?.ok())
                        .and_then(|r| self.tool_ref_name(r)),
                    _ => None,
                };
                if let Some(tool) = named {
                    self.report(
                        b.origin(),
                        Code::ToolDecl,
                        e.span,
                        format!(
                            "`{tool}` is a Ratio tool: a frame's `tools` grants engine tools \
                             only; offer it in a `model.chat`'s or `model.loop`'s `tools`"
                        ),
                    );
                }
            }
        }
    }

    /// The rules of a configuration literal beyond its type (checked after the literal itself):
    /// no spread (`C0047`: the frame's configuration is what is written, and a spread's fields
    /// would be dropped); `system_append` only in a harness's own declared configuration
    /// (`declared`) that writes `context: main`, the configuration of an entry's own frame, and
    /// never beside `system` there (`C0046`).
    pub(crate) fn config_rules(&mut self, b: &Body, config: &ast::RecordLit, declared: bool) {
        self.config_tools(b, config);
        for f in &config.fields {
            if let ast::FieldInit::Spread(x) = f {
                self.report(
                    b.origin(),
                    Code::ConfigSpread,
                    x.span,
                    "a configuration record takes no `..` spread: write each field".to_owned(),
                );
            }
        }
        let written = |name: &str| {
            config.fields.iter().find_map(|f| match f {
                ast::FieldInit::Field { name: n, value } if n.name == name => {
                    Some((n.span, Some(value)))
                }
                ast::FieldInit::Shorthand(n) if n.name == name => Some((n.span, None)),
                _ => None,
            })
        };
        let Some((span, _)) = written("system_append") else {
            return;
        };
        // `context: main` written as the variant itself (resolved, not a local of that name).
        let main = declared
            && written("context")
                .and_then(|(_, v)| v)
                .is_some_and(|v| self.is_context_main(b, v.span));
        let message = if !main {
            "`system_append` is allowed only in a harness's declared configuration that sets \
             `context: main` (an entry's own frame)"
        } else if written("system").is_some() {
            "`system_append` beside `system`: `system` replaces the main conversation's system \
             prompt, `system_append` adds to the engine's own; set one"
        } else {
            return;
        };
        self.report(b.origin(), Code::SystemAppend, span, message.to_owned());
    }

    /// Whether the expression at `span` resolved to the variant `ContextMode.main`.
    fn is_context_main(&mut self, b: &Body, span: Span) -> bool {
        let Some(&Res::Variant(e, i)) = self.tables[b.module.0].res.get(&Key::from(span)) else {
            return false;
        };
        let want = self.known_type("ContextMode");
        let want = self.types.resolve(want);
        self.types.as_enum(want) == Some(e) && self.types.enum_def(e).variant("main") == Some(i)
    }

    /// A shared type of the prelude by name (the checker's own declarations; always there).
    pub(crate) fn known_type(&mut self, name: &str) -> TypeId {
        let Some(&index) = self.std[0].scope.get(name) else {
            return TypeId::ERROR;
        };
        let r = ItemRef {
            origin: Origin::Std(0),
            index,
        };
        let span = self.item(r).span;
        let args = match self.sig(r) {
            ItemSig::Enum(id) if !self.types.enum_def(*id).params.is_empty() => {
                return TypeId::ERROR;
            }
            _ => Vec::new(),
        };
        self.item_type(Origin::Std(0), r, args, span)
    }

    /// Replaces inference variables in the recorded types by their bindings (or by the error
    /// type, where inference failed and was reported).
    pub(crate) fn finish_tables(&mut self) {
        // `finish` reads only the type table, so the tables can be taken whole.
        let mut tables = std::mem::take(&mut self.tables);
        for table in &mut tables {
            for t in table.types.values_mut() {
                *t = self.finish(*t);
            }
            for local in &mut table.locals {
                local.ty = self.finish(local.ty);
            }
            for call in table.calls.values_mut() {
                for t in &mut call.type_args {
                    *t = self.finish(*t);
                }
            }
        }
        self.tables = tables;
    }

    fn finish(&mut self, t: TypeId) -> TypeId {
        let t = self.types.resolve(t);
        if !self.types.has_vars(t) {
            return t;
        }
        let mut leaf = |_: &mut crate::types::Types, ty: &Ty| match ty {
            Ty::Var(_) => Some(TypeId::ERROR),
            _ => None,
        };
        self.types.rebuild(t, &mut leaf, &mut HashMap::new())
    }
}
