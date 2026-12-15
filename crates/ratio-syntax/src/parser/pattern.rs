//! Patterns: alternatives, tuples, records and variants.

use super::ops::is_closer;
use super::{Parser, point};
use crate::ast::{FieldPattern, Ident, ListPattern, Pattern, PatternKind, RecordPattern};
use crate::diag::Code;
use crate::token::{Keyword, TokenKind};

impl Parser {
    pub(super) fn error_pattern(&self) -> Pattern {
        Pattern {
            kind: PatternKind::Error,
            span: point(self.span()),
        }
    }

    pub(super) fn pattern(&mut self) -> Pattern {
        if !self.enter() {
            self.leave();
            return self.error_pattern();
        }
        let first = self.alt_pattern();
        if !self.at(&TokenKind::Pipe) {
            self.leave();
            return first;
        }
        let start = first.span;
        let mut alternatives = vec![first];
        while self.eat(&TokenKind::Pipe) {
            alternatives.push(self.alt_pattern());
        }
        self.leave();
        Pattern {
            kind: PatternKind::Or(alternatives),
            span: self.finish(start),
        }
    }

    pub(super) fn alt_pattern(&mut self) -> Pattern {
        if !self.enter() {
            self.leave();
            return self.error_pattern();
        }
        let start = self.span();
        let kind = match self.kind() {
            TokenKind::Ident(name) if name == "_" => {
                self.bump();
                PatternKind::Wildcard
            }
            TokenKind::Int(_)
            | TokenKind::Quantity(_)
            | TokenKind::Float(_)
            | TokenKind::Duration(_)
            | TokenKind::Money(_)
            | TokenKind::StringStart { .. }
            | TokenKind::RawString { .. }
            | TokenKind::Keyword(Keyword::True | Keyword::False | Keyword::None) => {
                self.literal().map_or(PatternKind::Error, PatternKind::Lit)
            }
            TokenKind::Ident(_) | TokenKind::Contextual(_) => {
                let mut path = self.name_path(None, "a name");
                if path.len() == 1 && self.eat(&TokenKind::At) {
                    let name = path.pop().unwrap_or_else(|| Ident {
                        name: String::new(),
                        span: point(start),
                    });
                    let pattern = Box::new(self.alt_pattern());
                    PatternKind::Bind { name, pattern }
                } else if matches!(self.kind(), TokenKind::LBrace(_)) {
                    let fields = Some(self.record_pattern());
                    PatternKind::Variant { path, fields }
                } else if path.len() == 1 {
                    match path.pop() {
                        Some(name) => PatternKind::Name(name),
                        None => PatternKind::Error,
                    }
                } else {
                    PatternKind::Variant { path, fields: None }
                }
            }
            TokenKind::LParen => self.tuple_pattern(),
            TokenKind::LBracket => {
                self.bump();
                let items = self.comma_list(&TokenKind::RBracket, false, "list patterns", |p| {
                    if p.eat(&TokenKind::DotDot) {
                        let rest = if matches!(p.kind(), TokenKind::Ident(_)) {
                            p.ident_opt()
                        } else {
                            None
                        };
                        Some(ListPattern::Rest(rest))
                    } else {
                        Some(ListPattern::Pattern(p.pattern()))
                    }
                });
                self.close(&TokenKind::RBracket, "`,` or `]`");
                PatternKind::List(items)
            }
            TokenKind::LBrace(_) => PatternKind::Record(self.record_pattern()),
            _ => {
                self.expected("a pattern");
                self.leave();
                return self.error_pattern();
            }
        };
        self.leave();
        Pattern {
            kind,
            span: self.finish(start),
        }
    }

    pub(super) fn tuple_pattern(&mut self) -> PatternKind {
        self.bump();
        let first = self.pattern();
        if !self.at(&TokenKind::Comma) {
            self.expected("`,` (a tuple pattern has a comma; patterns take no parentheses)");
            self.close(&TokenKind::RParen, "`)`");
            return PatternKind::Tuple(vec![first]);
        }
        self.bump();
        let mut items = vec![first];
        if !self.at(&TokenKind::RParen) {
            loop {
                items.push(self.pattern());
                if !self.at(&TokenKind::Comma) {
                    break;
                }
                let comma = self.span();
                self.bump();
                if self.at(&TokenKind::RParen) {
                    self.report(
                        Code::UnexpectedToken,
                        "tuple patterns of two or more take no trailing `,`",
                        comma,
                    );
                    break;
                }
            }
        }
        self.close(&TokenKind::RParen, "`,` or `)`");
        PatternKind::Tuple(items)
    }

    /// `{ a, b: p, .. }`. Any brace kind is accepted: a pattern's `{` is never a block, and the
    /// token reader cannot always tell a closure parameter's pattern from a block.
    pub(super) fn record_pattern(&mut self) -> RecordPattern {
        let start = self.span();
        self.bump();
        let mut fields = Vec::new();
        let mut rest = false;
        loop {
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() || is_closer(self.kind()) {
                break;
            }
            if self.eat(&TokenKind::DotDot) {
                rest = true;
                self.eat(&TokenKind::Comma);
                break;
            }
            if let Some(name) = self.ident_opt() {
                let pattern = if self.eat(&TokenKind::Colon) {
                    Some(self.pattern())
                } else {
                    None
                };
                fields.push(FieldPattern { name, pattern });
                if self.eat(&TokenKind::Comma) {
                    continue;
                }
                if self.at(&TokenKind::RBrace) {
                    break;
                }
                self.expected("`,` or `}`");
            } else {
                self.expected("a field name or `..`");
            }
            self.skip_until(|k| matches!(k, TokenKind::Comma));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.close(&TokenKind::RBrace, "`}`");
        RecordPattern {
            fields,
            rest,
            span: self.finish(start),
        }
    }
}
