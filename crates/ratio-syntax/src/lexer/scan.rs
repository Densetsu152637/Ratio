//! Lookahead over the unread text: the character classes and the small scans (trivia,
//! a parameter list, a record body) the reader uses to decide what a token or a brace is.

use crate::token::{Keyword, TokenKind};

pub(super) fn is_ident_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

pub(super) fn is_ident_continue(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Skips whitespace and `//` comments (a doc comment is skipped too).
///
/// This lookahead uses `trim_start`, which skips all Unicode whitespace (a no-break space, a lone
/// carriage return), while code mode accepts only spaces, tabs and line ends. That is harmless:
/// any other whitespace character is reported as an error when the reader reaches it, so the
/// lookahead can differ from the reader only on a source that is refused anyway, where the guess
/// it informs (a brace kind, a contextual keyword) no longer matters.
pub(super) fn skip_trivia(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        if s.starts_with("//") {
            s = match s.find('\n') {
                Some(i) => s.get(i..).unwrap_or(""),
                None => "",
            };
        } else {
            return s;
        }
    }
}

pub(super) fn starts_with_word(s: &str, word: &str) -> bool {
    s.strip_prefix(word)
        .is_some_and(|rest| !rest.chars().next().is_some_and(is_ident_continue))
}

/// `name (` after the word `tool`: a tool declaration's name and parameter list (R-HL/S1).
pub(super) fn tool_head_ahead(s: &str) -> bool {
    if !s.starts_with(is_ident_start) {
        return false;
    }
    let len = s.chars().take_while(|c| is_ident_continue(*c)).count();
    skip_trivia(s.get(len..).unwrap_or("")).starts_with('(')
}

/// `before (` or `dominates (` next: an obligation's head (R-HL/R6).
pub(super) fn obligation_head_ahead(s: &str) -> bool {
    let len = s.chars().take_while(|c| is_ident_continue(*c)).count();
    let word = s.get(..len).unwrap_or("");
    matches!(word, "before" | "dominates")
        && skip_trivia(s.get(len..).unwrap_or("")).starts_with('(')
}

/// `name :` (a parameter) as opposed to a type.
pub(super) fn named_param(s: &str) -> bool {
    if !s.starts_with(is_ident_start) {
        return false;
    }
    let len = s.chars().take_while(|c| is_ident_continue(*c)).count();
    let after = skip_trivia(s.get(len..).unwrap_or(""));
    after.starts_with(':') && !after.starts_with("::")
}

/// After `fn()` that follows a `:`: whether it is a function expression (`a: fn() {}`,
/// `a: fn() -> T { x }`) rather than a function type (`a: fn() -> T`). It is an expression when a
/// `{` comes next, or after the result type. Looks ahead a bounded distance, on the same line.
pub(super) fn fn_expr_ahead(after_paren: &str) -> bool {
    let s = skip_trivia(after_paren);
    if s.starts_with('{') {
        return true;
    }
    let Some(ty) = s.strip_prefix("->") else {
        return false;
    };
    let bytes = ty.as_bytes();
    let mut depth = 0usize;
    // The last byte that was not a space; `~` stands for an arrow.
    let mut prev = b'~';
    let window = bytes.get(..512).unwrap_or(bytes);
    let mut i = 0;
    while let Some(&c) = window.get(i) {
        match c {
            b'-' if bytes.get(i + 1) == Some(&b'>') => {
                i += 1;
                prev = b'~';
            }
            b'{' if depth == 0 && (prev.is_ascii_alphanumeric() || b"_>])?}".contains(&prev)) => {
                return true;
            }
            b'(' | b'[' | b'<' | b'{' => {
                depth += 1;
                prev = c;
            }
            b')' | b']' | b'}' | b'>' => {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
                prev = c;
            }
            b',' | b'=' | b';' | b'\n' | b'/' if depth == 0 => return false,
            b' ' | b'\t' | b'\r' => {}
            _ => prev = c,
        }
        i += 1;
    }
    false
}

