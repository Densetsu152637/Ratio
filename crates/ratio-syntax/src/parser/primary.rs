//! Primary expressions: literals, strings with interpolation, lists, tuples, records, the
//! control forms (`if`, `match`, `for`, `try`, `with`, `par`) and closures.

use super::{Parser, describe, point};
use crate::ast::{
    Arm, Catch, ClosureParam, CompClause, CompClauseKind, Condition, Else, Expr, ExprKind,
    FieldInit, ListItem, Lit, RecordLit, StrPart, StringLit,
};
use crate::diag::Code;
use crate::token::{BraceKind, Contextual, Keyword, TokenKind};

impl Parser {
    pub(super) fn primary(&mut self) -> Expr {
        let start = self.span();
        let kind = match self.kind() {
            TokenKind::Int(_)
            | TokenKind::Quantity(_)
            | TokenKind::Float(_)
            | TokenKind::Duration(_)
            | TokenKind::Money(_)
            | TokenKind::StringStart { .. }
            | TokenKind::RawString { .. }
            | TokenKind::Keyword(Keyword::True | Keyword::False | Keyword::None) => {
                self.literal().map_or(ExprKind::Error, ExprKind::Lit)
            }
            TokenKind::Contextual(Contextual::Par | Contextual::Race)
                if matches!(self.nth(1), TokenKind::LBrace(_)) =>
            {
                self.par_or_race()
            }
            TokenKind::Ident(name) if name == "_" => {
                self.bump();
                self.holes.push(start);
                ExprKind::Placeholder
            }
            TokenKind::Ident(_) | TokenKind::Contextual(_) => ExprKind::Name(self.ident("a name")),
            TokenKind::LParen => self.paren_or_tuple(),
            TokenKind::LBracket => self.list_or_comprehension(),
            TokenKind::LBrace(BraceKind::Record) => ExprKind::Record(self.record_lit()),
            TokenKind::LBrace(_) => ExprKind::Block(self.block()),
            TokenKind::Keyword(Keyword::If) => return self.if_expr(),
            TokenKind::Keyword(Keyword::Match) => self.match_expr(),
            TokenKind::Keyword(Keyword::For) => self.for_loop(),
            TokenKind::Keyword(Keyword::While) => self.while_loop(),
            TokenKind::Keyword(Keyword::Loop) => self.bump_then(|p| ExprKind::Loop(p.block())),
            TokenKind::Keyword(Keyword::Repeat) => self.repeat_loop(),
            TokenKind::Keyword(Keyword::Try) => self.try_expr(),
            TokenKind::Keyword(Keyword::With) => self.with_expr(),
            TokenKind::Keyword(Keyword::Do) => self.bump_then(|p| ExprKind::Do(p.block_with(true))),
            TokenKind::Keyword(Keyword::Fn) => self.fn_expr(),
            TokenKind::Keyword(Keyword::Prompt) => {
                self.bump_then(|p| ExprKind::Prompt(p.prompt_body()))
            }
            TokenKind::Pipe | TokenKind::PipePipe => self.closure(),
            TokenKind::Keyword(
                Keyword::Return | Keyword::Break | Keyword::Continue | Keyword::Raise,
            ) => return self.jump_as_operand(),
            // `{ test }`: a lone reserved word where a shorthand field would stand.
            TokenKind::Keyword(k) if matches!(self.nth(1), TokenKind::RBrace) => {
                let word = k.as_str();
                self.error_here(
                    Code::UnexpectedToken,
                    format!(
                        "expected an expression, found `{word}`; a reserved word has no field \
                         shorthand, write `{word}: value`"
                    ),
                );
                return self.error_expr();
            }
            _ => {
                self.expected("an expression");
                return self.error_expr();
            }
        };
        Expr {
            kind,
            span: self.finish(start),
        }
    }

    /// Consumes the keyword at the cursor, then reads what follows it with `then`.
    fn bump_then(&mut self, then: impl FnOnce(&mut Self) -> ExprKind) -> ExprKind {
        self.bump();
        then(self)
    }

    /// `par { … }` or `race { … }`, at the keyword.
    fn par_or_race(&mut self) -> ExprKind {
        let race = matches!(self.kind(), TokenKind::Contextual(Contextual::Race));
        self.bump();
        let branches = self.branches(if race { "`race`" } else { "`par`" });
        if race {
            ExprKind::Race(branches)
        } else {
            ExprKind::Par(branches)
        }
    }

