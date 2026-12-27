//! Unary, binary and index operators.

use ratio_syntax::Span;
use ratio_syntax::ast::{BinaryOp, Expr, UnaryOp};

use crate::body::{Body, ChainKind};
use crate::check::Checker;
use crate::diag::Code;
use crate::types::{Ty, TypeId};

impl Checker<'_> {
    pub(super) fn unary(&mut self, b: &mut Body, op: UnaryOp, operand: &Expr) -> TypeId {
        match op {
            UnaryOp::Not => {
                self.expect(b, operand, TypeId::BOOL);
                TypeId::BOOL
            }
            UnaryOp::Neg => {
                let t = self.expr(b, operand, None);
                let t = self.types.resolve(t);
                if matches!(
                    self.types.get(t),
                    Ty::Int | Ty::Float | Ty::Duration | Ty::Money | Ty::Error
                ) {
                    t
                } else {
                    let shown = self.types.display(t);
                    self.report(
                        b.origin(),
                        Code::Operator,
                        operand.span,
                        format!("`-` negates a number, not `{shown}`"),
                    );
                    TypeId::ERROR
                }
            }
        }
    }

    /// `l ?? r`: `l` is an option, and the result joins its content with `r`.
    fn coalesce_expr(
        &mut self,
        b: &mut Body,
        (lhs, rhs): (&Expr, &Expr),
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let want = expected.map(|t| self.types.option(t));
        let l = self.expr(b, lhs, want);
        let resolved = self.types.resolve(l);
        let inner = match self.types.get(resolved) {
            Ty::Option(inner) => *inner,
            Ty::Error => TypeId::ERROR,
            _ => {
                let shown = self.types.display(l);
                let hint = if self.chain_kind_of(l) == Some(ChainKind::Result) {
                    "; for a `Result`, write `r.unwrap_or(d)`"
                } else {
                    ""
                };
                self.report(
                    b.origin(),
                    Code::Operator,
                    lhs.span,
                    format!("`??` needs an option on its left, not `{shown}`{hint}"),
                );
                TypeId::ERROR
            }
        };
        let r = self.expr(b, rhs, expected.or(Some(inner)));
        self.join_all(b, &[(inner, lhs.span), (r, rhs.span)], expected, span)
    }

    /// `<`, `<=`, `>` and `>=`: two numbers of one type, or two texts.
    fn order_expr(
        &mut self,
        b: &mut Body,
        op: BinaryOp,
        (lhs, rhs): (&Expr, &Expr),
        span: Span,
    ) -> TypeId {
        let l = self.expr(b, lhs, None);
        let r = self.expr(b, rhs, Some(l));
        let (l, r) = (self.types.resolve(l), self.types.resolve(r));
        let ordered = l == TypeId::ERROR
            || r == TypeId::ERROR
            || (l == r
                && matches!(
                    self.types.get(l),
                    Ty::Int | Ty::Float | Ty::Duration | Ty::Money
                ))
            || (self.types.is_text(l) && self.types.is_text(r));
        if !ordered {
            let (l, r) = (self.types.display(l), self.types.display(r));
            self.report(
                b.origin(),
                Code::Operator,
                span,
                format!(
                    "`{}` orders two numbers of one type or two texts, not `{l}` and `{r}`",
                    op.as_str()
                ),
            );
        }
        TypeId::BOOL
    }

    /// Tests compatibility for a comparison while preserving the harness flow flag.
    fn can_compare(&mut self, left: TypeId, right: TypeId) -> bool {
        let erased_before = std::mem::take(&mut self.types.erased_harness);
        let joined = self.types.join(&mut self.memo, left, right);
        self.types.erased_harness = erased_before;
        joined.is_some()
    }

    /// `l in r`: membership of a list, map, range or text.
    fn membership_expr(&mut self, b: &mut Body, lhs: &Expr, rhs: &Expr) -> TypeId {
        let r = self.expr(b, rhs, None);
        let r = self.types.resolve(r);
        let want = match self.types.get(r).clone() {
            Ty::List(elem) => Some(elem),
            Ty::Map(key, _) => Some(key),
            Ty::Range => Some(TypeId::INT),
            Ty::Str | Ty::UserText | Ty::Brief | Ty::UntrustedStr => Some(TypeId::UNTRUSTED_STR),
            Ty::Error => Some(TypeId::ERROR),
            _ => None,
        };
        if let Some(want) = want {
            let l = self.expr(b, lhs, Some(want));
            if !self.can_compare(l, want) {
                self.mismatch(b, lhs.span, l, want);
            }
        } else {
            self.expr(b, lhs, None);
            let shown = self.types.display(r);
            self.report(
                b.origin(),
                Code::Operator,
                rhs.span,
                format!("`in` tests membership of a list, map, range or text, not `{shown}`"),
            );
        }
        TypeId::BOOL
    }

    pub(super) fn binary(
        &mut self,
        b: &mut Body,
        e: &Expr,
        op: BinaryOp,
        lhs: &Expr,
        rhs: &Expr,
        expected: Option<TypeId>,
    ) -> TypeId {
        match op {
            BinaryOp::Pipe => self.pipe(b, e, lhs, rhs, expected),
            BinaryOp::And | BinaryOp::Or => {
                self.expect(b, lhs, TypeId::BOOL);
                self.expect(b, rhs, TypeId::BOOL);
                TypeId::BOOL
            }
            BinaryOp::Coalesce => self.coalesce_expr(b, (lhs, rhs), expected, e.span),
            BinaryOp::Eq | BinaryOp::Ne => {
                let l = self.expr(b, lhs, None);
                let r = self.expr(b, rhs, Some(l));
                if !self.can_compare(l, r) {
                    let (l, r) = (self.types.display(l), self.types.display(r));
                    self.report(
                        b.origin(),
                        Code::Operator,
                        e.span,
                        format!("`{l}` and `{r}` cannot be compared"),
                    );
                }
                TypeId::BOOL
            }
            BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                self.order_expr(b, op, (lhs, rhs), e.span)
            }
            BinaryOp::In => self.membership_expr(b, lhs, rhs),
            BinaryOp::Is => {
                let l = self.expr(b, lhs, None);
                self.is_test(b, l, rhs);
                TypeId::BOOL
            }
            BinaryOp::Range | BinaryOp::RangeInclusive => {
                self.expect(b, lhs, TypeId::INT);
                self.expect(b, rhs, TypeId::INT);
                TypeId::RANGE
            }
            BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Rem => {
                let l = self.expr(b, lhs, expected);
                let r = self.expr(b, rhs, Some(l));
                self.arith(b, op, l, r, e.span)
            }
        }
    }

    /// The type of an arithmetic operation, or `C0026`.
    pub(crate) fn arith(
        &mut self,
        b: &Body,
        op: BinaryOp,
        l: TypeId,
        r: TypeId,
        span: Span,
    ) -> TypeId {
        let (l, r) = (self.types.resolve(l), self.types.resolve(r));
        if l == TypeId::ERROR || r == TypeId::ERROR {
            return TypeId::ERROR;
        }
        let (tl, tr) = (self.types.get(l).clone(), self.types.get(r).clone());
        let number = |t: &Ty| matches!(t, Ty::Int | Ty::Float);
        let amount = |t: &Ty| matches!(t, Ty::Duration | Ty::Money);
        let result = match op {
            BinaryOp::Add | BinaryOp::Sub if l == r && (number(&tl) || amount(&tl)) => Some(l),
            BinaryOp::Add if self.types.is_text(l) && self.types.is_text(r) => {
                self.join_at(b, span, l, r)
            }
            BinaryOp::Add if matches!((&tl, &tr), (Ty::List(_), Ty::List(_))) => {
                self.join_at(b, span, l, r)
            }
            BinaryOp::Mul | BinaryOp::Div if l == r && number(&tl) => Some(l),
            BinaryOp::Mul | BinaryOp::Div if amount(&tl) && tr == Ty::Int => Some(l),
            BinaryOp::Mul if tl == Ty::Int && amount(&tr) => Some(r),
            BinaryOp::Rem if tl == Ty::Int && tr == Ty::Int => Some(l),
            _ => None,
        };
        result.unwrap_or_else(|| {
            let (l, r) = (self.types.display(l), self.types.display(r));
            self.report(
                b.origin(),
                Code::Operator,
                span,
                format!("`{}` does not apply to `{l}` and `{r}`", op.as_str()),
            );
            TypeId::ERROR
        })
    }

    pub(super) fn index(
        &mut self,
        b: &mut Body,
        object: &Expr,
        index: &Expr,
        span: Span,
    ) -> TypeId {
        let t = self.expr(b, object, None);
        let t = self.types.resolve(t);
        match self.types.get(t).clone() {
            Ty::List(elem) => {
                self.expect(b, index, TypeId::INT);
                elem
            }
            Ty::Map(key, value) => {
                self.expect(b, index, key);
                value
            }
            Ty::Json => {
                let i = self.expr(b, index, None);
                let resolved = self.types.resolve(i);
                if !matches!(self.types.get(resolved), Ty::Int | Ty::Error)
                    && !self.types.is_text(i)
                {
                    self.mismatch(b, index.span, i, TypeId::STR);
                }
                self.types.option(TypeId::JSON)
            }
            Ty::Error => {
                self.expr(b, index, None);
                TypeId::ERROR
            }
            _ => {
                self.expr(b, index, None);
                let shown = self.types.display(t);
                self.report(
                    b.origin(),
                    Code::Operator,
                    span,
                    format!("`[…]` indexes a list, map or `Json`, not `{shown}`"),
                );
                TypeId::ERROR
            }
        }
    }
}
