//! Numbers, words and keywords: what an identifier, a keyword or a contextual word is, and
//! the reader state each keyword sets up (pending heads, patterns and attributes).

use super::scan::{
    fn_expr_ahead, is_ident_continue, is_ident_start, is_type_name, looks_like_record, named_param,
    obligation_head_ahead, skip_trivia, starts_with_word, tool_head_ahead,
};
use super::{Delim, Frame, Lexer, PatEnd, PendKind, Word, WordCtx};
use crate::number;
use crate::token::{BraceKind, Contextual, Keyword, TokenKind};

impl Lexer<'_> {
    pub(super) fn number(&mut self) {
        let m = self.mark();
        let (end, result) = number::scan(self.src, self.pos);
        while self.pos < end && self.bump().is_some() {}
        match result {
            Ok(kind) => {
                self.push_tok(kind, m);
            }
            Err(e) => {
                let span = self.span_from(m);
                self.report(e.code, e.message, span);
            }
        }
    }

    pub(super) fn word(&mut self) {
        let m = self.mark();
        while self.peek().is_some_and(is_ident_continue) {
            self.bump();
        }
        let src = self.src;
        let text = src.get(m.off..self.pos).unwrap_or("");
        let member = matches!(
            self.prev_kind(),
            Some(TokenKind::Dot | TokenKind::QuestionDot | TokenKind::ColonColon)
        );
        let ctx = WordCtx {
            prev_rparen: matches!(self.prev_kind(), Some(TokenKind::RParen)),
            prev_type_position: match self.prev_kind() {
                Some(TokenKind::Colon | TokenKind::Arrow | TokenKind::Lt) => true,
                // `Map<Str, fn() -> T>`: a `,` inside an open `<…>` separates type arguments.
                Some(TokenKind::Comma) => self.angles.last() == Some(&self.stack.len()),
                _ => false,
            },
            prev_colon: matches!(self.prev_kind(), Some(TokenKind::Colon)),
            stmt_start: self.at_stmt_start(),
            after_prompt_body: self.closed_prompt_body,
        };
        let word = if member || self.field_name_here(text) {
            Word::Ident
        } else if let Some(keyword) = Keyword::from_word(text) {
            Word::Keyword(keyword)
        } else if let Some(contextual) = self.contextual(text, ctx.stmt_start) {
            Word::Contextual(contextual)
        } else {
            Word::Ident
        };
        let kind = match &word {
            Word::Ident => TokenKind::Ident(text.to_owned()),
            Word::Keyword(k) => TokenKind::Keyword(*k),
            Word::Contextual(c) => TokenKind::Contextual(*c),
        };
        self.push_tok(kind, m);
        match word {
            Word::Keyword(keyword) => self.keyword_effects(keyword, ctx),
            Word::Contextual(Contextual::Par | Contextual::Race | Contextual::Where) => {
                self.add_pending(PendKind::Block);
            }
            Word::Contextual(Contextual::Meta) => self.add_pending(PendKind::Record),
            Word::Contextual(Contextual::Tool) => self.add_head(false, true),
            Word::Contextual(Contextual::Format) => self.format_section = true,
            // `priority EXPR` ends the section's type: what follows is an expression, where
            // `fn` starts a closure rather than a function type.
            Word::Ident if self.format_section && text == "priority" && !member => {
                self.format_section = false;
            }
            Word::Contextual(_) | Word::Ident => {}
        }
    }

    /// Whether the word just read is a field's name although it is reserved (`{ test: Str }`):
    /// inside braces and before the field's `:` (or `?:`), where no keyword can stand. A prompt
    /// body's braces hold sections rather than fields.
    fn field_name_here(&self, text: &str) -> bool {
        let in_braces = matches!(
            self.stack.last(),
            Some(Frame::Delim {
                delim: Delim::Brace(kind),
                ..
            }) if *kind != BraceKind::PromptBody
        );
        // `let none: T = …` annotates a literal pattern, and a name after `var`, `const` or in a
        // closure's parameters declares a variable: those words stay keywords.
        let declares = match self.prev_kind() {
            Some(
                TokenKind::Keyword(Keyword::Let | Keyword::Var | Keyword::Const) | TokenKind::Pipe,
            ) => true,
            Some(TokenKind::Comma) => self.closure_params == Some(self.stack.len()),
            _ => false,
        };
        if !in_braces || declares || Keyword::from_word(text).is_none() {
            return false;
        }
        let next = skip_trivia(self.rest());
        let next = next.strip_prefix('?').map_or(next, skip_trivia);
        next.starts_with(':') && !next.starts_with("::")
    }

    fn contextual(&self, text: &str, stmt_start: bool) -> Option<Contextual> {
        let next = skip_trivia(self.rest());
        match text {
            "meta" => {
                (self.last_sig.is_none() && next.starts_with('{')).then_some(Contextual::Meta)
            }
            "state" => (self.stack.is_empty()
                && stmt_start
                && next.starts_with(':')
                && !next.starts_with("::"))
            .then_some(Contextual::State),
            "par" => next.starts_with('{').then_some(Contextual::Par),
            "race" => next.starts_with('{').then_some(Contextual::Race),
            "timeout" => matches!(self.prev_kind(), Some(TokenKind::Keyword(Keyword::With)))
                .then_some(Contextual::Timeout),
            "where" => (self.last_sig.is_some() && self.last_sig == self.closed_item_body)
                .then_some(Contextual::Where),
            // `tool name(` at the start of an item (after `pub` or attributes too): a Ratio
            // tool's declaration head (R-HL/S1). Anywhere else `tool` is a name.
            "tool" => (self.stack.is_empty()
                && (stmt_start
                    || matches!(self.prev_kind(), Some(TokenKind::Keyword(Keyword::Pub))))
                && tool_head_ahead(next))
            .then_some(Contextual::Tool),
            // `obligation before(` or `obligation dominates(` at the start of an item: an
            // obligation (R-HL/R6). Anywhere else `obligation` is a name.
            "obligation" => (self.stack.is_empty()
                && (stmt_start
                    || matches!(self.prev_kind(), Some(TokenKind::Keyword(Keyword::Pub))))
                && obligation_head_ahead(next))
            .then_some(Contextual::Obligation),
            other => {
                if stmt_start && self.in_prompt_body() {
                    Contextual::prompt_section(other)
                } else {
                    None
                }
            }
        }
    }

    /// What a keyword tells the reader about the next `{` and the patterns around it.
    fn keyword_effects(&mut self, keyword: Keyword, ctx: WordCtx) {
        let next = skip_trivia(self.rest());
        let prompt_section = ctx.stmt_start && self.in_prompt_body();
        match keyword {
            Keyword::If | Keyword::While => self.condition_effects(keyword, prompt_section),
            Keyword::For => {
                self.add_pat(PatEnd::In);
                if prompt_section {
                    self.add_pending(PendKind::PromptBlock);
                } else {
                    self.add_pending(PendKind::Block);
                }
            }
            Keyword::Else => {
                if ctx.after_prompt_body && self.in_prompt_body() {
                    self.add_pending(PendKind::PromptBlock);
                } else {
                    self.add_pending(PendKind::Block);
                }
            }
            Keyword::Loop
            | Keyword::Do
            | Keyword::Try
            | Keyword::Defer
            | Keyword::Repeat
            | Keyword::Test => self.add_pending(PendKind::Block),
            Keyword::Match => self.add_pending(PendKind::Match),
            Keyword::Enum => self.add_pending(PendKind::Enum),
            Keyword::Catch => self.add_pending(PendKind::Catch),
            Keyword::Import => self.add_pending(PendKind::Record),
            Keyword::With => {
                // After a `)` it is a call override; in a declaration head it is the harness's
                // configuration. Either way no block follows it.
                let standalone = !(ctx.prev_rparen || self.head_pending_here());
                if standalone {
                    let kind = if starts_with_word(next, "timeout") {
                        PendKind::Block
                    } else {
                        PendKind::WithRecord
                    };
                    self.add_pending(kind);
                }
            }
            Keyword::Fn => self.fn_effects(next, ctx),
            Keyword::Harness => {
                if next.starts_with(is_ident_start) {
                    let item = self.stack.is_empty();
                    self.add_head(false, item);
                }
            }
            Keyword::Prompt => {
                if next.starts_with(is_ident_start) {
                    self.add_head(true, false);
                } else if next.starts_with('{') {
                    self.add_pending(PendKind::PromptBlock);
                }
            }
            Keyword::Let => self.add_pat(PatEnd::Let),
            Keyword::In => self.clear_pats(PatEnd::In),
            Keyword::Type => self.type_decl = true,
            _ => {}
        }
    }

    /// `if` and `while`: a guard ends its arm's pattern, otherwise a block (or, in a prompt
    /// body, a prompt block) follows.
    fn condition_effects(&mut self, keyword: Keyword, prompt_section: bool) {
        let depth = self.stack.len();
        let in_guard = keyword == Keyword::If
            && self
                .pats
                .last()
                .is_some_and(|p| p.depth == depth && p.end == PatEnd::Arrow);
        if in_guard {
            self.clear_pats(PatEnd::Arrow);
        } else if keyword == Keyword::If && prompt_section {
            self.add_pending(PendKind::PromptBlock);
        } else {
            self.add_pending(PendKind::Block);
        }
    }

    /// `fn`: a declaration head when a name or a parameter list follows, not a function type.
    fn fn_effects(&mut self, next: &str, ctx: WordCtx) {
        let head = if next.starts_with(is_ident_start) {
            true
        } else if let Some(inner) = next.strip_prefix('(') {
            let inner = skip_trivia(inner);
            if let Some(after) = inner.strip_prefix(')') {
                if self.type_decl || self.format_section {
                    false
                } else if ctx.prev_colon {
                    // After a `:` it is a field type or a field value (`a: fn() {}`).
                    fn_expr_ahead(after)
                } else {
                    !ctx.prev_type_position
                }
            } else {
                named_param(inner)
            }
        } else {
            false
        };
        if head {
            let item = self.stack.is_empty() && next.starts_with(is_ident_start);
            self.add_head(false, item);
        }
    }

    /// Decides what the `{` just read opens. The `{` itself is consumed, `self.pos` is after it.
    pub(super) fn classify_open_brace(&mut self) -> BraceKind {
        let depth = self.stack.len();
        if matches!(
            self.stack.last(),
            Some(Frame::Delim {
                delim: Delim::Brace(BraceKind::EnumBody),
                ..
            })
        ) {
            return BraceKind::Record;
        }
        if self.pats.last().is_some_and(|p| p.depth == depth) {
            return BraceKind::Record;
        }
        let pending = self
            .pendings
            .iter()
            .rposition(|p| p.depth == depth)
            .and_then(|i| self.pendings.get(i).map(|p| (i, p.kind)));
        if let Some((index, kind)) = pending {
            return self.resolve_pending_brace(index, kind);
        }
        // A `{` straight after a type name, with no head keyword waiting for a block, is a
        // variant or record literal (`Denied { by }`, `Ok { value: v }`): rule 1 of chapter 02.
        if self.prev_kind().is_some_and(is_type_name) || looks_like_record(self.rest()) {
            BraceKind::Record
        } else {
            BraceKind::Block
        }
    }

    /// The `{` meets the pending construct `kind` at `index`: what it opens, and whether the
    /// construct is spent.
    fn resolve_pending_brace(&mut self, index: usize, kind: PendKind) -> BraceKind {
        match kind {
            PendKind::Block => {
                let _ = self.pendings.remove(index);
                BraceKind::Block
            }
            PendKind::Match => {
                let _ = self.pendings.remove(index);
                BraceKind::MatchBody
            }
            PendKind::Enum => {
                let _ = self.pendings.remove(index);
                BraceKind::EnumBody
            }
            PendKind::PromptBlock => {
                let _ = self.pendings.remove(index);
                BraceKind::PromptBody
            }
            PendKind::Record => {
                let _ = self.pendings.remove(index);
                BraceKind::Record
            }
            PendKind::Catch => {
                let _ = self.pendings.remove(index);
                let direct = matches!(self.prev_kind(), Some(TokenKind::Keyword(Keyword::Catch)));
                if direct {
                    BraceKind::MatchBody
                } else {
                    BraceKind::Block
                }
            }
            PendKind::WithRecord => {
                if let Some(p) = self.pendings.get_mut(index) {
                    p.kind = PendKind::Block;
                }
                BraceKind::Record
            }
            PendKind::Head { prompt, item } => self.resolve_head_brace(index, prompt, item),
        }
    }

    /// Whether the `{` just read follows the `context` of a section policy (chapter 04): the word
    /// after a complete return type or configuration, not a type or an effect class of that name.
    fn at_section_policy(&self) -> bool {
        let Some(at) = self.last_sig else {
            return false;
        };
        let word = matches!(
            self.out.get(at).map(|t| &t.kind),
            Some(TokenKind::Ident(name)) if name == crate::policy::CLAUSE
        );
        let before = at.checked_sub(1).and_then(|i| self.out.get(i));
        word && !matches!(
            before.map(|t| &t.kind),
            Some(TokenKind::Arrow | TokenKind::Dot | TokenKind::Colon)
        )
    }

    fn resolve_head_brace(&mut self, index: usize, prompt: bool, item: bool) -> BraceKind {
        let record_type = matches!(
            self.prev_kind(),
            Some(
                TokenKind::Arrow
                    | TokenKind::Lt
                    | TokenKind::Comma
                    | TokenKind::Keyword(Keyword::With)
            )
        );
        if record_type {
            return BraceKind::Record;
        }
        if item && !prompt && self.at_section_policy() {
            // The head goes on: its body's `{` is still to come.
            return BraceKind::Block;
        }
        let _ = self.pendings.remove(index);
        if item && self.stack.is_empty() {
            self.item_body_open = true;
        }
        if prompt {
            BraceKind::PromptBody
        } else {
            BraceKind::Block
        }
    }
}
