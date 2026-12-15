//! Expressions by precedence: pipes, coalescing, logic, comparison, ranges, arithmetic,
//! unary and postfix forms, and call arguments.

use super::ops::{
    add_op, and_op, as_path, compare_op, in_stage, is_upper_camel, mul_op, or_op, range_op,
    starts_expr,
};
use super::{Parser, join};
use crate::ast::{Arg, BinaryOp, Expr, ExprKind, UnaryOp};
use crate::diag::Code;
use crate::token::{BraceKind, Keyword, TokenKind};

impl Parser {
    pub(super) fn expr(&mut self) -> Expr {
        if !self.enter() {
            self.leave();
            return self.error_expr();
        }
        let expr = match self.kind() {
            TokenKind::Keyword(
                Keyword::Return | Keyword::Break | Keyword::Continue | Keyword::Raise,
            ) => self.jump(),
            _ => self.pipe(),
        };
        self.leave();
        expr
    }

    pub(super) fn jump(&mut self) -> Expr {
        let start = self.span();
        let keyword = match self.kind() {
            TokenKind::Keyword(k) => *k,
            _ => return self.error_expr(),
        };
        self.bump();
        let kind = match keyword {
            Keyword::Continue => ExprKind::Continue,
            Keyword::Raise => ExprKind::Raise(Box::new(self.expr())),
            Keyword::Break | Keyword::Return => {
                let value = if starts_expr(self.kind()) {
                    Some(Box::new(self.expr()))
                } else {
                    None
                };
                if keyword == Keyword::Return {
                    ExprKind::Return(value)
                } else {
                    ExprKind::Break(value)
                }
            }
            _ => ExprKind::Error,
        };
        Expr {
            kind,
            span: self.finish(start),
        }
    }

    pub(super) fn binary(op: BinaryOp, lhs: Expr, rhs: Expr) -> Expr {
        let span = join(lhs.span, rhs.span);
        Expr {
            kind: ExprKind::Binary {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            },
            span,
        }
    }

    /// A left-associative chain: `next { op next }`.
    pub(super) fn left_chain(
        &mut self,
        next: fn(&mut Self) -> Expr,
        op_of: fn(&TokenKind) -> Option<BinaryOp>,
    ) -> Expr {
        let mut lhs = next(self);
        let mut chain = 0;
        while let Some(op) = op_of(self.kind()) {
            chain += 1;
            if !self.enter() {
                break;
            }
            self.bump();
            let rhs = next(self);
            lhs = Self::binary(op, lhs, rhs);
        }
        self.leave_n(chain);
        lhs
    }

    /// `coalesce { "|>" ( postfix | "." MEMBER postfix ) }`: a stage that starts with `.` is a
    /// method stage, its object the piped value. A stage holding a `_` is itself
    /// the implicit closure, applied to the piped value.
    pub(super) fn pipe(&mut self) -> Expr {
        let mut lhs = self.coalesce();
        let mut chain = 0;
        while self.at(&TokenKind::PipeGt) {
            chain += 1;
            if !self.enter() {
                break;
            }
            self.bump();
            let before = self.holes.len();
            let rhs = if self.at(&TokenKind::Dot) {
                let receiver = Expr {
                    kind: ExprKind::Receiver,
                    span: self.span(),
                };
                self.postfix_from(receiver, before)
            } else {
                self.postfix_expr()
            };
            let rhs = self.capture(before, rhs);
            lhs = Self::binary(BinaryOp::Pipe, lhs, rhs);
        }
        self.leave_n(chain);
        lhs
    }

    /// `or [ "??" coalesce ]`, right-associative, read as a loop.
    pub(super) fn coalesce(&mut self) -> Expr {
        let mut operands = vec![self.or_expr()];
        let mut chain = 0;
        while self.at(&TokenKind::QuestionQuestion) {
            chain += 1;
            if !self.enter() {
                break;
            }
            self.bump();
            operands.push(self.or_expr());
        }
        self.leave_n(chain);
        let mut acc = operands.pop().unwrap_or_else(|| self.error_expr());
        while let Some(lhs) = operands.pop() {
            acc = Self::binary(BinaryOp::Coalesce, lhs, acc);
        }
        acc
    }

    pub(super) fn or_expr(&mut self) -> Expr {
        self.left_chain(Self::and_expr, or_op)
    }

    pub(super) fn and_expr(&mut self) -> Expr {
        self.left_chain(Self::not_expr, and_op)
    }

