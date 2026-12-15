//! The token reader.
//!
//! One pass over the source with an explicit mode stack: code mode reads tokens, a quote pushes a
//! string mode, a `{` in string text pushes an interpolation (code mode again, with a brace depth
//! of zero) and its closing `}` pops back to the string. Semicolons are inserted at line ends by
//! the rules of chapter 02. Reading never panics and never recurses; whatever the input, it
//! returns a token stream that ends in `Eof` and keeps strings and interpolations balanced.
//!
//! Semicolon insertion depends on what the innermost `{` opened, which the grammar decides with
//! the parser's help (a block or a record). The reader approximates the parser with the keyword
//! that led to the `{` and rule 1 of chapter 02's disambiguation rules (after `with` a record then
//! a block; after a type name a variant or record literal; elsewhere a record starts with `}`,
//! `..`, or a name followed by `:` or `,`); each token's [`BraceKind`] records the decision.

use crate::diag::{Code, Diagnostic};
use crate::token::{BraceKind, Contextual, Keyword, Span, Token, TokenKind};

mod layout;
mod punct;
mod scan;
mod string;
mod words;

/// The largest interpolation nesting a configuration may allow (chapter 07).
pub const MAX_INTERPOLATION_DEPTH: usize = 8;
/// The largest bracket, block and interpolation nesting a configuration may allow (chapter 07).
pub const MAX_NESTING: usize = 256;
/// The largest source a configuration may allow, in bytes (chapter 07: 256 KiB per file).
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
/// The most diagnostics a configuration may ask the reader to report before it stops.
pub const MAX_DIAGNOSTICS: usize = 100;

/// Open frames, pending hints and the like are bounded so that hostile input costs linear time.
const HINT_CAP: usize = 256;
/// How far down the frame stack an unmatched closing delimiter looks for its opener.
const CLOSE_SEARCH_DEPTH: usize = 64;

/// The limits that apply while reading tokens (chapter 07's table).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LexOptions {
    /// Package source per file: 256 KiB, also the maximum [`MAX_SOURCE_BYTES`] (an authored
    /// harness: 64 KiB, see [`LexOptions::authored`]).
    pub max_source_bytes: usize,
    /// Interpolation nesting inside strings: default 4, at most [`MAX_INTERPOLATION_DEPTH`].
    pub max_interpolation_depth: usize,
    /// Brackets, blocks and interpolations: default 128, at most [`MAX_NESTING`].
    pub max_nesting: usize,
    /// Diagnostics reported before the reader stops: default 100, also the maximum
    /// [`MAX_DIAGNOSTICS`]. When one more error is found, the reader adds a final
    /// [`Code::TooManyErrors`] and stops, so a read reports at most this many plus that one.
    pub max_diagnostics: usize,
}

impl Default for LexOptions {
    fn default() -> Self {
        LexOptions {
            max_source_bytes: MAX_SOURCE_BYTES,
            max_interpolation_depth: 4,
            max_nesting: 128,
            max_diagnostics: MAX_DIAGNOSTICS,
        }
    }
}

impl LexOptions {
    /// The limits for an authored harness (source of at most 64 KiB).
    #[must_use]
    pub fn authored() -> Self {
        LexOptions {
            max_source_bytes: 64 * 1024,
            ..LexOptions::default()
        }
    }
}

/// The result of reading a source: tokens (always ending in `Eof`) and diagnostics.
#[derive(Clone, Debug, PartialEq)]
pub struct Lexed {
    /// The tokens, always ending in `Eof`.
    pub tokens: Vec<Token>,
    /// The problems found, in source order.
    pub diagnostics: Vec<Diagnostic>,
}

impl Lexed {
    /// Whether the source was read without a diagnostic.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.diagnostics.is_empty()
    }
}

/// Reads `source` with the default limits.
#[must_use]
pub fn lex(source: &str) -> Lexed {
    lex_with(source, &LexOptions::default())
}

