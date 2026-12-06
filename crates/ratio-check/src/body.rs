//! Bodies: the context an expression is checked in (local scopes, the enclosing function or
//! closure, loops, the effect log), statements, and pass 4 over the items.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ratio_names::{ModuleId, prelude};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, ItemKind, Stmt, StmtKind};

use crate::check::{Checker, FnSig, ItemSig, Lazy, MAX_DEMAND_DEPTH};
use crate::diag::Code;
use crate::effects::EffectLog;
use crate::pattern::{Binder, PatCx};
use crate::tables::{ItemRef, Key, LocalId, LocalInfo, Origin, PatRes, Res};
use crate::types::{ParamId, Ty, TypeId};

/// Which warnings declaring a local may draw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Warn {
    /// A `let` or `var`: shadowing an earlier binding or a standard module.
    Let,
    /// Any other binding: shadowing a standard module.
    Plain,
}

/// What `return` does in the innermost function or closure.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Ret {
    /// Not in a function: a constant, a configuration or a test.
    Forbidden,
    /// A declared result type.
    Known(TypeId),
    /// A closure's inferred result: the common type of its `return`s so far.
    Infer(Option<TypeId>),
}

/// A loop being checked: whether it takes `break` values (`loop`) and their common type.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LoopCx {
    pub(crate) value: bool,
    pub(crate) brk: Option<TypeId>,
    /// The type expected of a `loop`, which its `break` values are checked with.
    pub(crate) expected: Option<TypeId>,
}

/// A function or closure being checked.
#[derive(Clone, Debug)]
pub(crate) struct FnCx {
    pub(crate) ret: Ret,
    pub(crate) loops: Vec<LoopCx>,
    /// The functional syntax whose body this closure is ("a comprehension", "a `_` closure",
    /// "the bind at 4:3"): no `return`, `break` or `continue` may leave it, and it may not
    /// assign a `var` declared outside it.
    pub(crate) sugar: Option<String>,
}

impl FnCx {
    pub(crate) fn new(ret: Ret) -> Self {
        FnCx {
            ret,
            loops: Vec::new(),
            sugar: None,
        }
    }

    /// The body of a form of the functional syntax, described by `what`.
    pub(crate) fn sugar(what: String) -> Self {
        FnCx {
            ret: Ret::Infer(None),
            loops: Vec::new(),
            sugar: Some(what),
        }
    }
}

/// Whether the values dropped where something is being checked are a chain's business.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Chain {
    /// Not in a chain block's own statements (outside one, or in a closure written in one).
    Off,
    /// In a chain block before its first bind, whose kind is not known yet: the values dropped
    /// there, checked once the first bind gives the kind.
    Pending(Vec<(TypeId, Span)>),
    /// In a chain of this kind.
    On(ChainKind),
}

/// What a chain block chains: `Result` values or options.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ChainKind {
    Result,
    Option,
}

impl ChainKind {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            ChainKind::Result => "a `Result`",
            ChainKind::Option => "an option",
        }
    }
}

/// The context of one body.
pub(crate) struct Body {
    pub(crate) module: ModuleId,
    pub(crate) tparams: Vec<(String, ParamId)>,
    by_name: HashMap<String, Vec<LocalId>>,
    scopes: Vec<Vec<String>>,
    pub(crate) fns: Vec<FnCx>,
    /// The function level (closure nesting) each local was declared at.
    levels: HashMap<LocalId, usize>,
    pub(crate) log: EffectLog,
    /// How many concurrent branches (and `par_fold` steps) enclose what is being checked.
    pub(crate) branch: u32,
    /// Inside `model.stream`'s callbacks (stage 12): `until` may make no effect (2), and
    /// `on_text` none but `session.stream` and logging (1); the innermost is in force.
    pub(crate) callback: Vec<u8>,
    /// The parameter of each enclosing implicit `_` closure, innermost last.
    pub(crate) holes: Vec<LocalId>,
    /// The type of the piped value of each enclosing method stage (`x |> .m()`).
    pub(crate) stages: Vec<TypeId>,
    /// The kind of each enclosing chain block whose dropped values are checked, innermost last
    /// (`None` inside a closure written in one: its values are its own).
    pub(crate) chains: Vec<Chain>,
    /// How many `do` blocks enclose what is being checked (for the `<-` hint, `C0051`).
    pub(crate) in_do: u32,
    /// The parameter type a closure literal checked next takes when nothing else gives it (a
    /// pipe stage `x |> (|a| …)`, the argument of `f.then(…)`).
    pub(crate) closure_hint: Option<TypeId>,
}

