//! Strings: the string mode's steps, escapes, interpolations and the cooking (dedent) of
//! long string text.

use super::{Frame, Item, Lexer, Mark, StrFrame, Text};
use crate::diag::Code;
use crate::token::TokenKind;

#[derive(Clone, Copy)]
enum Cell {
    /// A character of the text piece with this index, and whether an escape produced it.
    Ch(usize, char, bool),
    Interp,
}

fn is_indent(cell: &Cell) -> bool {
    matches!(cell, Cell::Ch(_, ' ' | '\t', false))
}

fn is_line_break(cell: &Cell) -> bool {
    matches!(cell, Cell::Ch(_, '\n', false))
}

fn is_blank(line: &[Cell]) -> bool {
    line.iter().all(is_indent)
}

fn indent_of(line: &[Cell]) -> usize {
    line.iter().take_while(|cell| is_indent(cell)).count()
}

/// The text of every run of a string, with escapes already decoded; a long string is dedented.
fn cook(sf: &StrFrame) -> Vec<String> {
    if !sf.long {
        return sf
            .texts
            .iter()
            .map(|text| text.chars.iter().map(|(c, _)| *c).collect())
            .collect();
    }
    let mut cells = Vec::new();
    for item in &sf.items {
        match item {
            Item::Text(index) => {
                if let Some(text) = sf.texts.get(*index) {
                    for (c, escaped) in &text.chars {
                        cells.push(Cell::Ch(*index, *c, *escaped));
                    }
                }
            }
            Item::Interp => cells.push(Cell::Interp),
        }
    }
    let mut cooked = vec![String::new(); sf.texts.len()];
    for cell in dedent_cells(cells) {
        match cell {
            Cell::Ch(index, c, _) => {
                if let Some(text) = cooked.get_mut(index) {
                    text.push(c);
                }
            }
            Cell::Interp => {}
        }
    }
    cooked
}

/// Long-string dedent: the first and last lines are removed when blank, then the common
/// indentation of the other non-blank lines (an interpolation makes its line non-blank) is
/// stripped. Only literal spaces and tabs count as indentation, and only literal line feeds
/// split lines.
fn dedent_cells(cells: Vec<Cell>) -> Vec<Cell> {
    let mut lines: Vec<Vec<Cell>> = vec![Vec::new()];
    let mut breaks: Vec<Cell> = Vec::new();
    for cell in cells {
        if is_line_break(&cell) {
            breaks.push(cell);
            lines.push(Vec::new());
        } else if let Some(last) = lines.last_mut() {
            last.push(cell);
        }
    }
    let original = lines.len();
    if original >= 2 && lines.first().is_some_and(|line| is_blank(line)) {
        let _ = lines.remove(0);
        let _ = breaks.remove(0);
    }
    if original >= 2 && lines.last().is_some_and(|line| is_blank(line)) {
        let _ = lines.pop();
        let _ = breaks.pop();
    }
    let common = lines
        .iter()
        .filter(|line| !is_blank(line))
        .map(|line| indent_of(line))
        .min()
        .unwrap_or(0);
    for line in &mut lines {
        let strip = indent_of(line).min(common);
        *line = line.split_off(strip);
    }
    let mut out = Vec::new();
    let mut breaks = breaks.into_iter();
    for line in lines {
        out.extend(line);
        if let Some(line_break) = breaks.next() {
            out.push(line_break);
        }
    }
    out
}