/// Reads `source` with the given limits (raised no further than the maximums of chapter 07).
#[must_use]
pub fn lex_with(source: &str, options: &LexOptions) -> Lexed {
    let mut options = options.clone();
    options.max_interpolation_depth = options.max_interpolation_depth.min(MAX_INTERPOLATION_DEPTH);
    options.max_nesting = options.max_nesting.min(MAX_NESTING);
    options.max_source_bytes = options.max_source_bytes.min(MAX_SOURCE_BYTES);
    options.max_diagnostics = options.max_diagnostics.min(MAX_DIAGNOSTICS);
    Lexer::new(source, options).run()
}

#[derive(Clone, Copy)]
struct Mark {
    off: usize,
    line: u32,
    col: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delim {
    Paren,
    Bracket,
    Brace(BraceKind),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    Paren,
    Bracket,
    Brace,
}

impl Want {
    fn close_char(self) -> char {
        match self {
            Want::Paren => ')',
            Want::Bracket => ']',
            Want::Brace => '}',
        }
    }
}

fn delim_open_char(delim: Delim) -> char {
    match delim {
        Delim::Paren => '(',
        Delim::Bracket => '[',
        Delim::Brace(_) => '{',
    }
}

enum Frame {
    Delim { delim: Delim, open: Mark },
    Interp { open: Mark },
    Str(StrFrame),
}

struct StrFrame {
    long: bool,
    raw: bool,
    start: Mark,
    items: Vec<Item>,
    texts: Vec<Text>,
    raw_chars: Vec<(char, bool)>,
}

/// A run of string text; `chars` pairs each character with whether an escape produced it (an
/// escaped character is never indentation and never a line break).
struct Text {
    token: usize,
    chars: Vec<(char, bool)>,
}

enum Item {
    Text(usize),
    Interp,
}

/// What the next `{` at a nesting depth opens, decided by the keyword before it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PendKind {
    /// A block (`if`, `else`, `loop`, `par`, ...).
    Block,
    Match,
    Enum,
    /// The head of a `fn`, `harness` or `prompt` declaration, up to the `{` of its body.
    Head {
        prompt: bool,
        /// A `fn` or `harness` item (not a function expression): its body may take `where`.
        item: bool,
    },
    /// A prompt section's `{` (`if`, `else`, `for` sections; a `prompt { }` expression).
    PromptBlock,
    Catch,
    Record,
    /// `with { config } { body }`: a record, then a block.
    WithRecord,
}

#[derive(Clone, Copy)]
struct Pending {
    kind: PendKind,
    depth: usize,
}

/// Where a pattern ends: the `=` or `:` of a `let`, the `in` of a `for`, the `=>` of an arm.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PatEnd {
    Let,
    In,
    Arrow,
}

#[derive(Clone, Copy)]
struct Pat {
    end: PatEnd,
    depth: usize,
}

/// Where the reader is in an attribute that starts a line (`@name` or `@name(…)`). While one is
/// open, a line end never inserts a semicolon: the attribute belongs to the item below it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Attr {
    /// After the `@`.
    At,
    /// After the name, or after the closing `)` of the arguments.
    Named,
    /// Inside the arguments; the frame stack's depth outside their `(`.
    Args(usize),
}

/// What the reader knew about the previous token when a word was read.
#[derive(Clone, Copy)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about the previous token, not a state machine"
)]
struct WordCtx {
    prev_rparen: bool,
    prev_type_position: bool,
    prev_colon: bool,
    stmt_start: bool,
    after_prompt_body: bool,
}