    /// `for p in xs { … }`, at the keyword.
    fn for_loop(&mut self) -> ExprKind {
        self.bump();
        let pattern = self.pattern();
        self.expect(&TokenKind::Keyword(Keyword::In), "`in`");
        let iter = Box::new(self.expr());
        let body = self.block();
        ExprKind::For {
            pattern,
            iter,
            body,
        }
    }

    /// `while c { … }`, at the keyword.
    fn while_loop(&mut self) -> ExprKind {
        self.bump();
        let cond = Box::new(self.condition());
        let body = self.block();
        ExprKind::While { cond, body }
    }

    /// `repeat n { … }`, at the keyword.
    fn repeat_loop(&mut self) -> ExprKind {
        self.bump();
        let count = Box::new(self.expr());
        let body = self.block();
        ExprKind::Repeat { count, body }
    }

    /// `fn(params) -> T { … }` as an expression, at the keyword.
    fn fn_expr(&mut self) -> ExprKind {
        self.bump();
        let params = self.params();
        let ret = self.ret_type();
        let body = self.block();
        ExprKind::FnExpr { params, ret, body }
    }

    /// A jump keyword where an operand is expected: reported, then parsed as the jump.
    fn jump_as_operand(&mut self) -> Expr {
        let word = describe(self.kind());
        self.error_here(
            Code::UnexpectedToken,
            format!(
                "{word} starts a statement, an argument, an element, an arm or a closure \
                 body, not an operand; put it in parentheses"
            ),
        );
        self.jump()
    }

    /// `[a, b]`, or a comprehension `[e for p in xs if c …]`: a `for` after the
    /// first element, which no other list allows.
    fn list_or_comprehension(&mut self) -> ExprKind {
        self.bump();
        let mut items = Vec::new();
        if !self.at(&TokenKind::RBracket) && !self.at(&TokenKind::DotDot) && !self.at_hard_stop() {
            let before = self.holes.len();
            let first = self.expr();
            if self.at_kw(Keyword::For) {
                let element = self.capture(before, first);
                return self.comprehension(element);
            }
            items.push(ListItem {
                spread: false,
                expr: first,
            });
            if !self.eat(&TokenKind::Comma) {
                self.close(&TokenKind::RBracket, "`,` or `]`");
                return ExprKind::List(items);
            }
        }
        items.extend(self.comma_list(&TokenKind::RBracket, true, "lists", |p| {
            let spread = p.eat(&TokenKind::DotDot);
            Some(ListItem {
                spread,
                expr: p.expr(),
            })
        }));
        self.close(&TokenKind::RBracket, "`,` or `]`");
        ExprKind::List(items)
    }

    /// The clauses of a comprehension, from its first `for` to the `]`. The element and every
    /// clause but the first source are closure bodies, so a `_` does not cross them.
    fn comprehension(&mut self, element: Expr) -> ExprKind {
        let mut clauses = Vec::new();
        loop {
            let start = self.span();
            let before = self.holes.len();
            let kind = if self.eat_kw(Keyword::For) {
                let pattern = self.pattern();
                self.expect(&TokenKind::Keyword(Keyword::In), "`in`");
                let iter = self.expr();
                let iter = if clauses.is_empty() {
                    iter
                } else {
                    self.capture(before, iter)
                };
                CompClauseKind::For { pattern, iter }
            } else if self.eat_kw(Keyword::If) {
                let cond = self.expr();
                CompClauseKind::If(self.capture(before, cond))
            } else {
                break;
            };
            clauses.push(CompClause {
                kind,
                span: self.finish(start),
            });
        }
        self.close(&TokenKind::RBracket, "`for`, `if` or `]`");
        ExprKind::Comprehension {
            element: Box::new(element),
            clauses,
        }
    }

    pub(super) fn literal(&mut self) -> Option<Lit> {
        let lit = match self.kind() {
            TokenKind::Int(v) => Lit::Int(*v),
            TokenKind::Quantity(v) => Lit::Quantity(*v),
            TokenKind::Float(v) => Lit::Float(*v),
            TokenKind::Duration(v) => Lit::Duration(*v),
            TokenKind::Money(v) => Lit::Money(*v),
            TokenKind::Keyword(Keyword::True) => Lit::Bool(true),
            TokenKind::Keyword(Keyword::False) => Lit::Bool(false),
            TokenKind::Keyword(Keyword::None) => Lit::None,
            TokenKind::StringStart { .. } | TokenKind::RawString { .. } => {
                return Some(Lit::Str(self.string_lit()));
            }
            _ => return None,
        };
        self.bump();
        Some(lit)
    }

