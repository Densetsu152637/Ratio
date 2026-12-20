//! Blocks and statements, with the placeholder (`_`) capture that wraps a statement's holes.

use super::ops::{assign_op, is_closer, is_opener, is_place};
use super::{Parser, point};
use crate::ast::{Block, Expr, ExprKind, Stmt, StmtKind};
use crate::diag::Code;
use crate::token::{BraceKind, Keyword, TokenKind};

impl Parser {
    pub(super) fn block(&mut self) -> Block {
        self.block_with(false)
    }

    /// A block; `binds` allows `pattern <- value` statements directly in it (a `do` block).
    pub(super) fn block_with(&mut self, binds: bool) -> Block {
        let start = self.span();
        if !self.open_brace(BraceKind::Block, "a block") {
            return Block {
                stmts: Vec::new(),
                span: point(start),
            };
        }
        let stmts = self.block_body(binds);
        self.close(&TokenKind::RBrace, "`;`, a line end or `}`");
        Block {
            stmts,
            span: self.finish(start),
        }
    }

    /// Statements up to the `}` (not consumed).
    fn block_body(&mut self, binds: bool) -> Vec<Stmt> {
        let mut stmts = Vec::new();
        loop {
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                break;
            }
            if let Some(stmt) = self.statement(binds) {
                stmts.push(stmt);
            }
            if self.eat_semi() {
                continue;
            }
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                break;
            }
            self.expected("`;`, a line end or `}`");
            self.recover_stmt();
        }
        stmts
    }

    /// Whether the statement ahead is a bind, `pattern <- value`: at nesting depth 0 before
    /// the statement's end there is a `<` immediately followed by `-`, and every token before
    /// it can be part of a pattern (a name, a literal, `.`, `..`, `@`, `|`, `,`, a bracketed
    /// group not directly after a name). Linear in the statement's tokens.
    fn bind_ahead(&self) -> bool {
        let mut depth = 0usize;
        let mut i = 0usize;
        let mut prev_name = false;
        loop {
            let kind = self.nth(i);
            if matches!(kind, TokenKind::Eof) {
                return false;
            }
            if depth == 0 {
                match kind {
                    TokenKind::Semi { .. } | TokenKind::RBrace => return false,
                    TokenKind::Lt => {
                        let adjacent = matches!(self.nth(i + 1), TokenKind::Minus)
                            && self.nth_span(i).end == self.nth_span(i + 1).start;
                        return adjacent && i > 0;
                    }
                    TokenKind::LParen if prev_name => return false,
                    TokenKind::Ident(_)
                    | TokenKind::Contextual(_)
                    | TokenKind::Int(_)
                    | TokenKind::Quantity(_)
                    | TokenKind::Float(_)
                    | TokenKind::Duration(_)
                    | TokenKind::Money(_)
                    | TokenKind::RawString { .. }
                    | TokenKind::Keyword(Keyword::True | Keyword::False | Keyword::None)
                    | TokenKind::Dot
                    | TokenKind::DotDot
                    | TokenKind::At
                    | TokenKind::Pipe
                    | TokenKind::Comma => {}
                    k if is_opener(k) => {}
                    _ => return false,
                }
            }
            prev_name =
                depth == 0 && matches!(kind, TokenKind::Ident(_) | TokenKind::Contextual(_));
            if is_opener(kind) {
                depth += 1;
            } else if is_closer(kind) {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            }
            i += 1;
        }
    }

    fn statement(&mut self, binds: bool) -> Option<Stmt> {
        if self.at(&TokenKind::At) {
            self.error_here(
                Code::MisplacedModifier,
                "attributes apply to items and record-type fields, not to statements",
            );
            while self.at(&TokenKind::At) {
                let _ = self.attribute();
            }
        }
        if self.at_semi() {
            self.expected("a statement");
            return None;
        }
        let start = self.span();
        let before = self.holes.len();
        let kind = self.statement_kind(binds, before);
        Some(Stmt {
            kind,
            span: self.finish(start),
        })
    }

    /// The statement form at the cursor; `before` is the placeholder mark of its start.
    fn statement_kind(&mut self, binds: bool, before: usize) -> StmtKind {
        match self.kind() {
            _ if binds && self.bind_ahead() => self.bind_statement(before),
            TokenKind::Keyword(Keyword::Let) => self.let_statement(before),
            TokenKind::Keyword(Keyword::Var) => self.var_statement(before),
            TokenKind::Keyword(Keyword::Defer) => self.defer_statement(),
            _ => self.expr_statement(before),
        }
    }

    fn bind_statement(&mut self, before: usize) -> StmtKind {
        let pattern = self.pattern();
        if self.at(&TokenKind::Lt) && matches!(self.nth(1), TokenKind::Minus) {
            self.bump();
            self.bump();
        } else {
            self.expected("`<-` after the pattern of a bind");
        }
        let value = self.expr();
        let value = self.capture(before, value);
        StmtKind::Bind { pattern, value }
    }

    fn let_statement(&mut self, before: usize) -> StmtKind {
        self.bump();
        let pattern = self.pattern();
        let ty = self.eat(&TokenKind::Colon).then(|| self.ty());
        self.expect(&TokenKind::Eq, "`=`");
        let value = self.expr();
        let value = self.capture(before, value);
        StmtKind::Let { pattern, ty, value }
    }

    fn var_statement(&mut self, before: usize) -> StmtKind {
        self.bump();
        let name = self.ident("a variable name");
        let ty = self.eat(&TokenKind::Colon).then(|| self.ty());
        self.expect(&TokenKind::Eq, "`=`");
        let value = self.expr();
        let value = self.capture(before, value);
        StmtKind::Var { name, ty, value }
    }

    fn defer_statement(&mut self) -> StmtKind {
        self.bump();
        // A `defer` block is a level of nesting, like an expression.
        if self.enter() {
            let block = self.block();
            self.leave();
            StmtKind::Defer(block)
        } else {
            self.leave();
            StmtKind::Defer(Block {
                stmts: Vec::new(),
                span: point(self.span()),
            })
        }
    }

    fn expr_statement(&mut self, before: usize) -> StmtKind {
        let target = self.expr();
        let Some(op) = assign_op(self.kind()) else {
            return StmtKind::Expr(self.capture(before, target));
        };
        if !is_place(&target) && !matches!(target.kind, ExprKind::Error) {
            self.report(
                Code::NotAPlace,
                "only a name, a field (`x.a`) or an element (`x[i]`) can be assigned",
                target.span,
            );
        }
        self.bump();
        let value_start = self.holes.len();
        let value = self.expr();
        let value = self.capture(value_start, value);
        StmtKind::Assign { target, op, value }
    }

    pub(super) fn error_expr(&self) -> Expr {
        Expr {
            kind: ExprKind::Error,
            span: point(self.span()),
        }
    }

    /// At a position a `_` may not cross (a statement, a closure body, an arm, an argument):
    /// wraps `e` in the implicit closure of the `_` read since `before`, if there is one. A
    /// second `_` there is `P0011`; a bare `_` is `P0012` (it has nothing to be a closure of).
    pub(super) fn capture(&mut self, before: usize, e: Expr) -> Expr {
        if self.holes.len() <= before {
            return e;
        }
        if matches!(e.kind, ExprKind::Placeholder) {
            self.report(
                Code::BarePlaceholder,
                "a bare `_` stands for nothing here: write a closure (`|a| …`)",
                e.span,
            );
            self.holes.truncate(before);
            return e;
        }
        self.wrap_holes(before, e)
    }

    /// Wraps `e` in the implicit closure of the one `_` read since `before`.
    pub(super) fn wrap_holes(&mut self, before: usize, e: Expr) -> Expr {
        // `capture` only calls this with a hole recorded at or after `before`.
        let Some(hole) = self.holes.get(before).copied() else {
            return e;
        };
        if let Some(second) = self.holes.get(before + 1).copied() {
            self.report(
                Code::TwoPlaceholders,
                "a second `_` in one implicit closure: each `_` makes a one-parameter closure, \
                 so write a closure (`|a, b| …`) for two",
                second,
            );
        }
        self.holes.truncate(before);
        let span = e.span;
        Expr {
            kind: ExprKind::Implicit {
                hole,
                body: Box::new(e),
            },
            span,
        }
    }
}
