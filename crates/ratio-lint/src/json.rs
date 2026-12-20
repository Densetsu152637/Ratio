//! A strict, small JSON reader for `ratio-lint.json`: bounded depth, no duplicate keys, no
//! trailing text. Source of a package is hostile, and so is its configuration.

/// A JSON value. Numbers keep their written text.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Json {
    Null,
    Bool(bool),
    Num(String),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(String, Json)>),
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    max_depth: usize,
}

/// Reads one JSON value from `text`, nested at most `max_depth` levels deep.
pub(crate) fn parse(text: &str, max_depth: usize) -> Result<Json, String> {
    let mut r = Reader {
        bytes: text.as_bytes(),
        at: 0,
        max_depth,
    };
    r.space();
    let value = r.value(1)?;
    r.space();
    if r.at != r.bytes.len() {
        return Err(r.fail("text after the value"));
    }
    Ok(value)
}

impl Reader<'_> {
    fn fail(&self, what: &str) -> String {
        format!("{what} (at byte {})", self.at)
    }

    fn space(&mut self) {
        while self
            .bytes
            .get(self.at)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.at) == Some(&byte) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn word(&mut self, word: &str) -> bool {
        if self
            .bytes
            .get(self.at..)
            .is_some_and(|rest| rest.starts_with(word.as_bytes()))
        {
            self.at += word.len();
            true
        } else {
            false
        }
    }

    fn value(&mut self, depth: usize) -> Result<Json, String> {
        let next = self.bytes.get(self.at).copied();
        // Depth counts containers: `[[1]]` is two levels deep, the scalar inside adds none.
        if matches!(next, Some(b'{' | b'[')) && depth > self.max_depth {
            return Err(self.fail("nested too deeply"));
        }
        match next {
            Some(b'{') => self.object(depth),
            Some(b'[') => self.array(depth),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(b't') if self.word("true") => Ok(Json::Bool(true)),
            Some(b'f') if self.word("false") => Ok(Json::Bool(false)),
            Some(b'n') if self.word("null") => Ok(Json::Null),
            _ => Err(self.fail("not a JSON value")),
        }
    }

    fn number(&mut self) -> Result<Json, String> {
        let start = self.at;
        self.eat(b'-');
        let digits = self.at;
        while self.bytes.get(self.at).is_some_and(u8::is_ascii_digit) {
            self.at += 1;
        }
        if self.at == digits {
            return Err(self.fail("a number needs digits"));
        }
        if self.bytes.get(digits) == Some(&b'0') && self.at - digits > 1 {
            return Err(self.fail("a number with a leading zero"));
        }
        let text = self
            .bytes
            .get(start..self.at)
            .and_then(|digits| std::str::from_utf8(digits).ok())
            .unwrap_or("0");
        Ok(Json::Num(text.to_owned()))
    }

    fn string(&mut self) -> Result<String, String> {
        self.eat(b'"');
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.at) else {
                return Err(self.fail("a string is not closed"));
            };
            match b {
                b'"' => {
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.at += 1;
                    let Some(&esc) = self.bytes.get(self.at) else {
                        return Err(self.fail("a string is not closed"));
                    };
                    self.at += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.at..self.at + 4)
                                .and_then(|h| std::str::from_utf8(h).ok())
                                .and_then(|h| u32::from_str_radix(h, 16).ok())
                                .and_then(char::from_u32);
                            let Some(c) = hex else {
                                return Err(self.fail("a bad \\u escape"));
                            };
                            self.at += 4;
                            out.push(c);
                        }
                        _ => return Err(self.fail("an unknown escape")),
                    }
                }
                0..=0x1f => return Err(self.fail("a control character in a string")),
                _ => {
                    // Copy one UTF-8 character (the text is a `&str`, so it is well formed).
                    let rest = self
                        .bytes
                        .get(self.at..)
                        .and_then(|tail| std::str::from_utf8(tail).ok())
                        .unwrap_or("");
                    let Some(c) = rest.chars().next() else {
                        return Err(self.fail("a string is not closed"));
                    };
                    out.push(c);
                    self.at += c.len_utf8();
                }
            }
        }
    }

    fn array(&mut self, depth: usize) -> Result<Json, String> {
        self.eat(b'[');
        let mut items = Vec::new();
        self.space();
        if self.eat(b']') {
            return Ok(Json::Arr(items));
        }
        loop {
            self.space();
            items.push(self.value(depth + 1)?);
            self.space();
            if self.eat(b',') {
                continue;
            }
            if self.eat(b']') {
                return Ok(Json::Arr(items));
            }
            return Err(self.fail("expected `,` or `]`"));
        }
    }

    fn object(&mut self, depth: usize) -> Result<Json, String> {
        self.eat(b'{');
        let mut fields: Vec<(String, Json)> = Vec::new();
        self.space();
        if self.eat(b'}') {
            return Ok(Json::Obj(fields));
        }
        loop {
            self.space();
            if self.bytes.get(self.at) != Some(&b'"') {
                return Err(self.fail("expected a key"));
            }
            let key = self.string()?;
            if fields.iter().any(|(k, _)| *k == key) {
                return Err(self.fail(&format!("the key `{key}` is given twice")));
            }
            self.space();
            if !self.eat(b':') {
                return Err(self.fail("expected `:`"));
            }
            self.space();
            fields.push((key, self.value(depth + 1)?));
            self.space();
            if self.eat(b',') {
                continue;
            }
            if self.eat(b'}') {
                return Ok(Json::Obj(fields));
            }
            return Err(self.fail("expected `,` or `}`"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_values_and_refuses_duplicates_and_depth() {
        let v = parse(r#"{"a": [1, true, null, "x\n"], "b": {}}"#, 8).unwrap();
        assert!(matches!(v, Json::Obj(ref f) if f.len() == 2));
        assert!(parse(r#"{"a": 1, "a": 2}"#, 8).is_err());
        assert!(parse("[[[[1]]]]", 3).is_err());
        assert!(parse("[[[[1]]]]", 4).is_ok());
        assert!(parse("1 2", 8).is_err());
        assert!(parse("01", 8).is_err());
        assert!(parse("\"abc", 8).is_err());
    }
}