    pub(super) fn not_expr(&mut self) -> Expr {
        let mut nots = Vec::new();
        while self.at_kw(Keyword::Not) {
            nots.push(self.span());
            if !self.enter() {
                break;
            }
            self.bump();
        }
        let mut expr = self.compare();
        let count = nots.len();
        while let Some(start) = nots.pop() {
            let span = join(start, expr.span);
            expr = Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Not,
                    operand: Box::new(expr),
                },
                span,
            };
        }
        self.leave_n(count);
        expr
    }

    /// A non-associative level: `next [ op next ]`; a second operator is `P0005`.
    pub(super) fn non_assoc(
        &mut self,
        next: fn(&mut Self) -> Expr,
        op_of: fn(&TokenKind) -> Option<BinaryOp>,
        what: &str,
    ) -> Expr {
        let mut lhs = next(self);
        let mut chain = 0;
        while let Some(op) = op_of(self.kind()) {
            if chain > 0 {
                self.error_here(Code::NonAssociative, what);
            }
            chain += 1;
            if !self.enter() {
                break;
            }
            self.bump();
            let rhs = next(self);
            lhs = Self::binary(op, lhs, rhs);
        }
        self.leave_n(chain);
        lhs
    }

    pub(super) fn compare(&mut self) -> Expr {
        self.non_assoc(
            Self::range,
            compare_op,
            "comparisons do not chain: write `a < b and b < c`, or add parentheses",
        )
    }

    pub(super) fn range(&mut self) -> Expr {
        self.non_assoc(Self::add, range_op, "ranges do not chain; add parentheses")
    }

    pub(super) fn add(&mut self) -> Expr {
        self.left_chain(Self::mul, add_op)
    }

    pub(super) fn mul(&mut self) -> Expr {
        self.left_chain(Self::unary, mul_op)
    }

    pub(super) fn unary(&mut self) -> Expr {
        let mut minuses = Vec::new();
        while self.at(&TokenKind::Minus) {
            minuses.push(self.span());
            if !self.enter() {
                break;
            }
            self.bump();
        }
        let mut expr = self.postfix_expr();
        let count = minuses.len();
        while let Some(start) = minuses.pop() {
            let span = join(start, expr.span);
            expr = Expr {
                kind: ExprKind::Unary {
                    op: UnaryOp::Neg,
                    operand: Box::new(expr),
                },
                span,
            };
        }
        self.leave_n(count);
        expr
    }

    /// Whether the token after the expression so far continues it as a postfix operation.
    pub(super) fn postfix_follows(&self, expr: &Expr) -> bool {
        match self.kind() {
            TokenKind::ColonColon
            | TokenKind::LParen
            | TokenKind::Dot
            | TokenKind::QuestionDot
            | TokenKind::Question
            | TokenKind::LBracket => true,
            // A call override starts on the line of the call (rule 7).
            TokenKind::Keyword(Keyword::With) => {
                matches!(self.nth(1), TokenKind::LBrace(_))
                    && self.span().line == self.prev.end_line
            }
            // A variant literal: a type name, then a `{` the reader read as a record (rule 1).
            TokenKind::LBrace(BraceKind::Record) => as_path(expr)
                .and_then(|path| path.last().map(|name| is_upper_camel(&name.name)))
                .unwrap_or(false),
            _ => false,
        }
    }

    pub(super) fn postfix_expr(&mut self) -> Expr {
        let before = self.holes.len();
        let expr = self.primary();
        self.postfix_from(expr, before)
    }

    /// The postfix operations after `expr`; `before` is where the `_`s of the chain start.
    pub(super) fn postfix_from(&mut self, mut expr: Expr, before: usize) -> Expr {
        let mut chain = 0;
        while self.postfix_follows(&expr) {
            chain += 1;
            if !self.enter() {
                break;
            }
            expr = self.postfix(expr, before);
        }
        self.leave_n(chain);
        expr
    }

    /// A call whose arguments held a bare `_` (`add(_, 2)`) is the body of its implicit
    /// closure, with everything of the chain before it (`a.f(_)`).
    /// In a method stage (`xs |> .map(_)`) the call is the stage, whose object is the piped
    /// value, so it cannot be the closure: a bare `_` argument there is `P0012`.
    pub(super) fn call_with_holes(&mut self, before: usize, bare: usize, call: Expr) -> Expr {
        if bare == 0 {
            return call;
        }
        if in_stage(&call) {
            let at = self.holes.get(before).copied().unwrap_or(call.span);
            self.report(
                Code::BarePlaceholder,
                "a bare `_` argument in a method stage has no call to make a closure of (the \
                 stage's object is the piped value): write a closure (`|a| …`)",
                at,
            );
            self.holes.truncate(before);
            return call;
        }
        self.wrap_holes(before, call)
    }

    pub(super) fn postfix(&mut self, expr: Expr, before: usize) -> Expr {
        let start = expr.span;
        let kind = match self.kind() {
            TokenKind::Question => {
                self.bump();
                ExprKind::Propagate(Box::new(expr))
            }
            TokenKind::ColonColon => {
                self.bump();
                let type_args = if self.expect(&TokenKind::Lt, "`<` and type arguments") {
                    let args = self.type_list(&TokenKind::Gt, "type arguments");
                    if args.is_empty() {
                        self.report(
                            Code::UnexpectedToken,
                            "type arguments need at least one type",
                            self.prev,
                        );
                    }
                    args
                } else {
                    Vec::new()
                };
                let (args, bare) = if self.at(&TokenKind::LParen) {
                    self.call_args_holes()
                } else {
                    self.expected("`(` and the arguments (`f::<T>(x)`)");
                    (Vec::new(), 0)
                };
                let call = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(expr),
                        type_args,
                        args,
                    },
                    span: self.finish(start),
                };
                return self.call_with_holes(before, bare, call);
            }
            TokenKind::LParen => {
                let (args, bare) = self.call_args_holes();
                let call = Expr {
                    kind: ExprKind::Call {
                        callee: Box::new(expr),
                        type_args: Vec::new(),
                        args,
                    },
                    span: self.finish(start),
                };
                return self.call_with_holes(before, bare, call);
            }
            TokenKind::Dot | TokenKind::QuestionDot => {
                let optional = self.at(&TokenKind::QuestionDot);
                self.bump();
                let name = self.ident("a field or method name");
                ExprKind::Member {
                    object: Box::new(expr),
                    name,
                    optional,
                }
            }
            TokenKind::LBracket => {
                self.bump();
                let index = self.expr();
                self.close(&TokenKind::RBracket, "`]`");
                ExprKind::Index {
                    object: Box::new(expr),
                    index: Box::new(index),
                }
            }
            TokenKind::Keyword(Keyword::With) => {
                self.bump();
                let config = self.record_lit();
                ExprKind::WithOverride {
                    call: Box::new(expr),
                    config,
                }
            }
            TokenKind::LBrace(_) => {
                let path = as_path(&expr).unwrap_or_default();
                let fields = self.record_lit();
                ExprKind::Variant { path, fields }
            }
            _ => return expr,
        };
        Expr {
            kind,
            span: self.finish(start),
        }
    }

    /// An attribute's arguments: there is no call to make a closure of a bare `_`.
    pub(super) fn call_args(&mut self) -> Vec<Arg> {
        let before = self.holes.len();
        let (args, bare) = self.call_args_holes();
        if bare > 0 {
            for arg in &args {
                if matches!(arg.value.kind, ExprKind::Placeholder) {
                    self.report(
                        Code::BarePlaceholder,
                        "a bare `_` stands for nothing here: write a closure (`|a| …`)",
                        arg.value.span,
                    );
                }
            }
            self.holes.truncate(before);
        }
        args
    }

    /// The arguments of a call, and how many of them are a bare `_` (left in `holes` for the
    /// call to take). Every other argument holding a `_` is its own implicit closure.
    pub(super) fn call_args_holes(&mut self) -> (Vec<Arg>, usize) {
        self.bump();
        let mut named_seen = false;
        let mut bare = 0usize;
        let args = self.comma_list(&TokenKind::RParen, true, "argument lists", |p| {
            let before = p.holes.len();
            let named = p.at_ident()
                && matches!(p.nth(1), TokenKind::Colon)
                && !matches!(p.nth(2), TokenKind::Colon);
            if named {
                let name = p.ident("a parameter name");
                p.bump();
                named_seen = true;
                let value = p.expr();
                let value = if matches!(value.kind, ExprKind::Placeholder) {
                    bare += 1;
                    value
                } else {
                    p.capture(before, value)
                };
                return Some(Arg {
                    name: Some(name),
                    value,
                });
            }
            let value = p.expr();
            let value = if matches!(value.kind, ExprKind::Placeholder) {
                bare += 1;
                value
            } else {
                p.capture(before, value)
            };
            if named_seen {
                p.report(
                    Code::PositionalAfterNamed,
                    "positional arguments come before named ones (rule 9 of chapter 02); name \
                     this one or move it before them",
                    value.span,
                );
            }
            Some(Arg { name: None, value })
        });
        self.close(&TokenKind::RParen, "`,` or `)`");
        (args, bare)
    }
}
