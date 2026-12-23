//! The parser: chapter 02's grammar over the token reader's stream.
//!
//! Recursive descent with one token of lookahead (two for a named argument or record field), no
//! backtracking, so parsing is linear in the number of tokens. Operator chains (`a + b + c`,
//! `x.f().g`, `T??`) are read in loops, and recursion happens only where the tree nests; every
//! level of nesting is counted against the limit of chapter 07 (`LexOptions::max_nesting`), so the
//! parser's stack and the depth of the tree it builds are bounded whatever the input. Past the
//! limit it reports `P0002` and stops. The parser runs on a thread with a large stack; if none can
//! be started it runs on the caller's stack with the limit clamped to 12 (the reader's too).
//!
//! What a `{` opens is decided once, by the token reader, with rule 1 of chapter 02's
//! disambiguation rules; the reader records it on the token ([`BraceKind`]) and the parser takes
//! that decision, so semicolon insertion and parsing never disagree. Where the grammar needs
//! another kind (a block after `if x`, a record after `with`), the parser reports `P0003`.
//!
//! Errors never panic. The parser reports one diagnostic per problem, puts an `Error` node where it
//! could not read an expression, type or pattern, and resynchronises at the next `;` (a statement
//! or item), `,` (a list) or closing delimiter.

use crate::ast::{Doc, Ident, Meta, Module};
use crate::diag::{Code, Diagnostic};
use crate::lexer::{LexOptions, MAX_DIAGNOSTICS, MAX_NESTING, lex_with};
use crate::stack::{self, FALLBACK_DEPTH};
use crate::token::{BraceKind, Contextual, Keyword, Span, Token, TokenKind};

mod expr;
mod items;
mod ops;
mod pattern;
mod primary;
mod prompt;
mod stmt;
mod types;

use self::ops::{is_closer, is_opener};

/// The result of parsing a source: the module (always present, with `Error` nodes where parsing
/// failed) and every diagnostic of the token reader and the parser, in source order.
#[derive(Clone, Debug, PartialEq)]
pub struct Parsed {
    /// The module, with `Error` nodes where parsing failed.
    pub module: Module,
    /// The diagnostics of the reader and the parser, in source order.
    pub diagnostics: Vec<Diagnostic>,
}