impl Body {
    pub(crate) fn new(module: ModuleId, ret: Ret) -> Self {
        Body {
            module,
            tparams: Vec::new(),
            by_name: HashMap::new(),
            scopes: vec![Vec::new()],
            fns: vec![FnCx::new(ret)],
            levels: HashMap::new(),
            log: EffectLog::default(),
            branch: 0,
            callback: Vec::new(),
            holes: Vec::new(),
            stages: Vec::new(),
            chains: Vec::new(),
            in_do: 0,
            closure_hint: None,
        }
    }

    /// Puts a local bound by an earlier pattern in scope again, at the current level (the
    /// comprehension's element closure takes the bindings its condition's closure made).
    pub(crate) fn reuse(&mut self, name: &str, id: LocalId) {
        self.by_name.entry(name.to_owned()).or_default().push(id);
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(name.to_owned());
        }
        self.levels.insert(id, self.fns.len() - 1);
    }

    /// The functional syntax that the local `id`'s assignment would cross out of, if any: the
    /// outermost form of it between the local's level and the current one.
    pub(crate) fn crossed_sugar(&self, id: LocalId) -> Option<&str> {
        let (declared, now) = self.levels(id);
        self.fns
            .get(declared + 1..=now)?
            .iter()
            .find_map(|f| f.sugar.as_deref())
    }

    pub(crate) fn origin(&self) -> Origin {
        Origin::Module(self.module)
    }

    pub(crate) fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    pub(crate) fn pop_scope(&mut self) {
        for name in self.scopes.pop().unwrap_or_default() {
            if let Some(stack) = self.by_name.get_mut(&name) {
                stack.pop();
                if stack.is_empty() {
                    self.by_name.remove(&name);
                }
            }
        }
    }

    pub(crate) fn local(&self, name: &str) -> Option<LocalId> {
        self.by_name.get(name).and_then(|s| s.last()).copied()
    }

    /// The function level of the local `id` and the current level.
    pub(crate) fn levels(&self, id: LocalId) -> (usize, usize) {
        (
            self.levels.get(&id).copied().unwrap_or(0),
            self.fns.len() - 1,
        )
    }

    pub(crate) fn fn_cx(&mut self) -> &mut FnCx {
        let last = self.fns.len() - 1;
        &mut self.fns[last]
    }
}

