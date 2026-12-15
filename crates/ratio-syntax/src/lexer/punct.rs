//! Punctuation, operators and closing delimiters: the frame stack's pushes and pops, and the
//! recovery from a delimiter that does not match.

use super::scan::{ends_statement, operator};
use super::{
    CLOSE_SEARCH_DEPTH, Delim, Frame, HINT_CAP, Lexer, Mark, PatEnd, Want, delim_open_char,
};
use crate::diag::Code;
use crate::token::{BraceKind, TokenKind};

impl Lexer<'_> {
    pub(super) fn punct(&mut self, c: char) {
        let m = self.mark();
        match c {
            '(' => {
                self.bump();
                self.push_tok(TokenKind::LParen, m);
                self.push_delim(Delim::Paren, m);
            }
            '[' => {
                self.bump();
                self.push_tok(TokenKind::LBracket, m);
                self.push_delim(Delim::Bracket, m);
            }
            '{' => {
                self.bump();
                let kind = self.classify_open_brace();
                self.push_tok(TokenKind::LBrace(kind), m);
                self.push_delim(Delim::Brace(kind), m);
                if kind == BraceKind::MatchBody {
                    self.add_pat(PatEnd::Arrow);
                }
            }
            ')' => {
                self.bump();
                self.close(Want::Paren, TokenKind::RParen, m);
            }
            ']' => {
                self.bump();
                self.close(Want::Bracket, TokenKind::RBracket, m);
            }
            '}' => {
                self.bump();
                self.close(Want::Brace, TokenKind::RBrace, m);
            }
            ':' if matches!(self.stack.last(), Some(Frame::Interp { .. }))
                && !self.rest().starts_with("::") =>
            {
                self.format_spec(m);
            }
            _ => {
                if let Some((len, kind)) = operator(self.rest()) {
                    for _ in 0..len {
                        self.bump();
                    }
                    self.push_tok(kind.clone(), m);
                    self.after_operator(&kind);
                } else {
                    self.bump();
                    let span = self.span_from(m);
                    let message = match c {
                        '!' => "`!` is not an operator; write `not`, or `!=`".to_owned(),
                        '&' => "`&` is not an operator; write `and`".to_owned(),
                        other => format!("unexpected character `{}`", other.escape_debug()),
                    };
                    self.report(Code::UnexpectedCharacter, message, span);
                }
            }
        }
    }

    pub(super) fn after_operator(&mut self, kind: &TokenKind) {
        match kind {
            TokenKind::Semi { .. } => self.on_semi(),
            TokenKind::Eq | TokenKind::Colon => self.clear_pats(PatEnd::Let),
            TokenKind::FatArrow => self.clear_pats(PatEnd::Arrow),
            TokenKind::Lt => {
                if self.angles.len() < HINT_CAP {
                    self.angles.push(self.stack.len());
                }
            }
            TokenKind::Gt => {
                if self.angles.last() == Some(&self.stack.len()) {
                    self.angles.pop();
                    self.closed_angle = self.last_sig;
                }
            }
            TokenKind::Pipe => {
                let depth = self.stack.len();
                if self.closure_params == Some(depth) {
                    self.closure_params = None;
                } else {
                    // A `|` that follows no operand opens a closure's parameters.
                    let before = self
                        .out
                        .iter()
                        .rev()
                        .filter(|t| !matches!(t.kind, TokenKind::DocComment(_)))
                        .nth(1);
                    if !before.is_some_and(|t| ends_statement(&t.kind)) {
                        self.closure_params = Some(depth);
                    }
                }
            }
            TokenKind::Comma
                if self.closure_params != Some(self.stack.len())
                    && matches!(
                        self.stack.last(),
                        Some(Frame::Delim {
                            delim: Delim::Brace(BraceKind::MatchBody),
                            ..
                        })
                    ) =>
            {
                self.clear_pats(PatEnd::Arrow);
                self.add_pat(PatEnd::Arrow);
            }
            _ => {}
        }
    }

    /// The `:` of an interpolation and the format spec after it, up to the closing `}`.
    pub(super) fn format_spec(&mut self, m: Mark) {
        self.bump();
        let text_start = self.pos;
        loop {
            match self.peek() {
                None | Some('}') => break,
                _ if self.line_break_here() => {
                    let span = Self::point_span(self.mark());
                    self.report(
                        Code::InvalidFormatSpec,
                        "a format spec cannot contain a line break",
                        span,
                    );
                    break;
                }
                Some('{') => {
                    let at = self.mark();
                    self.bump();
                    let span = self.span_from(at);
                    self.report(
                        Code::InvalidFormatSpec,
                        "a format spec cannot contain `{`",
                        span,
                    );
                }
                Some(_) => {
                    self.bump();
                }
            }
        }
        let text = self.src.get(text_start..self.pos).unwrap_or("").to_owned();
        self.push_tok(TokenKind::FormatSpec(text), m);
    }

    pub(super) fn find_close_target(&self, want: Want) -> Option<usize> {
        for (index, frame) in self.stack.iter().enumerate().rev().take(CLOSE_SEARCH_DEPTH) {
            match frame {
                Frame::Str(_) => return None,
                Frame::Interp { .. } => return (want == Want::Brace).then_some(index),
                Frame::Delim { delim, .. } => {
                    let hit = matches!(
                        (delim, want),
                        (Delim::Paren, Want::Paren)
                            | (Delim::Bracket, Want::Bracket)
                            | (Delim::Brace(_), Want::Brace)
                    );
                    if hit {
                        return Some(index);
                    }
                }
            }
        }
        None
    }

    pub(super) fn close(&mut self, want: Want, kind: TokenKind, m: Mark) {
        let Some(target) = self.find_close_target(want) else {
            let span = self.span_from(m);
            self.report(
                Code::UnbalancedDelimiter,
                format!("`{}` closes nothing", want.close_char()),
                span,
            );
            self.push_tok(kind, m);
            return;
        };
        while self.stack.len() > target + 1 {
            if let Some(Frame::Delim { delim, open }) = self.pop_frame() {
                let span = Self::point_span(open);
                self.report(
                    Code::UnbalancedDelimiter,
                    format!("`{}` is never closed", delim_open_char(delim)),
                    span,
                );
            }
        }
        match self.pop_frame() {
            Some(Frame::Interp { .. }) => {
                self.push_tok(TokenKind::InterpEnd, m);
            }
            Some(Frame::Delim {
                delim: Delim::Brace(BraceKind::PromptBody),
                ..
            }) => {
                self.push_tok(kind, m);
                self.closed_prompt_body = true;
            }
            Some(Frame::Delim {
                delim: Delim::Brace(_),
                ..
            }) if self.stack.is_empty() && self.item_body_open => {
                self.item_body_open = false;
                let index = self.push_tok(kind, m);
                self.closed_item_body = Some(index);
            }
            _ => {
                self.push_tok(kind, m);
            }
        }
    }
}