impl Parsed {
    /// Whether the source was read and parsed without a diagnostic.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Parses `source` with the default limits.
#[must_use]
pub fn parse(source: &str) -> Parsed {
    parse_with(source, &LexOptions::default())
}

/// Parses `source` with the given limits (raised no further than the maximums of chapter 07).
///
/// The token reader runs first. When it stops early (a source over the size limit, brackets
/// nested past the limit, too many errors) the module is left empty and only its diagnostics are
/// returned; otherwise the parser reads whatever tokens there are and recovers from errors.
#[must_use]
pub fn parse_with(source: &str, options: &LexOptions) -> Parsed {
    stack::run(|big| parse_on(source, options, big)).unwrap_or_else(|| lost(source))
}

/// What the parse of `source` is when the parser could not run at all.
fn lost(source: &str) -> Parsed {
    let whole = whole_span(source, None);
    Parsed {
        module: Module {
            meta: None,
            items: Vec::new(),
            span: whole,
        },
        diagnostics: vec![Diagnostic {
            code: Code::Internal,
            message: "internal error: the parser could not run".to_owned(),
            span: Span {
                end: whole.start,
                end_line: whole.line,
                end_col: whole.col,
                ..whole
            },
        }],
    }
}

/// [`parse_with`] on the current thread. `big` says the thread has the big stack of
/// [`crate::stack`]; without it the nesting limit (the token reader's and the parser's) is
/// clamped to [`FALLBACK_DEPTH`].
pub(crate) fn parse_on(source: &str, options: &LexOptions, big: bool) -> Parsed {
    let mut options = options.clone();
    if !big {
        options.max_nesting = options.max_nesting.min(FALLBACK_DEPTH);
    }
    let options = &options;
    let lexed = lex_with(source, options);
    let max_depth = options.max_nesting.min(MAX_NESTING);
    let max_diagnostics = options.max_diagnostics.min(MAX_DIAGNOSTICS);
    let whole = whole_span(source, lexed.tokens.last().map(|t| t.span));
    let eof_start = lexed.tokens.last().map_or(source.len(), |t| t.span.start);
    let stopped = lexed.diagnostics.iter().any(|d| {
        matches!(
            d.code,
            Code::SourceTooLarge | Code::NestingTooDeep | Code::TooManyErrors
        )
    });
    if stopped {
        return Parsed {
            module: Module {
                meta: None,
                items: Vec::new(),
                span: whole,
            },
            diagnostics: lexed.diagnostics,
        };
    }
    let budget = max_diagnostics.saturating_sub(lexed.diagnostics.len());
    let mut parser = Parser::new(lexed.tokens, max_depth, budget);
    let mut module = parser.module();
    let parser_diagnostics = parser.diags;
    module.span = whole;
    let mut diagnostics = lexed.diagnostics;
    // One diagnostic per problem: the token reader already complained about a token it flagged
    // (a stray `]`, say), and about an opener that is never closed, so the parser stays quiet
    // about the same token and about reaching the end of the file inside that opener.
    let flagged: Vec<usize> = diagnostics.iter().map(|d| d.span.start).collect();
    let unclosed = diagnostics
        .iter()
        .any(|d| d.code == Code::UnbalancedDelimiter);
    diagnostics.extend(parser_diagnostics.into_iter().filter(|d| {
        d.code == Code::ParseTooManyErrors
            || !(flagged.contains(&d.span.start) || (unclosed && d.span.start >= eof_start))
    }));
    // Source order; a "too many errors" marker stays last, where reporting stopped.
    diagnostics.sort_by_key(|d| (d.code == Code::ParseTooManyErrors, d.span.start));
    Parsed {
        module,
        diagnostics,
    }
}

fn whole_span(source: &str, eof: Option<Span>) -> Span {
    let end = eof.unwrap_or(Span {
        start: source.len(),
        end: source.len(),
        line: 1,
        col: 1,
        end_line: 1,
        end_col: 1,
    });
    Span {
        start: 0,
        end: end.end,
        line: 1,
        col: 1,
        end_line: end.end_line,
        end_col: end.end_col,
    }
}

/// A span from the start of `a` to the end of `b` (just `a` if `b` ends before `a` starts).
fn join(a: Span, b: Span) -> Span {
    if b.end < a.start {
        return a;
    }
    Span {
        start: a.start,
        end: b.end,
        line: a.line,
        col: a.col,
        end_line: b.end_line,
        end_col: b.end_col,
    }
}

fn point(at: Span) -> Span {
    Span {
        start: at.start,
        end: at.start,
        line: at.line,
        col: at.col,
        end_line: at.line,
        end_col: at.col,
    }
}

fn describe(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Ident(name) => format!("`{name}`"),
        TokenKind::Keyword(k) => format!("`{}`", k.as_str()),
        TokenKind::Contextual(c) => format!("`{}`", c.as_str()),
        TokenKind::Int(_)
        | TokenKind::Quantity(_)
        | TokenKind::Float(_)
        | TokenKind::Duration(_)
        | TokenKind::Money(_) => "a number".to_owned(),
        TokenKind::StringStart { .. } | TokenKind::RawString { .. } => "a string".to_owned(),
        TokenKind::StringText(_) | TokenKind::StringEnd => "the end of the string".to_owned(),
        TokenKind::InterpStart => "an interpolation".to_owned(),
        TokenKind::FormatSpec(_) => "a format spec".to_owned(),
        TokenKind::InterpEnd => "the end of the interpolation".to_owned(),
        TokenKind::DocComment(_) => "a documentation comment".to_owned(),
        TokenKind::LBrace(_) => "`{`".to_owned(),
        TokenKind::Semi { inserted: true } => "the end of the line".to_owned(),
        TokenKind::Eof => "the end of the file".to_owned(),
        other => format!("`{}`", other.punctuation().unwrap_or("?")),
    }
}

fn brace_name(kind: BraceKind) -> &'static str {
    match kind {
        BraceKind::Block => "a block",
        BraceKind::Record => "a record",
        BraceKind::PromptBody => "a prompt body",
        BraceKind::EnumBody => "an enum body",
        BraceKind::MatchBody => "a list of arms",
    }
}