impl Lexer<'_> {
    pub(super) fn open_string(&mut self, raw: bool) {
        let m = self.mark();
        if raw {
            self.bump();
        }
        let long = self.rest().starts_with("\"\"\"");
        let quotes = if long { 3 } else { 1 };
        for _ in 0..quotes {
            self.bump();
        }
        if !raw {
            self.push_tok(TokenKind::StringStart { long }, m);
            if !long {
                self.short_open += 1;
            }
        }
        self.stack.push(Frame::Str(StrFrame {
            long,
            raw,
            start: m,
            items: Vec::new(),
            texts: Vec::new(),
            raw_chars: Vec::new(),
        }));
    }

    /// Reads string text until the string closes or an interpolation opens.
    pub(super) fn string_step(&mut self) {
        let Some(Frame::Str(mut sf)) = self.stack.pop() else {
            return;
        };
        let mut buf: Vec<(char, bool)> = Vec::new();
        let tm = self.mark();
        let string_start = sf.start;
        loop {
            let Some(c) = self.peek() else {
                self.flush_text(&mut sf, &mut buf, tm);
                self.finish_string(sf, None);
                self.unterminated_string_error(string_start);
                return;
            };
            match c {
                '"' if sf.long => {
                    if self.rest().starts_with("\"\"\"") {
                        self.flush_text(&mut sf, &mut buf, tm);
                        let close = self.mark();
                        for _ in 0..3 {
                            self.bump();
                        }
                        self.finish_string(sf, Some(close));
                        return;
                    }
                    self.bump();
                    buf.push(('"', false));
                }
                '"' => {
                    self.flush_text(&mut sf, &mut buf, tm);
                    let close = self.mark();
                    self.bump();
                    self.finish_string(sf, Some(close));
                    return;
                }
                '\\' if !sf.raw => self.escape(&mut buf),
                '{' if !sf.raw => {
                    self.flush_text(&mut sf, &mut buf, tm);
                    self.open_interpolation(sf);
                    return;
                }
                '}' if !sf.raw => {
                    self.lone_close_brace();
                    buf.push(('}', false));
                }
                '\n' | '\r' if self.line_break_here() => {
                    let Some(open) = self.string_line_break(sf, &mut buf, tm, string_start) else {
                        return;
                    };
                    sf = open;
                }
                '\r' => self.bare_carriage_return(),
                other => {
                    self.bump();
                    buf.push((other, false));
                }
            }
        }
    }

    /// A line break in string text: part of a long string, an error ending a short one. Returns
    /// the string while it is still open.
    fn string_line_break(
        &mut self,
        mut sf: StrFrame,
        buf: &mut Vec<(char, bool)>,
        text_mark: Mark,
        string_start: Mark,
    ) -> Option<StrFrame> {
        if sf.long {
            let two = self.rest().starts_with("\r\n");
            self.bump();
            if two {
                self.bump();
            }
            buf.push(('\n', false));
            return Some(sf);
        }
        self.flush_text(&mut sf, buf, text_mark);
        self.finish_string(sf, None);
        self.unterminated_string_error(string_start);
        None
    }

    /// A `{` in string text: pushes the string back with an interpolation frame above it.
    fn open_interpolation(&mut self, mut sf: StrFrame) {
        let open = self.mark();
        self.bump();
        let span = self.span_from(open);
        self.push_tok_span(TokenKind::InterpStart, span);
        sf.items.push(Item::Interp);
        self.stack.push(Frame::Str(sf));
        self.stack.push(Frame::Interp { open });
        self.interp_depth += 1;
        self.nesting += 1;
        if self.interp_depth > self.opts.max_interpolation_depth {
            let message = format!(
                "interpolations nest deeper than {}",
                self.opts.max_interpolation_depth
            );
            self.report(Code::InterpolationTooDeep, message, span);
        }
        self.check_nesting(open);
    }

    /// A `}` in string text outside an interpolation: reported, and kept as text by the caller.
    fn lone_close_brace(&mut self) {
        let at = self.mark();
        self.bump();
        let span = self.span_from(at);
        self.report(
            Code::LoneCloseBrace,
            "a lone `}` in a string; write `\\}`",
            span,
        );
    }

    /// A carriage return not followed by a line feed: reported and dropped.
    fn bare_carriage_return(&mut self) {
        let at = self.mark();
        self.bump();
        let span = self.span_from(at);
        self.report(
            Code::BareCarriageReturn,
            "a carriage return must be followed by a line feed",
            span,
        );
    }

    fn unterminated_string_error(&mut self, start: Mark) {
        let span = Self::point_span(start);
        self.report(
            Code::UnterminatedString,
            "the string is not closed before the end of the line or of the source",
            span,
        );
    }

    /// Ends a run of text: emits its token (the cooked text is filled in when the string ends).
    fn flush_text(&mut self, sf: &mut StrFrame, buf: &mut Vec<(char, bool)>, from: Mark) {
        if sf.raw {
            sf.raw_chars.append(buf);
            return;
        }
        if self.pos > from.off {
            let token = self.push_tok(TokenKind::StringText(String::new()), from);
            sf.texts.push(Text {
                token,
                chars: std::mem::take(buf),
            });
            sf.items.push(Item::Text(sf.texts.len() - 1));
        }
        buf.clear();
    }

    fn escape(&mut self, buf: &mut Vec<(char, bool)>) {
        let at = self.mark();
        self.bump();
        let Some(c) = self.peek() else {
            let span = self.span_from(at);
            self.report(Code::InvalidEscape, "a `\\` at the end of the source", span);
            return;
        };
        let simple = match c {
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            '\\' | '"' | '{' | '}' => Some(c),
            _ => None,
        };
        if let Some(decoded) = simple {
            self.bump();
            buf.push((decoded, true));
        } else if c == 'u' {
            self.bump();
            self.unicode_escape(at, buf);
        } else if self.line_break_here() || c == '\r' {
            let span = self.span_from(at);
            self.report(
                Code::InvalidEscape,
                "a `\\` at the end of a line (there are no line continuations)",
                span,
            );
        } else {
            self.bump();
            let span = self.span_from(at);
            let message = format!("unknown escape `\\{}`", c.escape_debug());
            self.report(Code::InvalidEscape, message, span);
        }
    }

    /// `\u{hex}` after the `\u`.
    fn unicode_escape(&mut self, at: Mark, buf: &mut Vec<(char, bool)>) {
        if self.peek() != Some('{') {
            let span = self.span_from(at);
            self.report(
                Code::InvalidEscape,
                "a unicode escape is written `\\u{41}`",
                span,
            );
            return;
        }
        self.bump();
        let mut value: u32 = 0;
        let mut count = 0usize;
        let mut too_big = false;
        while let Some(digit) = self.peek().and_then(|c| c.to_digit(16)) {
            self.bump();
            count += 1;
            value = match value.checked_mul(16).and_then(|v| v.checked_add(digit)) {
                Some(v) if v <= 0x0010_FFFF => v,
                _ => {
                    too_big = true;
                    0
                }
            };
        }
        let closed = self.peek() == Some('}');
        if closed {
            self.bump();
        }
        let decoded = if count == 0 || too_big || !closed {
            None
        } else {
            char::from_u32(value)
        };
        if let Some(c) = decoded {
            buf.push((c, true));
        } else {
            let span = self.span_from(at);
            self.report(
                Code::InvalidEscape,
                "a unicode escape needs hex digits naming a scalar value, as in `\\u{41}`",
                span,
            );
        }
    }

    /// Closes a string: cooks its text, then emits the closing token. `close` is `None` when the
    /// string ends without its quote (an unterminated string).
    #[allow(
        clippy::needless_pass_by_value,
        reason = "the frame is popped off the stack and ends here"
    )]
    pub(super) fn finish_string(&mut self, sf: StrFrame, close: Option<Mark>) {
        if !sf.long && !sf.raw {
            self.short_open = self.short_open.saturating_sub(1);
        }
        if sf.raw {
            let cells: Vec<Cell> = sf
                .raw_chars
                .iter()
                .map(|(c, escaped)| Cell::Ch(0, *c, *escaped))
                .collect();
            let kept = if sf.long { dedent_cells(cells) } else { cells };
            let text: String = kept
                .iter()
                .filter_map(|cell| match cell {
                    Cell::Ch(_, c, _) => Some(*c),
                    Cell::Interp => None,
                })
                .collect();
            self.push_tok(
                TokenKind::RawString {
                    text,
                    long: sf.long,
                },
                sf.start,
            );
            return;
        }
        let cooked = cook(&sf);
        for (text, cooked) in sf.texts.iter().zip(cooked) {
            if let Some(token) = self.out.get_mut(text.token) {
                token.kind = TokenKind::StringText(cooked);
            }
        }
        let at = close.unwrap_or_else(|| self.mark());
        self.push_tok(TokenKind::StringEnd, at);
    }
}