/// Rule 1 of the disambiguation rules: a record starts with `}`, `..`, or a name followed by `:`
/// or `,` (a field name may carry a `?` in a record type). `@` starts an attribute on a field.
pub(super) fn looks_like_record(after_brace: &str) -> bool {
    let s = skip_trivia(after_brace);
    if s.starts_with('}') || s.starts_with("..") || s.starts_with('@') {
        return true;
    }
    if !s.starts_with(is_ident_start) {
        return false;
    }
    let len = s.chars().take_while(|c| is_ident_continue(*c)).count();
    let after = skip_trivia(s.get(len..).unwrap_or(""));
    let after = after.strip_prefix('?').unwrap_or(after);
    after.starts_with(',') || (after.starts_with(':') && !after.starts_with("::"))
}

/// A type name: an identifier spelled `UpperCamel` (the last part of `a.B` too).
pub(super) fn is_type_name(kind: &TokenKind) -> bool {
    matches!(kind, TokenKind::Ident(name) if name.starts_with(|c: char| c.is_ascii_uppercase()))
}

/// Whether a token at the end of a line can end a statement (condition 2).
pub(super) fn ends_statement(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident(_)
            | TokenKind::Int(_)
            | TokenKind::Quantity(_)
            | TokenKind::Float(_)
            | TokenKind::Duration(_)
            | TokenKind::Money(_)
            | TokenKind::StringEnd
            | TokenKind::RawString { .. }
            | TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
            | TokenKind::Question
            | TokenKind::Keyword(
                Keyword::Break
                    | Keyword::Continue
                    | Keyword::Return
                    | Keyword::None
                    | Keyword::True
                    | Keyword::False
            )
    )
}

/// Operators and separators (not the delimiters, which change the frame stack).
pub(super) fn operator(rest: &str) -> Option<(usize, TokenKind)> {
    use TokenKind as T;
    let mut bytes = rest.bytes();
    let a = bytes.next()?;
    let b = bytes.next();
    let c = bytes.next();
    Some(match (a, b, c) {
        (b'.', Some(b'.'), Some(b'=')) => (3, T::DotDotEq),
        (b'.', Some(b'.'), _) => (2, T::DotDot),
        (b'.', _, _) => (1, T::Dot),
        (b':', Some(b':'), _) => (2, T::ColonColon),
        (b':', _, _) => (1, T::Colon),
        (b'?', Some(b'.'), _) => (2, T::QuestionDot),
        (b'?', Some(b'?'), _) => (2, T::QuestionQuestion),
        (b'?', _, _) => (1, T::Question),
        (b'-', Some(b'>'), _) => (2, T::Arrow),
        (b'-', Some(b'='), _) => (2, T::MinusEq),
        (b'-', _, _) => (1, T::Minus),
        (b'=', Some(b'='), _) => (2, T::EqEq),
        (b'=', Some(b'>'), _) => (2, T::FatArrow),
        (b'=', _, _) => (1, T::Eq),
        (b'!', Some(b'='), _) => (2, T::NotEq),
        (b'<', Some(b'='), _) => (2, T::Le),
        (b'<', _, _) => (1, T::Lt),
        (b'>', Some(b'='), _) => (2, T::Ge),
        (b'>', _, _) => (1, T::Gt),
        (b'+', Some(b'='), _) => (2, T::PlusEq),
        (b'+', _, _) => (1, T::Plus),
        (b'*', Some(b'='), _) => (2, T::StarEq),
        (b'*', _, _) => (1, T::Star),
        (b'/', Some(b'='), _) => (2, T::SlashEq),
        (b'/', _, _) => (1, T::Slash),
        (b'%', _, _) => (1, T::Percent),
        (b'|', Some(b'|'), _) => (2, T::PipePipe),
        (b'|', Some(b'>'), _) => (2, T::PipeGt),
        (b'|', _, _) => (1, T::Pipe),
        (b',', _, _) => (1, T::Comma),
        (b';', _, _) => (1, T::Semi { inserted: false }),
        (b'@', _, _) => (1, T::At),
        _ => return None,
    })
}