const ITEM_WORDS: &str = "an item (`fn`, `harness`, `tool`, `prompt`, `type`, `enum`, `const`, `import`, `state`, \
     `obligation` or `test`)";
const SECTION_WORDS: &str = "a prompt section (`system`, `instruct`, `task`, `data`, `image`, \
     `example`, `examples`, `format`, `steps`, `context`, `note`, `include`, `if` or `for`)";

struct Parser {
    /// The tokens without documentation comments; the last is `Eof`.
    toks: Vec<Token>,
    /// The documentation comments written directly before each token of `toks`.
    docs: Vec<Vec<Doc>>,
    pos: usize,
    /// The span of the last token consumed.
    prev: Span,
    diags: Vec<Diagnostic>,
    budget: usize,
    depth: usize,
    max_depth: usize,
    /// Set by a nesting error or too many errors: the parser then sees only `Eof`.
    halted: bool,
    /// The token index of the last error, so one bad token gives one diagnostic.
    last_error: Option<usize>,
    eof: TokenKind,
    /// The spans of the `_`s read that no implicit closure has taken yet.
    holes: Vec<Span>,
}

impl Parser {
    fn new(tokens: Vec<Token>, max_depth: usize, budget: usize) -> Self {
        let mut toks = Vec::with_capacity(tokens.len());
        let mut docs: Vec<Vec<Doc>> = Vec::with_capacity(tokens.len());
        let mut pending: Vec<Doc> = Vec::new();
        for token in tokens {
            if let TokenKind::DocComment(text) = token.kind {
                pending.push(Doc {
                    text,
                    span: token.span,
                });
            } else {
                toks.push(token);
                docs.push(std::mem::take(&mut pending));
            }
        }
        let start = toks.first().map_or(
            Span {
                start: 0,
                end: 0,
                line: 1,
                col: 1,
                end_line: 1,
                end_col: 1,
            },
            |t| point(t.span),
        );
        Parser {
            toks,
            docs,
            pos: 0,
            prev: start,
            diags: Vec::new(),
            budget,
            depth: 0,
            max_depth,
            halted: false,
            last_error: None,
            eof: TokenKind::Eof,
            holes: Vec::new(),
        }
    }

    // ---- the cursor ----

    fn kind(&self) -> &TokenKind {
        self.nth(0)
    }

    fn nth(&self, n: usize) -> &TokenKind {
        if self.halted {
            return &self.eof;
        }
        let index = (self.pos + n).min(self.toks.len().saturating_sub(1));
        self.toks.get(index).map_or(&self.eof, |t| &t.kind)
    }

    fn nth_span(&self, n: usize) -> Span {
        let index = (self.pos + n).min(self.toks.len().saturating_sub(1));
        match self.toks.get(index) {
            Some(t) if !self.halted => t.span,
            _ => point(self.prev),
        }
    }

    fn span(&self) -> Span {
        self.nth_span(0)
    }

    fn at(&self, kind: &TokenKind) -> bool {
        self.kind() == kind
    }

    fn at_kw(&self, keyword: Keyword) -> bool {
        matches!(self.kind(), TokenKind::Keyword(k) if *k == keyword)
    }

    fn at_eof(&self) -> bool {
        matches!(self.kind(), TokenKind::Eof)
    }

    fn at_semi(&self) -> bool {
        matches!(self.kind(), TokenKind::Semi { .. })
    }

    /// The end of the enclosing string, interpolation or file: no recovery consumes these.
    fn at_hard_stop(&self) -> bool {
        matches!(
            self.kind(),
            TokenKind::Eof | TokenKind::InterpEnd | TokenKind::StringEnd
        )
    }

