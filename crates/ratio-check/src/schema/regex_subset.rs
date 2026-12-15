//! The subset of regular expressions a schema validator and the standard library both read.

/// Why `p` is not a regular expression a schema validator and the standard library's `re`
/// both read, if it is not: the conservative common subset of ECMAScript and RE2 syntax
/// (alternation, groups including `(?:`, classes with ranges, the quantifiers `*`, `+`, `?`
/// and `{m}`, `{m,}`, `{m,n}`, anchors and `\`-escapes of punctuation and the classes `d`,
/// `w`, `s`, `D`, `W`, `S`, `n`, `r`, `t`; not `\b` and `\B`, whose word characters differ). Anything else (look-around,
/// back-references, named groups, an unbalanced bracket, a quantifier with nothing to repeat)
/// is refused rather than guessed.
#[must_use]
pub fn regex_problem(p: &str) -> Option<String> {
    let mut scan = Scan {
        chars: p.chars().collect(),
        i: 0,
        depth: 0,
        atom: false,
    };
    while scan.i < scan.chars.len() {
        if let Err(why) = scan.token() {
            return Some(why);
        }
    }
    (scan.depth > 0).then(|| "a `(` is not closed".to_owned())
}

/// The scanner's position: the pattern's characters, the next one, the open groups and whether
/// the last item can take a quantifier.
struct Scan {
    chars: Vec<char>,
    i: usize,
    depth: usize,
    atom: bool,
}

impl Scan {
    /// Scans the token at the position, or says why the pattern is refused.
    fn token(&mut self) -> Result<(), String> {
        let c = self.chars[self.i];
        match c {
            '\\' => self.escape(),
            '(' => self.open_group(),
            ')' => self.close_group(),
            '[' => self.class(),
            ']' => Err("a `]` opens no class (escape it as `\\]`)".to_owned()),
            '*' | '+' | '?' => self.quantifier(c),
            '{' => self.repetition(),
            '}' => Err("a `}` closes no repetition (escape it as `\\}`)".to_owned()),
            '|' | '^' | '$' => {
                self.atom = false;
                self.i += 1;
                Ok(())
            }
            _ => {
                self.atom = true;
                self.i += 1;
                Ok(())
            }
        }
    }

    /// Whether the escape at `at` (a backslash) is one both dialects read.
    fn check_escape(&self, at: usize) -> Result<(), String> {
        let Some(&e) = self.chars.get(at + 1) else {
            return Err("it ends with `\\`".to_owned());
        };
        if !(e.is_ascii_punctuation() || "dwsDWSnrt".contains(e)) {
            return Err(format!("`\\{e}` is not an escape both dialects read"));
        }
        Ok(())
    }

    fn escape(&mut self) -> Result<(), String> {
        self.check_escape(self.i)?;
        self.atom = true;
        self.i += 2;
        Ok(())
    }

    /// `(` or `(?:`.
    fn open_group(&mut self) -> Result<(), String> {
        if self.chars.get(self.i + 1) == Some(&'?') {
            if self.chars.get(self.i + 2) != Some(&':') {
                return Err("only `(?:` groups are allowed".to_owned());
            }
            self.i += 3;
        } else {
            self.i += 1;
        }
        self.depth += 1;
        if self.depth > 64 {
            return Err("groups are nested too deeply".to_owned());
        }
        self.atom = false;
        Ok(())
    }

    fn close_group(&mut self) -> Result<(), String> {
        if self.depth == 0 {
            return Err("a `)` closes no group".to_owned());
        }
        self.depth -= 1;
        self.atom = true;
        self.i += 1;
        Ok(())
    }

    /// A character class `[...]`, with its escapes checked.
    fn class(&mut self) -> Result<(), String> {
        let mut j = self.i + 1;
        if self.chars.get(j) == Some(&'^') {
            j += 1;
        }
        let start = j;
        loop {
            match self.chars.get(j) {
                None => return Err("a `[` is not closed".to_owned()),
                Some(']') if j > start => break,
                Some('\\') => {
                    self.check_escape(j)?;
                    j += 2;
                }
                Some('[') => return Err("a `[` inside a class must be escaped".to_owned()),
                Some(_) => j += 1,
            }
        }
        self.atom = true;
        self.i = j + 1;
        Ok(())
    }

    /// `*`, `+` or `?` (`c`), with an optional lazy `?`.
    fn quantifier(&mut self, c: char) -> Result<(), String> {
        if !self.atom {
            return Err(format!("`{c}` has nothing to repeat"));
        }
        self.atom = false;
        self.i += 1;
        // A lazy quantifier.
        if self.chars.get(self.i) == Some(&'?') {
            self.i += 1;
        }
        Ok(())
    }

    /// A repetition `{m}`, `{m,}` or `{m,n}`.
    fn repetition(&mut self) -> Result<(), String> {
        if !self.atom {
            return Err("`{` has nothing to repeat (escape it as `\\{`)".to_owned());
        }
        let Some(close) = self.chars[self.i..].iter().position(|x| *x == '}') else {
            return Err("a `{` is not closed".to_owned());
        };
        let inner: String = self.chars[self.i + 1..self.i + close].iter().collect();
        let ok = match inner.split_once(',') {
            None => inner.parse::<u32>().is_ok(),
            Some((lo, "")) => lo.parse::<u32>().is_ok(),
            Some((lo, hi)) => match (lo.parse::<u32>(), hi.parse::<u32>()) {
                (Ok(lo), Ok(hi)) => lo <= hi,
                _ => false,
            },
        };
        if !ok {
            return Err(format!(
                "`{{{inner}}}` is not a repetition `{{m}}`, `{{m,}}` or `{{m,n}}`"
            ));
        }
        self.atom = false;
        self.i += close + 1;
        Ok(())
    }
}