impl Checker<'_> {
    /// Declares a local in the innermost scope and records it.
    pub(crate) fn declare(
        &mut self,
        b: &mut Body,
        binder: &Binder,
        mutable: bool,
        warn: Warn,
    ) -> LocalId {
        let origin = b.origin();
        if warn == Warn::Let && b.local(&binder.name).is_some() {
            self.report(
                origin,
                Code::ShadowedBinding,
                binder.span,
                format!("`{}` shadows an earlier binding", binder.name),
            );
        }
        if let Some(prelude::PreludeName::Module(m)) = prelude::lookup(&binder.name) {
            self.report(
                origin,
                Code::ShadowsModule,
                binder.span,
                format!("`{}` shadows the standard module `{m}`", binder.name),
            );
        }
        let table = self.table(b.module);
        let id = LocalId(u32::try_from(table.locals.len()).unwrap_or(u32::MAX));
        table.locals.push(LocalInfo {
            name: binder.name.clone(),
            ty: binder.ty,
            mutable,
            span: binder.span,
        });
        table
            .patterns
            .insert(Key::from(binder.key), PatRes::Bind(id));
        b.by_name.entry(binder.name.clone()).or_default().push(id);
        if let Some(scope) = b.scopes.last_mut() {
            scope.push(binder.name.clone());
        }
        b.levels.insert(id, b.fns.len() - 1);
        id
    }

    /// Declares the names a pattern bound, reporting a name bound twice.
    pub(crate) fn declare_all(&mut self, b: &mut Body, binders: &[Binder], warn: Warn) {
        let mut seen: HashSet<&str> = HashSet::new();
        for binder in binders {
            if !seen.insert(&binder.name) {
                self.report(
                    b.origin(),
                    Code::Duplicate,
                    binder.span,
                    format!("`{}` is bound twice in this pattern", binder.name),
                );
                continue;
            }
            self.declare(b, binder, false, warn);
        }
    }

    pub(crate) fn local_info(&self, b: &Body, id: LocalId) -> &LocalInfo {
        &self.tables[b.module.0].locals[id.0 as usize]
    }

    // ---- statements ----

    /// Checks a block in a new scope; its value is its last statement's when that is an
    /// expression, else `()`.
    pub(crate) fn block(
        &mut self,
        b: &mut Body,
        block: &ast::Block,
        expected: Option<TypeId>,
    ) -> TypeId {
        b.push_scope();
        let mut value = TypeId::UNIT;
        let n = block.stmts.len();
        for (i, stmt) in block.stmts.iter().enumerate() {
            let last = i + 1 == n;
            if b.in_do > 0 {
                self.bind_hint(b, stmt);
            }
            value = self.stmt(b, stmt, if last { expected } else { None });
            if !last && let StmtKind::Expr(e) = &stmt.kind {
                self.dropped(b, value, e.span);
            }
            if !last || !matches!(stmt.kind, StmtKind::Expr(_)) {
                value = TypeId::UNIT;
            }
        }
        b.pop_scope();
        value
    }

    /// `x<-y` as a statement of a block nested in a `do` block: a comparison, where a bind
    /// was likely meant (`C0051`, a warning; binds are read only at the top of a `do` block).
    fn bind_hint(&mut self, b: &Body, stmt: &Stmt) {
        let StmtKind::Expr(ast::Expr {
            kind:
                ast::ExprKind::Binary {
                    op: ast::BinaryOp::Lt,
                    rhs,
                    ..
                },
            ..
        }) = &stmt.kind
        else {
            return;
        };
        if !matches!(
            rhs.kind,
            ast::ExprKind::Unary {
                op: ast::UnaryOp::Neg,
                ..
            }
        ) {
            return;
        }
        let source = self.loaded.modules[b.module.0].source.as_bytes();
        let adjacent = rhs
            .span
            .start
            .checked_sub(1)
            .and_then(|i| source.get(i))
            .is_some_and(|c| *c == b'<');
        if adjacent {
            self.report(
                b.origin(),
                Code::BindNotAtTop,
                stmt.span,
                "`<-` binds only at the top of a `do` block; here this is a comparison of `<` \
                 and `-` (write `x < -y` if that is meant)"
                    .to_owned(),
            );
        }
    }

    /// A value dropped inside a chain block: refused when it is of the chain's kind (`C0050`),
    /// so no `Err` is dropped silently.
    pub(crate) fn dropped(&mut self, b: &mut Body, t: TypeId, span: Span) {
        let kind = match b.chains.last_mut() {
            Some(Chain::On(kind)) => *kind,
            Some(Chain::Pending(drops)) => {
                drops.push((t, span));
                return;
            }
            Some(Chain::Off) | None => return,
        };
        if self.chain_kind_of(t) == Some(kind) {
            self.report(
                b.origin(),
                Code::ChainValueDropped,
                span,
                format!(
                    "{} is dropped here, in a chain block: bind it with `_ <- e`, or ignore it \
                     with `let _ = e`",
                    kind.name()
                ),
            );
        }
    }

    /// Whether `t` is a `Result` or an option.
    pub(crate) fn chain_kind_of(&mut self, t: TypeId) -> Option<ChainKind> {
        let t = self.types.resolve(t);
        match self.types.get(t) {
            Ty::Option(_) => Some(ChainKind::Option),
            Ty::Enum(id, args) if args.len() == 1 && self.types.enum_def(*id).name == "Result" => {
                Some(ChainKind::Result)
            }
            _ => None,
        }
    }

    pub(crate) fn stmt(&mut self, b: &mut Body, stmt: &Stmt, expected: Option<TypeId>) -> TypeId {
        let origin = b.origin();
        match &stmt.kind {
            StmtKind::Let { pattern, ty, value } => {
                let ty = self.bound_value(b, ty.as_ref(), value);
                let mut binders = Vec::new();
                let shape = self.pattern(b, pattern, ty, PatCx::Irrefutable, &mut binders);
                self.irrefutable(b, shape, ty, pattern.span);
                self.declare_all(b, &binders, Warn::Let);
                TypeId::UNIT
            }
            StmtKind::Var { name, ty, value } => {
                let ty = self.bound_value(b, ty.as_ref(), value);
                let binder = Binder {
                    name: name.name.clone(),
                    span: name.span,
                    key: name.span,
                    ty,
                };
                self.declare(b, &binder, true, Warn::Let);
                TypeId::UNIT
            }
            StmtKind::Assign { target, op, value } => {
                self.assign(b, target, *op, value);
                TypeId::UNIT
            }
            StmtKind::Defer(block) => {
                self.block(b, block, None);
                TypeId::UNIT
            }
            StmtKind::Expr(e) => {
                let _ = origin;
                self.expr(b, e, expected)
            }
            StmtKind::Bind { pattern, value } => {
                // Outside a chain's own statements a bind cannot be read (the parser reads
                // binds only directly in a `do` block, which is checked as a chain).
                self.expr(b, value, None);
                self.report(
                    origin,
                    Code::ChainKind,
                    pattern.span,
                    "a bind (`p <- e`) belongs directly in a `do` block".to_owned(),
                );
                TypeId::UNIT
            }
        }
    }

    /// The type a `let` or `var` binds: the annotation (the value checked against it), or the
    /// value's own type.
    fn bound_value(&mut self, b: &mut Body, ty: Option<&ast::Type>, value: &ast::Expr) -> TypeId {
        match ty {
            Some(t) => {
                let t = self.lower_type(b.origin(), &b.tparams.clone(), t);
                self.expect(b, value, t);
                t
            }
            None => self.expr(b, value, None),
        }
    }

    fn assign(&mut self, b: &mut Body, target: &ast::Expr, op: ast::AssignOp, value: &ast::Expr) {
        let origin = b.origin();
        let mut root = target;
        while let ast::ExprKind::Member { object, .. } | ast::ExprKind::Index { object, .. } =
            &root.kind
        {
            root = object;
        }
        let place = self.expr(b, target, None);
        // An assignment through a `Computed` would rebuild one nobody evaluated.
        let mut walk = target;
        while let ast::ExprKind::Member { object, .. } | ast::ExprKind::Index { object, .. } =
            &walk.kind
        {
            let held = self.tables[b.module.0]
                .type_at(object.span)
                .map(|t| self.types.resolve(t));
            if held.is_some_and(|t| matches!(self.types.get(t), crate::types::Ty::Computed(_))) {
                self.report(
                    origin,
                    Code::ComputedUnminted,
                    target.span,
                    "a `Computed` cannot be assigned into: only an evaluator makes one".to_owned(),
                );
                break;
            }
            // Nor through a `Quote`: writing its text or offsets would forge one nobody found.
            if held.is_some_and(|t| matches!(self.types.get(t), crate::types::Ty::Quote)) {
                self.report(
                    origin,
                    Code::QuoteUnchecked,
                    target.span,
                    "a `Quote` cannot be assigned into: only checking a reply against its evidence makes one"
                        .to_owned(),
                );
                break;
            }
            walk = object;
        }
        if let ast::ExprKind::Name(name) = &root.kind {
            match b.local(&name.name) {
                Some(id) if !self.local_info(b, id).mutable => self.report(
                    origin,
                    Code::NotAssignable,
                    name.span,
                    format!("`{}` is not a `var`, so it cannot be assigned", name.name),
                ),
                Some(id) if b.crossed_sugar(id).is_some() => {
                    let what = b.crossed_sugar(id).unwrap_or_default().to_owned();
                    self.report(
                        origin,
                        Code::NotAssignable,
                        name.span,
                        format!(
                            "`{}` is captured by {what}, whose body becomes a closure: it \
                             cannot assign a `var` declared outside it (use `let` or a new name, \
                             or a `for` loop)",
                            name.name
                        ),
                    );
                }
                Some(id) => {
                    let (declared, now) = b.levels(id);
                    if declared < now {
                        self.report(
                            origin,
                            Code::NotAssignable,
                            name.span,
                            format!(
                                "`{}` is captured by this closure, which cannot assign to it",
                                name.name
                            ),
                        );
                    }
                }
                None => self.report(
                    origin,
                    Code::NotAssignable,
                    name.span,
                    format!("`{}` is not a local `var`", name.name),
                ),
            }
        }
        if op == ast::AssignOp::Set {
            self.expect(b, value, place);
            return;
        }
        let right = self.expr(b, value, Some(place));
        let binop = match op {
            ast::AssignOp::Add => ast::BinaryOp::Add,
            ast::AssignOp::Sub => ast::BinaryOp::Sub,
            ast::AssignOp::Mul => ast::BinaryOp::Mul,
            _ => ast::BinaryOp::Div,
        };
        let result = self.arith(b, binop, place, right, value.span);
        self.mismatch(b, value.span, result, place);
    }

    // ---- pass 4: item bodies ----

    pub(crate) fn bodies(&mut self) {
        for m in 0..self.loaded.modules.len() {
            if !self.checked[m] {
                continue;
            }
            let module = ModuleId(m);
            let origin = Origin::Module(module);
            for index in 0..self.items(origin).len() {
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

    /// The rules of a configuration literal beyond its type (checked after the literal itself):
    /// no spread (`C0047`: the frame's configuration is what is written, and a spread's fields
    /// would be dropped); `system_append` only in a harness's own declared configuration
    /// (`declared`) that writes `context: main`, the configuration of an entry's own frame, and
    /// never beside `system` there (`C0046`).
    pub(crate) fn config_rules(&mut self, b: &Body, config: &ast::RecordLit, declared: bool) {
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
        for m in 0..self.tables.len() {
            let mut table = std::mem::take(&mut self.tables[m]);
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
            self.tables[m] = table;
        }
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

/// Whether `e` is a closure literal (possibly parenthesised).
pub(crate) fn is_closure(e: &ast::Expr) -> bool {
    match &e.kind {
        ast::ExprKind::Closure { .. }
        | ast::ExprKind::FnExpr { .. }
        | ast::ExprKind::Implicit { .. } => true,
        ast::ExprKind::Paren(inner) => is_closure(inner),
        _ => false,
    }
}