    fn bump(&mut self) {
        if self.halted || self.at_eof() {
            return;
        }
        if let Some(t) = self.toks.get(self.pos) {
            self.prev = t.span;
        }
        self.pos += 1;
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, keyword: Keyword) -> bool {
        if self.at_kw(keyword) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_semi(&mut self) -> bool {
        if self.at_semi() {
            self.bump();
            true
        } else {
            false
        }
    }

    /// The span from `start` to the end of the last token consumed.
    fn finish(&self, start: Span) -> Span {
        if self.prev.end < start.start || self.prev.start < start.start {
            point(start)
        } else {
            join(start, self.prev)
        }
    }

    fn take_docs(&mut self) -> Vec<Doc> {
        if self.halted {
            return Vec::new();
        }
        self.docs
            .get_mut(self.pos)
            .map(std::mem::take)
            .unwrap_or_default()
    }

    // ---- diagnostics and limits ----

    fn report(&mut self, code: Code, message: impl Into<String>, span: Span) {
        if self.halted {
            return;
        }
        if self.budget == 0 {
            self.diags.push(Diagnostic {
                code: Code::ParseTooManyErrors,
                message: "too many errors; the parser stops here".to_owned(),
                span,
            });
            self.halted = true;
            return;
        }
        self.budget -= 1;
        self.diags.push(Diagnostic {
            code,
            message: message.into(),
            span,
        });
    }

    /// Reports at the current token, once per token.
    fn error_here(&mut self, code: Code, message: impl Into<String>) {
        if self.halted || self.last_error == Some(self.pos) {
            return;
        }
        self.last_error = Some(self.pos);
        let span = self.span();
        self.report(code, message, span);
    }

    fn expected(&mut self, what: &str) {
        let found = describe(self.kind());
        self.error_here(
            Code::UnexpectedToken,
            format!("expected {what}, found {found}"),
        );
    }

    fn expect(&mut self, kind: &TokenKind, what: &str) -> bool {
        if self.eat(kind) {
            true
        } else {
            self.expected(what);
            false
        }
    }

    /// One level deeper. Every call is paired with `leave`, even when it returns `false`.
    fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth > self.max_depth {
            if !self.halted {
                let span = self.span();
                let message = format!(
                    "expressions, types and patterns nest deeper than {}",
                    self.max_depth
                );
                self.report(Code::ParseNestingTooDeep, message, span);
                self.halted = true;
            }
            return false;
        }
        true
    }

    fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn leave_n(&mut self, n: usize) {
        self.depth = self.depth.saturating_sub(n);
    }

    // ---- recovery ----

    /// Skips tokens until `stop` holds at nesting depth 0, or a closing delimiter or the end of
    /// the enclosing string is reached at depth 0. Nothing it stops at is consumed.
    fn skip_until(&mut self, stop: impl Fn(&TokenKind) -> bool) {
        let mut depth = 0usize;
        loop {
            let kind = self.kind();
            if matches!(kind, TokenKind::Eof) {
                return;
            }
            if depth == 0 && (stop(kind) || is_closer(kind)) {
                return;
            }
            if is_opener(kind) {
                depth += 1;
            } else if is_closer(kind) {
                depth -= 1;
            }
            self.bump();
        }
    }

    /// After a bad statement: on to the next `;` (consumed) or the `}` that closes the block.
    fn recover_stmt(&mut self) {
        loop {
            self.skip_until(|k| matches!(k, TokenKind::Semi { .. }));
            if self.eat_semi() || self.at(&TokenKind::RBrace) || self.at_hard_stop() {
                return;
            }
            // A stray `)` or `]`.
            self.bump();
        }
    }

    /// After a bad item: on to the next `;` (consumed).
    fn recover_item(&mut self) {
        loop {
            self.skip_until(|k| matches!(k, TokenKind::Semi { .. }));
            if self.eat_semi() || self.at_eof() {
                return;
            }
            self.bump();
        }
    }

    /// Expects `closer`; when it is missing, reports and skips to it.
    fn close(&mut self, closer: &TokenKind, what: &str) {
        if self.eat(closer) {
            return;
        }
        self.expected(what);
        self.skip_until(|k| k == closer);
        self.eat(closer);
    }

