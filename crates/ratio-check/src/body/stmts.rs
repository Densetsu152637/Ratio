//! Statements and blocks: bindings, assignments, drops and chains.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Stmt, StmtKind};

use crate::check::Checker;
use crate::diag::Code;
use crate::pattern::{Binder, PatCx};
use crate::types::{Ty, TypeId};

use super::{Body, Chain, ChainKind, Warn};

impl Checker<'_> {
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
        let source = self.module(b.module).source.as_bytes();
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
        let mut root = target;
        while let ast::ExprKind::Member { object, .. } | ast::ExprKind::Index { object, .. } =
            &root.kind
        {
            root = object;
        }
        let place = self.expr(b, target, None);
        self.assign_through(b, target);
        if let ast::ExprKind::Name(name) = &root.kind {
            self.assign_root(b, name);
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

    /// An assignment may not go through a `Computed` or a `Quote` on its way to the place.
    fn assign_through(&mut self, b: &Body, target: &ast::Expr) {
        let origin = b.origin();
        // An assignment through a `Computed` would rebuild one nobody evaluated.
        let mut walk = target;
        while let ast::ExprKind::Member { object, .. } | ast::ExprKind::Index { object, .. } =
            &walk.kind
        {
            let held = self
                .table_of(b.module)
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
    }

    /// The root name of an assignment target must be a `var` of this body, not captured.
    fn assign_root(&mut self, b: &Body, name: &ast::Ident) {
        let origin = b.origin();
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
}
