//! Types: the type grammar and record type fields.

use super::{Parser, point};
use crate::ast::{FieldType, Type, TypeKind};
use crate::diag::Code;
use crate::token::{BraceKind, Keyword, TokenKind};

impl Parser {
    pub(super) fn ty(&mut self) -> Type {
        let start = self.span();
        if !self.enter() {
            self.leave();
            return Type {
                kind: TypeKind::Error,
                span: point(start),
            };
        }
        let mut ty = self.base_type();
        let mut chain = 0;
        loop {
            let layers = match self.kind() {
                TokenKind::Question => 1,
                TokenKind::QuestionQuestion => 2,
                _ => break,
            };
            let mut entered = true;
            for _ in 0..layers {
                chain += 1;
                entered = self.enter();
                if !entered {
                    break;
                }
            }
            if !entered {
                break;
            }
            self.bump();
            for _ in 0..layers {
                ty = Type {
                    kind: TypeKind::Option(Box::new(ty)),
                    span: self.finish(start),
                };
            }
        }
        self.leave_n(chain);
        self.leave();
        ty
    }

    pub(super) fn type_list(&mut self, close: &TokenKind, what: &str) -> Vec<Type> {
        let types = self.comma_list(close, false, what, |p| Some(p.ty()));
        let closer = close.punctuation().unwrap_or("?");
        self.close(close, &format!("`,` or `{closer}`"));
        types
    }

    fn base_type(&mut self) -> Type {
        let start = self.span();
        let kind = match self.kind() {
            TokenKind::Ident(_) | TokenKind::Contextual(_) => {
                let path = self.name_path(None, "a type");
                let args = if self.eat(&TokenKind::Lt) {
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
                TypeKind::Named { path, args }
            }
            TokenKind::LBracket => {
                self.bump();
                let inner = self.ty();
                self.close(&TokenKind::RBracket, "`]`");
                TypeKind::List(Box::new(inner))
            }
            TokenKind::LBrace(_) => TypeKind::Record(self.record_type_fields()),
            TokenKind::LParen => {
                self.bump();
                TypeKind::Tuple(self.type_list(&TokenKind::RParen, "tuple types"))
            }
            TokenKind::Keyword(keyword @ (Keyword::Fn | Keyword::Harness)) => {
                let harness = *keyword == Keyword::Harness;
                self.bump();
                let params = if self.expect(&TokenKind::LParen, "`(`") {
                    self.type_list(&TokenKind::RParen, "parameter types")
                } else {
                    Vec::new()
                };
                self.expect(&TokenKind::Arrow, "`->` and a result type");
                let ret = Box::new(self.ty());
                if harness {
                    TypeKind::Harness { params, ret }
                } else {
                    TypeKind::Fn { params, ret }
                }
            }
            _ => {
                self.expected("a type");
                TypeKind::Error
            }
        };
        Type {
            kind,
            span: self.finish(start),
        }
    }

    pub(super) fn record_type_fields(&mut self) -> Vec<FieldType> {
        if !self.open_brace(BraceKind::Record, "a record type") {
            return Vec::new();
        }
        let fields = self.comma_list(&TokenKind::RBrace, true, "record types", |p| {
            let start = p.span();
            let mut docs = p.take_docs();
            let mut attrs = Vec::new();
            while p.at(&TokenKind::At) {
                attrs.push(p.attribute());
                docs.extend(p.take_docs());
            }
            let Some(name) = p.ident_opt() else {
                p.field_name_expected("a field name", "Type");
                return None;
            };
            let optional = p.eat(&TokenKind::Question);
            p.expect(&TokenKind::Colon, "`:` and the field's type");
            let ty = p.ty();
            let description = if matches!(p.kind(), TokenKind::StringStart { .. }) {
                Some(p.string_lit())
            } else {
                None
            };
            Some(FieldType {
                docs,
                attrs,
                name,
                optional,
                ty,
                description,
                span: p.finish(start),
            })
        });
        self.close(&TokenKind::RBrace, "`,` or `}`");
        fields
    }
}