    pub(super) fn string_lit(&mut self) -> StringLit {
        let start = self.span();
        match self.kind() {
            TokenKind::RawString { text, long } => {
                let (text, long) = (text.clone(), *long);
                self.bump();
                let parts = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![StrPart::Text(text)]
                };
                StringLit {
                    long,
                    raw: true,
                    parts,
                    span: self.finish(start),
                }
            }
            TokenKind::StringStart { long } => {
                let long = *long;
                self.bump();
                let mut parts = Vec::new();
                loop {
                    match self.kind() {
                        TokenKind::StringText(text) => {
                            if !text.is_empty() {
                                let text = text.clone();
                                if let Some(StrPart::Text(previous)) = parts.last_mut() {
                                    previous.push_str(&text);
                                } else {
                                    parts.push(StrPart::Text(text));
                                }
                            }
                            self.bump();
                        }
                        TokenKind::InterpStart => parts.push(self.interpolation()),
                        TokenKind::StringEnd => {
                            self.bump();
                            break;
                        }
                        _ => break,
                    }
                }
                StringLit {
                    long,
                    raw: false,
                    parts,
                    span: self.finish(start),
                }
            }
            _ => {
                self.expected("a string");
                StringLit {
                    long: false,
                    raw: false,
                    parts: Vec::new(),
                    span: point(start),
                }
            }
        }
    }

    fn interpolation(&mut self) -> StrPart {
        let start = self.span();
        self.bump();
        let expr = self.expr();
        let spec = if let TokenKind::FormatSpec(spec) = self.kind() {
            let spec = spec.clone();
            self.bump();
            Some(spec)
        } else {
            None
        };
        if !self.at(&TokenKind::InterpEnd) {
            self.expected("`}` ending the interpolation");
            self.skip_until(|k| matches!(k, TokenKind::InterpEnd));
        }
        self.eat(&TokenKind::InterpEnd);
        StrPart::Interp {
            expr,
            spec,
            span: self.finish(start),
        }
    }

    fn paren_or_tuple(&mut self) -> ExprKind {
        self.bump();
        if self.at(&TokenKind::RParen) {
            self.error_here(
                Code::UnexpectedToken,
                "`()` is not an expression; a tuple needs a `,`, as in `(x,)`",
            );
            self.bump();
            return ExprKind::Error;
        }
        let first = self.expr();
        if !self.eat(&TokenKind::Comma) {
            self.close(&TokenKind::RParen, "`,` or `)`");
            return ExprKind::Paren(Box::new(first));
        }
        let mut items = vec![first];
        if !self.at(&TokenKind::RParen) {
            loop {
                items.push(self.expr());
                if !self.at(&TokenKind::Comma) {
                    break;
                }
                let comma = self.span();
                self.bump();
                if self.at(&TokenKind::RParen) {
                    self.report(
                        Code::UnexpectedToken,
                        "tuples of two or more take no trailing `,`",
                        comma,
                    );
                    break;
                }
            }
        }
        self.close(&TokenKind::RParen, "`,` or `)`");
        ExprKind::Tuple(items)
    }

    pub(super) fn record_lit(&mut self) -> RecordLit {
        let start = self.span();
        if !self.open_brace(BraceKind::Record, "a record") {
            return RecordLit {
                fields: Vec::new(),
                span: point(start),
            };
        }
        let fields = self.comma_list(&TokenKind::RBrace, true, "records", |p| {
            if p.eat(&TokenKind::DotDot) {
                return Some(FieldInit::Spread(p.expr()));
            }
            let Some(name) = p.ident_opt() else {
                p.field_name_expected("a field (`name: value`, `name` or `..base`)", "value");
                return None;
            };
            if p.eat(&TokenKind::Colon) {
                Some(FieldInit::Field {
                    name,
                    value: p.expr(),
                })
            } else {
                Some(FieldInit::Shorthand(name))
            }
        });
        self.close(&TokenKind::RBrace, "`,` or `}`");
        RecordLit {
            fields,
            span: self.finish(start),
        }
    }

    fn condition(&mut self) -> Condition {
        if self.eat_kw(Keyword::Let) {
            let pattern = self.pattern();
            self.expect(&TokenKind::Eq, "`=`");
            let value = self.expr();
            Condition::Let { pattern, value }
        } else {
            Condition::Expr(self.expr())
        }
    }

    fn if_expr(&mut self) -> Expr {
        let start = self.span();
        self.bump();
        let cond = Box::new(self.condition());
        let then = self.block();
        let else_ = if self.eat_kw(Keyword::Else) {
            if self.at_kw(Keyword::If) {
                let nested = if self.enter() {
                    self.if_expr()
                } else {
                    self.error_expr()
                };
                self.leave();
                Some(Box::new(Else::If(nested)))
            } else {
                Some(Box::new(Else::Block(self.block())))
            }
        } else {
            None
        };
        Expr {
            kind: ExprKind::If { cond, then, else_ },
            span: self.finish(start),
        }
    }

    fn arms(&mut self, what: &str) -> Vec<Arm> {
        if !self.open_brace(BraceKind::MatchBody, what) {
            return Vec::new();
        }
        let arms = self.comma_list(&TokenKind::RBrace, true, "arm lists", |p| {
            let start = p.span();
            let pattern = p.pattern();
            let guard = if p.eat_kw(Keyword::If) {
                let before = p.holes.len();
                let guard = p.expr();
                Some(p.capture(before, guard))
            } else {
                None
            };
            p.expect(&TokenKind::FatArrow, "`=>`");
            let before = p.holes.len();
            let body = p.expr();
            let body = p.capture(before, body);
            Some(Arm {
                pattern,
                guard,
                body,
                span: p.finish(start),
            })
        });
        if arms.is_empty() {
            self.expected("an arm (`pattern => value`)");
        }
        self.close(&TokenKind::RBrace, "`,` or `}`");
        arms
    }

    fn match_expr(&mut self) -> ExprKind {
        self.bump();
        let scrutinee = Box::new(self.expr());
        let arms = self.arms("the arms of a `match`");
        ExprKind::Match { scrutinee, arms }
    }

    fn try_expr(&mut self) -> ExprKind {
        self.bump();
        let body = self.block();
        let catch = if self.eat_kw(Keyword::Catch) {
            if self.at_ident() {
                let name = self.ident("a name");
                let body = self.block();
                Catch::Bind { name, body }
            } else {
                Catch::Arms(self.arms("the arms of a `catch`"))
            }
        } else {
            self.expected("`catch`");
            Catch::Arms(Vec::new())
        };
        ExprKind::Try { body, catch }
    }

    fn with_expr(&mut self) -> ExprKind {
        self.bump();
        let timeout = match self.kind() {
            TokenKind::Contextual(Contextual::Timeout) => true,
            TokenKind::Ident(name) => name == "timeout",
            _ => false,
        };
        if timeout {
            self.bump();
            let duration = Box::new(self.expr());
            let body = self.block();
            let else_ = if self.eat_kw(Keyword::Else) {
                Some(self.block())
            } else {
                None
            };
            ExprKind::WithTimeout {
                duration,
                body,
                else_,
            }
        } else {
            let config = self.record_lit();
            let body = self.block();
            ExprKind::With { config, body }
        }
    }

    /// The `{ e; e }` of `par` and `race`.
    fn branches(&mut self, what: &str) -> Vec<Expr> {
        let mut branches = Vec::new();
        if !self.open_brace(BraceKind::Block, &format!("the branches of {what}")) {
            return branches;
        }
        loop {
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                break;
            }
            if self.at_semi() {
                self.expected("an expression");
                self.recover_stmt();
                continue;
            }
            let before = self.holes.len();
            let branch = self.expr();
            branches.push(self.capture(before, branch));
            if self.eat_semi() {
                continue;
            }
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                break;
            }
            self.expected("`;`, a line end or `}`");
            self.recover_stmt();
        }
        if branches.is_empty() {
            self.expected("a branch");
        }
        self.close(&TokenKind::RBrace, "`}`");
        branches
    }

    fn closure(&mut self) -> ExprKind {
        let params = if self.eat(&TokenKind::PipePipe) {
            Vec::new()
        } else {
            self.bump();
            let params = self.comma_list(&TokenKind::Pipe, false, "closure parameters", |p| {
                let pattern = p.alt_pattern();
                let ty = if p.eat(&TokenKind::Colon) {
                    Some(p.ty())
                } else {
                    None
                };
                Some(ClosureParam { pattern, ty })
            });
            self.close(&TokenKind::Pipe, "`,` or `|`");
            params
        };
        let before = self.holes.len();
        let body = self.expr();
        let body = Box::new(self.capture(before, body));
        ExprKind::Closure { params, body }
    }
}
