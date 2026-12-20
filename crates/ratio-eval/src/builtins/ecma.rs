//! The front end of `json.validate`'s `pattern`: chapter 03's `@pattern` subset (the common
//! subset of ECMAScript and the `re` syntax) read as ECMAScript reads it, then handed to the
//! `re` engine ([`crate::re`]).
//!
//! `ratio_check::regex_problem` refuses everything outside the subset. Inside it, the two
//! syntaxes still differ in a few places, which are either rewritten to what ECMAScript means
//! or refused, never left to differ silently:
//!
//! - `.` is any character but `\n`, `\r`, U+2028 and U+2029 (the `re` engine's `.` excludes
//!   only `\n`);
//! - `\d`, `\w` are ASCII (the `re` engine's are Unicode), and `\s` is ECMAScript's white space
//!   (including U+FEFF, excluding U+0085);
//! - `\D`, `\W`, `\S` are rewritten outside classes and refused inside them;
//! - `\\b` and `\\B` are refused (the `re` engine's word characters are Unicode);
//! - a class that starts with `]` or `^]` is refused (`[]x]` and `[^]` mean different things);
//! - a character outside the basic plane counts as one character, as ECMAScript's `u` flag
//!   reads it (without the flag it would be two).

/// ECMAScript's `\s`, as the members of a class.
const SPACE: &str = "\t\n\u{b}\u{c}\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";

/// The pattern as the `re` engine reads it, with the meaning ECMAScript gives it.
///
/// # Errors
///
/// Why the pattern is outside the subset or differs in meaning and is refused.
pub(super) fn to_re(pattern: &str) -> Result<String, String> {
    if let Some(why) = ratio_check::regex_problem(pattern) {
        return Err(why);
    }
    let mut t = Translation {
        chars: pattern.chars().collect(),
        i: 0,
        out: String::with_capacity(pattern.len() + 16),
        in_class: false,
        after_perl: false,
        first: false,
    };
    while let Some(c) = t.chars.get(t.i).copied() {
        t.i += 1;
        if c == '\\' {
            t.escape()?;
        } else if t.in_class {
            t.class_char(c)?;
        } else {
            t.plain_char(c)?;
        }
    }
    Ok(t.out)
}

/// A pattern being rewritten.
struct Translation {
    chars: Vec<char>,
    /// The next character to read.
    i: usize,
    out: String,
    in_class: bool,
    /// Inside a class: the last item was a `\d`, `\w` or `\s`.
    after_perl: bool,
    /// Inside a class: nothing came before the first item.
    first: bool,
}

impl Translation {
    /// The escape after a `\`.
    fn escape(&mut self) -> Result<(), String> {
        let Some(&e) = self.chars.get(self.i) else {
            return Err("a trailing `\\`".to_owned());
        };
        self.i += 1;
        let (outside, inside): (String, Option<&str>) = match e {
            'd' => ("[0-9]".to_owned(), Some("0-9")),
            'D' => ("[^0-9]".to_owned(), None),
            'w' => ("[A-Za-z0-9_]".to_owned(), Some("A-Za-z0-9_")),
            'W' => ("[^A-Za-z0-9_]".to_owned(), None),
            's' => (format!("[{SPACE}]"), Some(SPACE)),
            'S' => (format!("[^{SPACE}]"), None),
            'b' | 'B' => return Err("`\\b` and `\\B` are not supported".to_owned()),
            _ => {
                self.first = false;
                self.after_perl = false;
                self.out.push('\\');
                self.out.push(e);
                return Ok(());
            }
        };
        if self.in_class {
            self.first = false;
            self.after_perl = matches!(e, 'd' | 'w' | 's');
            match inside {
                Some(s) => self.out.push_str(s),
                None => return Err(format!("`\\{e}` inside a class is not supported")),
            }
        } else {
            self.out.push_str(&outside);
        }
        Ok(())
    }

    /// A character inside a class.
    fn class_char(&mut self, c: char) -> Result<(), String> {
        let was_first = std::mem::replace(&mut self.first, false);
        let was_perl = std::mem::replace(&mut self.after_perl, false);
        match c {
            ']' => {
                self.in_class = false;
                self.out.push(c);
            }
            // Literal in ECMAScript, set operations and nested classes in the `re` syntax.
            '&' | '~' | '[' => {
                self.out.push('\\');
                self.out.push(c);
            }
            '-' => {
                let next = self.chars.get(self.i).copied();
                let perl_next = next == Some('\\')
                    && self
                        .chars
                        .get(self.i + 1)
                        .is_some_and(|n| matches!(n, 'd' | 'D' | 'w' | 'W' | 's' | 'S'));
                if next == Some('-') {
                    return Err("`--` in a class is not supported".to_owned());
                }
                if (was_perl && next != Some(']')) || (perl_next && !was_first) {
                    return Err("a `-` next to `\\d`, `\\w` or `\\s` is not supported".to_owned());
                }
                self.out.push('-');
            }
            other => self.out.push(other),
        }
        Ok(())
    }

    /// A character outside a class.
    fn plain_char(&mut self, c: char) -> Result<(), String> {
        match c {
            '[' => {
                self.in_class = true;
                self.first = true;
                self.out.push('[');
                if self.chars.get(self.i) == Some(&'^') {
                    self.out.push('^');
                    self.i += 1;
                }
                if self.chars.get(self.i) == Some(&']') {
                    return Err("a class that starts with `]` is not supported".to_owned());
                }
            }
            '.' => self.out.push_str("[^\n\r\u{2028}\u{2029}]"),
            other => self.out.push(other),
        }
        Ok(())
    }
}
