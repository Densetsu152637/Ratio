//! Statement layout: the code-mode step, comments and line ends, the inserted semicolons
//! (chapter 02) and the pending heads and patterns that decide what a `{` opens.

use super::scan::{ends_statement, is_ident_start, starts_with_word};
use super::{Attr, Delim, Frame, HINT_CAP, Lexer, Pat, PatEnd, PendKind, Pending, delim_open_char};
use crate::diag::Code;
use crate::token::{BraceKind, Token, TokenKind};

impl Lexer<'_> {
    pub(super) fn add_pending(&mut self, kind: PendKind) {
        let depth = self.stack.len();
        let duplicate = kind == PendKind::Block
            && self
                .pendings
                .last()
                .is_some_and(|p| p.depth == depth && p.kind == PendKind::Block);
        if duplicate || self.pendings.len() >= HINT_CAP {
            return;
        }
        self.pendings.push(Pending { kind, depth });
    }

    /// The head of a `fn`, `harness` or `prompt` (an `item`'s body may take `where`).
    pub(super) fn add_head(&mut self, prompt: bool, item: bool) {
        self.add_pending(PendKind::Head { prompt, item });
    }

    pub(super) fn add_pat(&mut self, end: PatEnd) {
        if self.pats.len() < HINT_CAP {
            let depth = self.stack.len();
            self.pats.push(Pat { end, depth });
        }
    }

    pub(super) fn clear_pats(&mut self, end: PatEnd) {
        let depth = self.stack.len();
        self.pats.retain(|p| p.depth != depth || p.end != end);
    }

    pub(super) fn head_pending_here(&self) -> bool {
        let depth = self.stack.len();
        self.pendings
            .iter()
            .rev()
            .take_while(|p| p.depth == depth)
            .any(|p| matches!(p.kind, PendKind::Head { .. }))
    }

    pub(super) fn in_prompt_body(&self) -> bool {
        matches!(
            self.stack.last(),
            Some(Frame::Delim {
                delim: Delim::Brace(BraceKind::PromptBody),
                ..
            })
        )
    }

    /// Whether the next token starts a statement or item: after a `;`, a `{`, the start of the
    /// file, or a complete attribute (`@turn` then `pub harness …`).
    pub(super) fn at_stmt_start(&self) -> bool {
        self.attr == Some(Attr::Named)
            || matches!(
                self.prev_kind(),
                None | Some(TokenKind::Semi { .. } | TokenKind::LBrace(_))
            )
    }

    /// Reads one token or one piece of trivia. Returns `false` at the end of the source.
    pub(super) fn code_step(&mut self) -> bool {
        let Some(c) = self.peek() else {
            return false;
        };
        match c {
            ' ' | '\t' => {
                self.bump();
            }
            '\n' => self.newline_in_code(1),
            '\r' => {
                if self.peek2() == Some('\n') {
                    self.newline_in_code(2);
                } else {
                    let m = self.mark();
                    self.bump();
                    let span = self.span_from(m);
                    self.report(
                        Code::BareCarriageReturn,
                        "a carriage return must be followed by a line feed",
                        span,
                    );
                }
            }
            '/' if self.rest().starts_with("//") => self.line_comment(),
            '"' => self.open_string(false),
            'r' if self.peek2() == Some('"') => self.open_string(true),
            '0'..='9' | '$' => self.number(),
            c if is_ident_start(c) => self.word(),
            c => self.punct(c),
        }
        true
    }

    pub(super) fn line_comment(&mut self) {
        let m = self.mark();
        // `////…` is a documentation comment too: it starts with `///`.
        let doc = self.rest().starts_with("///");
        while !self.line_break_here() && self.peek().is_some() {
            let at = self.mark();
            if self.bump() == Some('\r') {
                let span = self.span_from(at);
                self.report(
                    Code::BareCarriageReturn,
                    "a carriage return must be followed by a line feed",
                    span,
                );
            }
        }
        if doc {
            let text = self.src.get(m.off + 3..self.pos).unwrap_or("").to_owned();
            self.push_tok(TokenKind::DocComment(text), m);
        }
    }

    /// A line end in code mode: insert a semicolon when the rules say so. `len` is the length
    /// of the line terminator in characters.
    pub(super) fn newline_in_code(&mut self, len: usize) {
        if self.short_open > 0 {
            let m = self.mark();
            for _ in 0..len {
                self.bump();
            }
            let span = self.span_from(m);
            self.report(
                Code::LineBreakInInterpolation,
                "an interpolation in a short string cannot contain a line break",
                span,
            );
            return;
        }
        if self.should_insert() {
            let m = self.mark();
            self.push_tok(TokenKind::Semi { inserted: true }, m);
            self.on_semi();
        }
        for _ in 0..len {
            self.bump();
        }
    }

    pub(super) fn on_semi(&mut self) {
        let depth = self.stack.len();
        self.type_decl = false;
        self.format_section = false;
        while self.angles.last().is_some_and(|d| *d >= depth) {
            self.angles.pop();
        }
        while self.pendings.last().is_some_and(|p| p.depth >= depth) {
            self.pendings.pop();
        }
        while self.pats.last().is_some_and(|p| p.depth >= depth) {
            self.pats.pop();
        }
    }

    /// Conditions 1 and 2 of the insertion rule, then condition 3 by looking ahead.
    pub(super) fn should_insert(&mut self) -> bool {
        let innermost_is_block = matches!(
            self.stack.last(),
            None | Some(Frame::Delim {
                delim: Delim::Brace(BraceKind::Block | BraceKind::PromptBody),
                ..
            })
        );
        if !innermost_is_block || self.head_pending_here() || self.attr.is_some() {
            return false;
        }
        // In a type declaration or a `format` section a closing `>` or a `??` ends the type.
        let closes_type = (self.type_decl || self.format_section)
            && ((self.last_sig.is_some() && self.last_sig == self.closed_angle)
                || matches!(self.prev_kind(), Some(TokenKind::QuestionQuestion)));
        let ends = closes_type || self.prev_kind().is_some_and(ends_statement);
        ends && !self.continuation_follows()
    }

    /// Condition 3: the next non-blank line starts with `.`, `?.`, `|>`, `??`, `and`, `or`,
    /// `else` or `catch`. Comment-only lines count as blank; a doc comment does not.
    pub(super) fn continuation_follows(&mut self) -> bool {
        if let Some((until, answer)) = self.cont_cache
            && self.pos < until
        {
            return answer;
        }
        let rest = self.rest();
        let bytes = rest.as_bytes();
        let mut i = 0;
        loop {
            match bytes.get(i) {
                Some(b' ' | b'\t' | b'\r' | b'\n') => i += 1,
                Some(b'/')
                    if bytes.get(i + 1) == Some(&b'/') && bytes.get(i + 2) != Some(&b'/') =>
                {
                    while bytes.get(i).is_some_and(|c| *c != b'\n') {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        let tail = rest.get(i..).unwrap_or("");
        let after_item_body = self.last_sig.is_some() && self.last_sig == self.closed_item_body;
        let answer = (after_item_body && starts_with_word(tail, "where"))
            || tail.starts_with('.')
            || tail.starts_with("?.")
            || tail.starts_with("??")
            || tail.starts_with("|>")
            || ["and", "or", "else", "catch"]
                .iter()
                .any(|word| starts_with_word(tail, word));
        self.cont_cache = Some((self.pos + i, answer));
        answer
    }

    pub(super) fn finish(&mut self) {
        if self.stack.is_empty() && self.should_insert_at_end() {
            let m = self.mark();
            self.push_tok(TokenKind::Semi { inserted: true }, m);
        }
        while let Some(frame) = self.pop_frame() {
            match frame {
                Frame::Delim { delim, open } => {
                    let span = Self::point_span(open);
                    self.report(
                        Code::UnbalancedDelimiter,
                        format!("`{}` is never closed", delim_open_char(delim)),
                        span,
                    );
                }
                Frame::Interp { open } => {
                    let span = Self::point_span(open);
                    self.report(
                        Code::UnterminatedInterpolation,
                        "the interpolation is not closed before the end of the source",
                        span,
                    );
                    let m = self.mark();
                    self.push_tok(TokenKind::InterpEnd, m);
                }
                Frame::Str(sf) => {
                    let span = Self::point_span(sf.start);
                    self.report(
                        Code::UnterminatedString,
                        "the string is not closed before the end of the source",
                        span,
                    );
                    self.finish_string(sf, None);
                }
            }
        }
        let eof = self.span_from(self.mark());
        self.out.push(Token {
            kind: TokenKind::Eof,
            span: eof,
        });
    }

    /// The end of the source ends the last line.
    pub(super) fn should_insert_at_end(&self) -> bool {
        !self.head_pending_here()
            && self.attr.is_none()
            && self.prev_kind().is_some_and(ends_statement)
    }
}