enum Word {
    Ident,
    Keyword(Keyword),
    Contextual(Contextual),
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent reader flags, not a state machine"
)]
struct Lexer<'a> {
    src: &'a str,
    opts: LexOptions,
    pos: usize,
    line: u32,
    col: u32,
    out: Vec<Token>,
    diags: Vec<Diagnostic>,
    stack: Vec<Frame>,
    pendings: Vec<Pending>,
    pats: Vec<Pat>,
    last_sig: Option<usize>,
    closed_prompt_body: bool,
    type_decl: bool,
    /// Inside a prompt body's `format` section, up to its statement end.
    format_section: bool,
    attr: Option<Attr>,
    /// The frame depths of the `<` read since the last statement end that no `>` has closed yet
    /// (most recent last). A `,` while one is open at the current depth is in type position.
    /// A `<` is recorded whether it opens a generic argument list or is a comparison (the reader
    /// cannot tell), so an unmatched comparison `<` can leave an entry until the statement ends.
    angles: Vec<usize>,
    /// The frame depth of the `|…|` parameter list of a closure being read: its commas do not
    /// start a new match arm.
    closure_params: Option<usize>,
    /// The index of the token that is a `>` which closed a recorded `<` (for the `>` statement
    /// end rule: only such a `>` can end a type declaration or a `format` line).
    closed_angle: Option<usize>,
    halted: bool,
    interp_depth: usize,
    nesting: usize,
    short_open: usize,
    /// The end of the blank and comment-only region the last continuation check scanned, and its
    /// answer (so a run of blank lines is scanned once).
    cont_cache: Option<(usize, bool)>,
    /// The body of a `fn` or `harness` item is open (it is the outermost brace).
    item_body_open: bool,
    /// The index of the `}` that closed the last item body: only directly after it is `where`
    /// a keyword, and only then does a line starting with `where` continue the item.
    closed_item_body: Option<usize>,
}

impl<'a> Lexer<'a> {
    fn new(src: &'a str, opts: LexOptions) -> Self {
        Lexer {
            src,
            opts,
            pos: 0,
            line: 1,
            col: 1,
            out: Vec::new(),
            diags: Vec::new(),
            stack: Vec::new(),
            pendings: Vec::new(),
            pats: Vec::new(),
            last_sig: None,
            closed_prompt_body: false,
            type_decl: false,
            closure_params: None,
            format_section: false,
            closed_angle: None,
            attr: None,
            angles: Vec::new(),
            halted: false,
            interp_depth: 0,
            nesting: 0,
            short_open: 0,
            cont_cache: None,
            item_body_open: false,
            closed_item_body: None,
        }
    }

    fn run(mut self) -> Lexed {
        if self.src.len() > self.opts.max_source_bytes {
            let span = self.span_from(self.mark());
            let message = format!(
                "the source is {} bytes; a file may hold at most {}",
                self.src.len(),
                self.opts.max_source_bytes
            );
            self.report(Code::SourceTooLarge, message, span);
            let eof = self.span_from(self.mark());
            self.out.push(Token {
                kind: TokenKind::Eof,
                span: eof,
            });
            return self.into_lexed();
        }
        if self.rest().starts_with('\u{feff}') {
            self.pos += '\u{feff}'.len_utf8();
        }
        while !self.halted {
            let in_string = matches!(self.stack.last(), Some(Frame::Str(_)));
            if in_string {
                self.string_step();
            } else if !self.code_step() {
                break;
            }
        }
        self.finish();
        self.into_lexed()
    }

    fn into_lexed(self) -> Lexed {
        Lexed {
            tokens: self.out,
            diagnostics: self.diags,
        }
    }

    // ---- cursor ----