    /// Elements separated by commas, up to `close` (not consumed).
    fn comma_list<T>(
        &mut self,
        close: &TokenKind,
        trailing: bool,
        what: &str,
        mut element: impl FnMut(&mut Self) -> Option<T>,
    ) -> Vec<T> {
        let mut out = Vec::new();
        loop {
            if self.at(close) || self.at_hard_stop() || is_closer(self.kind()) {
                break;
            }
            if let Some(value) = element(self) {
                out.push(value);
            }
            if self.at(&TokenKind::Comma) {
                let comma = self.span();
                self.bump();
                if !trailing && self.at(close) {
                    self.report(
                        Code::UnexpectedToken,
                        format!("{what} take no trailing `,`"),
                        comma,
                    );
                }
                continue;
            }
            if self.at(close) {
                break;
            }
            let closer = close.punctuation().unwrap_or("?");
            self.expected(&format!("`,` or `{closer}`"));
            self.skip_until(|k| k == close || matches!(k, TokenKind::Comma));
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        out
    }

    // ---- names ----

    fn ident_opt(&mut self) -> Option<Ident> {
        let name = match self.kind() {
            TokenKind::Ident(name) => name.clone(),
            TokenKind::Contextual(c) => c.as_str().to_owned(),
            _ => return None,
        };
        let span = self.span();
        self.bump();
        Some(Ident { name, span })
    }

    /// Reports a missing field name. A reserved word names a field only before its `:`, so a
    /// shorthand with one gets the form to write instead.
    fn field_name_expected(&mut self, what: &str, rest: &str) {
        match self.kind() {
            TokenKind::Keyword(k) => {
                let word = k.as_str();
                self.error_here(
                    Code::UnexpectedToken,
                    format!(
                        "`{word}` is a reserved word, so it has no shorthand; write `{word}: {rest}`"
                    ),
                );
            }
            _ => self.expected(what),
        }
    }

    fn ident(&mut self, what: &str) -> Ident {
        if let Some(ident) = self.ident_opt() {
            return ident;
        }
        self.expected(what);
        Ident {
            name: String::new(),
            span: point(self.span()),
        }
    }

    fn at_ident(&self) -> bool {
        matches!(self.kind(), TokenKind::Ident(_) | TokenKind::Contextual(_))
    }

    /// `a.b.c`, starting with `first` if it was already read.
    fn name_path(&mut self, first: Option<Ident>, what: &str) -> Vec<Ident> {
        let mut path = vec![first.unwrap_or_else(|| self.ident(what))];
        while self.at(&TokenKind::Dot) && matches!(self.nth(1), TokenKind::Ident(_)) {
            self.bump();
            path.push(self.ident("a name"));
        }
        path
    }

    // ---- braces ----

    /// Consumes a `{` that must open `want`. A `{` on the line after a head that ended with an
    /// inserted `;` is reported once (`P0008`) and read anyway.
    fn open_brace(&mut self, want: BraceKind, what: &str) -> bool {
        if matches!(self.kind(), TokenKind::Semi { inserted: true })
            && matches!(self.nth(1), TokenKind::LBrace(_))
        {
            self.bump();
            self.error_here(
                Code::HeadSplitAcrossLines,
                format!(
                    "{what} must start on the line of its head: the line end before this `{{` \
                     ended the statement"
                ),
            );
            self.bump();
            return true;
        }
        if let TokenKind::LBrace(kind) = self.kind() {
            let kind = *kind;
            if kind != want {
                self.error_here(
                    Code::WrongBrace,
                    format!(
                        "expected {what}, but this `{{` starts {} here (rule 1 of chapter 02)",
                        brace_name(kind)
                    ),
                );
            }
            self.bump();
            true
        } else {
            self.expected(&format!("`{{` starting {what}"));
            false
        }
    }

    // ---- items ----

    fn module(&mut self) -> Module {
        let start = self.span();
        let meta = if matches!(self.kind(), TokenKind::Contextual(Contextual::Meta)) {
            let meta_start = self.span();
            self.bump();
            let record = self.record_lit();
            let span = self.finish(meta_start);
            self.end_item();
            Some(Meta {
                fields: record.fields,
                span,
            })
        } else {
            None
        };
        let mut items = Vec::new();
        while !self.at_eof() {
            let before = self.pos;
            if let Some(item) = self.item() {
                items.push(item);
            }
            self.end_item();
            if self.pos == before {
                self.bump();
            }
        }
        Module {
            meta,
            items,
            span: self.finish(start),
        }
    }
}
