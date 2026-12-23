//! Bodies: the context an expression is checked in (local scopes, the enclosing function or
//! closure, loops, the effect log), statements, and pass 4 over the items.

use std::collections::{HashMap, HashSet};

use ratio_names::{ModuleId, prelude};
use ratio_syntax::Span;
use ratio_syntax::ast::{self};

use crate::check::Checker;
use crate::diag::Code;
use crate::effects::EffectLog;
use crate::pattern::Binder;
use crate::tables::{Key, LocalId, LocalInfo, Origin, PatRes};
use crate::types::{ParamId, TypeId};

mod items;
mod policy;
mod stmts;

pub(crate) use policy::caps_a_loop;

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
    /// The frame being checked, or one that encloses it in the text, writes a `budget` that ends
    /// a loop with no step cap (`C0069`).
    pub(crate) capped: bool,
    /// What is being checked is the body of a `test` block, closures written in it included.
    pub(crate) test: bool,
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
            capped: false,
            test: false,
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
        &self.table_of(b.module).locals[id.0 as usize]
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