    fn rest(&self) -> &'a str {
        self.src.get(self.pos..).unwrap_or("")
    }

    fn peek(&self) -> Option<char> {
        self.rest().chars().next()
    }

    fn peek2(&self) -> Option<char> {
        self.rest().chars().nth(1)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        if c == '\n' {
            self.line = self.line.saturating_add(1);
            self.col = 1;
        } else {
            self.col = self.col.saturating_add(1);
        }
        Some(c)
    }

    fn mark(&self) -> Mark {
        Mark {
            off: self.pos,
            line: self.line,
            col: self.col,
        }
    }

    fn span_from(&self, m: Mark) -> Span {
        Span {
            start: m.off,
            end: self.pos,
            line: m.line,
            col: m.col,
            end_line: self.line,
            end_col: self.col,
        }
    }

    /// A zero-width span at an opening mark, for diagnostics about unclosed things.
    fn point_span(m: Mark) -> Span {
        Span {
            start: m.off,
            end: m.off,
            line: m.line,
            col: m.col,
            end_line: m.line,
            end_col: m.col,
        }
    }

    fn line_break_here(&self) -> bool {
        match self.peek() {
            Some('\n') => true,
            Some('\r') => self.peek2() == Some('\n'),
            _ => false,
        }
    }

    // ---- output ----

    fn report(&mut self, code: Code, message: impl Into<String>, span: Span) {
        if self.halted {
            return;
        }
        if self.diags.len() >= self.opts.max_diagnostics {
            // One error more than the cap: say so where it was found, and stop.
            self.halted = true;
            self.diags.push(Diagnostic {
                code: Code::TooManyErrors,
                message: "too many errors; the reader stops here".to_owned(),
                span,
            });
            return;
        }
        self.diags.push(Diagnostic {
            code,
            message: message.into(),
            span,
        });
        if code == Code::NestingTooDeep {
            // Past the nesting limit nothing more is worth reading: every further token would be
            // deeper still, and the parser refuses the file anyway.
            self.halted = true;
        }
    }

    fn push_tok(&mut self, kind: TokenKind, m: Mark) -> usize {
        let span = self.span_from(m);
        self.push_tok_span(kind, span)
    }

    fn push_tok_span(&mut self, kind: TokenKind, span: Span) -> usize {
        let is_doc = matches!(kind, TokenKind::DocComment(_));
        if !is_doc {
            self.track_attr(&kind);
        }
        self.out.push(Token { kind, span });
        let index = self.out.len() - 1;
        if !is_doc {
            self.last_sig = Some(index);
            self.closed_prompt_body = false;
        }
        index
    }

    /// Follows an attribute at the start of a line through its name and arguments; any other
    /// token ends it. Called before `kind` becomes the previous token.
    fn track_attr(&mut self, kind: &TokenKind) {
        let depth = self.stack.len();
        self.attr = match (self.attr, kind) {
            (Some(Attr::At), TokenKind::Ident(_) | TokenKind::Keyword(_)) => Some(Attr::Named),
            (Some(Attr::Named), TokenKind::LParen) => Some(Attr::Args(depth)),
            (Some(Attr::Args(outer)), TokenKind::RParen) if depth == outer => Some(Attr::Named),
            (Some(Attr::Args(outer)), _) => Some(Attr::Args(outer)),
            (_, TokenKind::At) if self.at_stmt_start() => Some(Attr::At),
            _ => None,
        };
    }

    fn prev_kind(&self) -> Option<&TokenKind> {
        self.last_sig.and_then(|i| self.out.get(i)).map(|t| &t.kind)
    }

    // ---- frames ----

    fn push_delim(&mut self, delim: Delim, open: Mark) {
        self.stack.push(Frame::Delim { delim, open });
        self.nesting += 1;
        self.check_nesting(open);
    }

    fn check_nesting(&mut self, at: Mark) {
        if self.nesting > self.opts.max_nesting {
            let span = Self::point_span(at);
            let message = format!(
                "brackets, blocks and interpolations nest deeper than {}",
                self.opts.max_nesting
            );
            self.report(Code::NestingTooDeep, message, span);
        }
    }

    fn pop_frame(&mut self) -> Option<Frame> {
        let frame = self.stack.pop()?;
        match &frame {
            Frame::Delim { .. } => self.nesting = self.nesting.saturating_sub(1),
            Frame::Interp { .. } => {
                self.nesting = self.nesting.saturating_sub(1);
                self.interp_depth = self.interp_depth.saturating_sub(1);
            }
            Frame::Str(_) => {}
        }
        let len = self.stack.len();
        if self.closure_params.is_some_and(|d| d > len) {
            self.closure_params = None;
        }
        while self.pendings.last().is_some_and(|p| p.depth > len) {
            self.pendings.pop();
        }
        while self.pats.last().is_some_and(|p| p.depth > len) {
            self.pats.pop();
        }
        while self.angles.last().is_some_and(|d| *d > len) {
            self.angles.pop();
        }
        Some(frame)
    }
}
