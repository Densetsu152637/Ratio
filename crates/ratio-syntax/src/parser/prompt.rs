//! Prompt bodies: sections, examples, nested sections and priorities.

use super::{Parser, SECTION_WORDS, point};
use crate::ast::{Arg, Priority, PromptBody, Section, SectionKind};
use crate::diag::Code;
use crate::token::{BraceKind, Contextual, Keyword, TokenKind};

impl Parser {
    pub(super) fn prompt_body(&mut self) -> PromptBody {
        let start = self.span();
        if !self.open_brace(BraceKind::PromptBody, "a prompt body") {
            return PromptBody {
                sections: Vec::new(),
                span: point(start),
            };
        }
        let mut sections = Vec::new();
        loop {
            if self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                break;
            }
            if let Some(section) = self.section() {
                sections.push(section);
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
        self.close(&TokenKind::RBrace, "`}`");
        PromptBody {
            sections,
            span: self.finish(start),
        }
    }

    fn section(&mut self) -> Option<Section> {
        let start = self.span();
        let word = match self.kind() {
            TokenKind::Contextual(c) => Contextual::prompt_section(c.as_str()),
            TokenKind::Ident(name) => Contextual::prompt_section(name),
            _ => None,
        };
        let kind = if let Some(word) = word {
            self.bump();
            match word {
                Contextual::System => SectionKind::System(self.expr()),
                Contextual::Instruct => SectionKind::Instruct(self.expr()),
                Contextual::Task => SectionKind::Task(self.expr()),
                Contextual::Steps => SectionKind::Steps(self.expr()),
                Contextual::Context => SectionKind::Context(self.expr()),
                Contextual::Note => SectionKind::Note(self.expr()),
                Contextual::Include => SectionKind::Include(self.expr()),
                Contextual::Examples => self.examples_section(),
                Contextual::Format => SectionKind::Format(self.ty()),
                Contextual::Data | Contextual::Image => {
                    let value = self.expr();
                    let label = if self.eat_kw(Keyword::As) {
                        Some(self.expr())
                    } else {
                        None
                    };
                    if word == Contextual::Data {
                        SectionKind::Data { value, label }
                    } else {
                        SectionKind::Image { value, label }
                    }
                }
                Contextual::Example => {
                    let input = self.expr();
                    self.expect(&TokenKind::Arrow, "`->` and the example's output");
                    let output = self.expr();
                    SectionKind::Example { input, output }
                }
                Contextual::Meta
                | Contextual::State
                | Contextual::Par
                | Contextual::Race
                | Contextual::Timeout
                | Contextual::Where
                | Contextual::Tool
                | Contextual::Obligation => return None,
            }
        } else if self.at_kw(Keyword::If) || self.at_kw(Keyword::For) {
            self.nested_section()?
        } else {
            self.expected(SECTION_WORDS);
            return None;
        };
        let priority = self.section_priority(&kind);
        Some(Section {
            kind,
            priority,
            span: self.finish(start),
        })
    }

    /// `examples pool, name: value, …`: the arguments after the pool are named.
    fn examples_section(&mut self) -> SectionKind {
        let pool = self.expr();
        let mut args = Vec::new();
        while self.eat(&TokenKind::Comma) {
            if self.examples_positional() {
                continue;
            }
            let name = self.ident("an argument name such as `query`");
            self.expect(&TokenKind::Colon, "`:` and the argument's value");
            let value = self.expr();
            args.push(Arg {
                name: Some(name),
                value,
            });
        }
        SectionKind::Examples { pool, args }
    }

    /// A prompt `if` or `for` section, at the `if` or `for`: a level of nesting, like an
    /// expression.
    fn nested_section(&mut self) -> Option<SectionKind> {
        if !self.enter() {
            self.leave();
            return None;
        }
        let kind = if self.eat_kw(Keyword::If) {
            let cond = self.expr();
            let then = self.prompt_body();
            let else_ = if self.eat_kw(Keyword::Else) {
                Some(self.prompt_body())
            } else {
                None
            };
            SectionKind::If { cond, then, else_ }
        } else {
            self.bump();
            let pattern = self.pattern();
            self.expect(&TokenKind::Keyword(Keyword::In), "`in`");
            let iter = self.expr();
            let body = self.prompt_body();
            SectionKind::For {
                pattern,
                iter,
                body,
            }
        };
        self.leave();
        Some(kind)
    }

    /// The `priority n` clauses after a section. `priority` follows a section that is one line
    /// (not a prompt `if` or `for`): a word that only means this after a complete section, since
    /// an expression never juxtaposes. Every clause past the first, and any after a prompt `if`
    /// or `for`, is `P0014`.
    fn section_priority(&mut self, kind: &SectionKind) -> Option<Priority> {
        let takes_clause = !matches!(kind, SectionKind::If { .. } | SectionKind::For { .. });
        let mut priority = None;
        while let Some(clause) = self.priority_clause() {
            if !takes_clause {
                self.report(
                    Code::MisplacedPriority,
                    "a prompt `if` or `for` takes no `priority`: put it on the sections inside",
                    clause.at,
                );
            } else if priority.is_some() {
                self.report(
                    Code::MisplacedPriority,
                    "a section takes one `priority` clause",
                    clause.at,
                );
            } else {
                priority = Some(clause);
            }
        }
        priority
    }

    fn priority_clause(&mut self) -> Option<Priority> {
        if !matches!(self.kind(), TokenKind::Ident(word) if word == "priority") {
            return None;
        }
        let at = self.span();
        self.bump();
        let value = self.expr();
        Some(Priority { at, value })
    }

    /// After a `,` of an `examples` section: an argument that is not `name: value` is
    /// positional, reported and read past (`examples pool, q`). Every argument after the pool is
    /// named.
    fn examples_positional(&mut self) -> bool {
        if self.at_ident() && matches!(self.nth(1), TokenKind::Colon) {
            return false;
        }
        let value = self.expr();
        self.report(
            Code::UnexpectedToken,
            "the arguments of `examples` after the pool are named (`query: q`, `k: 4`)",
            value.span,
        );
        true
    }
}
