//! Iterative JSON text parsing for ordinary and refinement values.

use super::{MAX_JSON_DEPTH, MAX_REFINEMENT_JSON_BYTES};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::List;
use crate::value::{Fault, Json, Str, Value};

/// A container being read.
enum Open {
    Array(Vec<Value>),
    Object {
        entries: Vec<(Value, Value)>,
        seen: std::collections::HashMap<String, usize>,
        /// The key whose value is being read.
        key: Value,
    },
}

/// What the start of a value gave: the whole value, or a container still to fill.
enum Begun {
    Done(Value),
    Open(Open),
}

enum ParseMode {
    Legacy,
    Unique,
    Refinement,
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
    heap: &'a Heap,
    labels: Labels,
    mode: ParseMode,
}

/// Parses JSON text; every node carries `labels`. The error names the line and column.
pub(crate) fn parse(heap: &Heap, text: &str, labels: Labels) -> Result<Value, Fault> {
    parse_with_mode(heap, text, labels, ParseMode::Legacy)
}

/// Parses JSON for a schema where duplicate names would make the document ambiguous.
pub(crate) fn parse_unique(heap: &Heap, text: &str) -> Result<Value, Fault> {
    parse_with_mode(heap, text, Labels::NONE, ParseMode::Unique)
}

/// Parses a host refinement reply with no secrecy labels. Refuses text over 1 MiB,
/// duplicate decoded keys, and numbers that are not signed 64-bit integer tokens.
pub(crate) fn parse_refinement(text: &str) -> Result<Value, Fault> {
    if text.len() > MAX_REFINEMENT_JSON_BYTES {
        return Err(Fault::TooLarge("refinement JSON text"));
    }
    parse_with_mode(
        &Heap::with_limit(JSON_FROM_STR_HEAP),
        text,
        Labels::NONE,
        ParseMode::Refinement,
    )
}

fn parse_with_mode(
    heap: &Heap,
    text: &str,
    labels: Labels,
    mode: ParseMode,
) -> Result<Value, Fault> {
    crate::work::add(text.len() as u64);
    let mut p = Parser {
        s: text.as_bytes(),
        i: 0,
        heap,
        labels,
        mode,
    };
    p.ws();
    let v = p.value()?;
    p.ws();
    if p.i != p.s.len() {
        return Err(p.fail("text after the JSON value"));
    }
    Ok(v)
}

/// The heap a host-built `Json` value may take while it is read: an ordinary evaluation's
/// default heap (`Limits::default().heap`, 64 MiB).
pub const JSON_FROM_STR_HEAP: u64 = 64 * 1024 * 1024;

impl Value {
    /// A `Json` value read from JSON text, for a host (for example `eval.task`'s `raw`), by
    /// exactly `json.parse`'s rules: text of at most [`crate::MAX_STR_BYTES`] (16 MiB),
    /// nesting at most [`MAX_JSON_DEPTH`] (128), at most [`crate::MAX_ELEMS`] elements in an
    /// array or object, no text after the value, integers that fit `Int` as integers and
    /// every other number as a finite `Float` (one out of range is refused). The value is
    /// built on a heap of [`JSON_FROM_STR_HEAP`] bytes.
    ///
    /// **Trust and labels.** `Json` is untrusted by construction (chapter 03): a program can
    /// only read it through `json.decode::<T>`, which gives `Untrusted<T>`, so there is no
    /// trust to choose here. `labels` are its secrecy labels, given to every node, key and
    /// string as `json.parse` gives the text's: a host passes what its source rules label the
    /// data it read with (`Host::source_labels`; a secret file's contents are secret), or
    /// [`Labels::NONE`].
    ///
    /// # Errors
    ///
    /// [`Fault::TooLarge`] for text longer than 16 MiB; [`Fault::Invalid`] (naming the line and
    /// column) for text that is not one JSON value or passes a limit; [`Fault::Heap`] when it
    /// would take more than [`JSON_FROM_STR_HEAP`].
    pub fn json_from_str(text: &str, labels: Labels) -> Result<Value, Fault> {
        if text.len() > crate::value::MAX_STR_BYTES {
            return Err(Fault::TooLarge("JSON text"));
        }
        parse(&Heap::with_limit(JSON_FROM_STR_HEAP), text, labels)
    }
}

impl Parser<'_> {
    fn fail(&self, what: &str) -> Fault {
        let before = &self.s[..self.i.min(self.s.len())];
        let line = before.split(|b| *b == b'\n').count();
        let col = before.iter().rev().take_while(|b| **b != b'\n').count() + 1;
        Fault::Invalid(format!("invalid JSON at {line}:{col}: {what}"))
    }

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.s.get(self.i) {
            self.i += 1;
        }
    }

    fn node(&self, node: Json) -> Result<Value, Fault> {
        Ok(Value::new_json(self.heap, node)?.with_labels(self.labels))
    }

    fn lit(&mut self, word: &str, node: Json) -> Result<Value, Fault> {
        if self.s[self.i..].starts_with(word.as_bytes()) {
            self.i += word.len();
            self.node(node)
        } else {
            Err(self.fail("an unknown word"))
        }
    }

    /// A string, number or literal at the cursor (not a container).
    fn scalar(&mut self) -> Result<Value, Fault> {
        match self.s.get(self.i) {
            Some(b'n') => self.lit("null", Json::Null),
            Some(b't') => self.lit("true", Json::Bool(true)),
            Some(b'f') => self.lit("false", Json::Bool(false)),
            Some(b'"') => {
                let s = self.string()?;
                let s = Str::new(self.heap, s)?;
                self.node(Json::Str(s))
            }
            Some(b'-' | b'0'..=b'9') => self.number(),
            _ => Err(self.fail("expected a value")),
        }
    }

    /// Reads an object's next key and its `:`.
    fn key(&mut self) -> Result<Value, Fault> {
        self.ws();
        if self.s.get(self.i) != Some(&b'"') {
            return Err(self.fail("expected a key"));
        }
        let k = self.string()?;
        let k = Value::new_text(self.heap, k)?.with_labels(self.labels);
        self.ws();
        if self.s.get(self.i) != Some(&b':') {
            return Err(self.fail("expected `:`"));
        }
        self.i += 1;
        Ok(k)
    }

    /// One JSON value, with the nesting kept on an explicit stack (never the Rust stack), so
    /// a document nested as deep as the limit parses on any stack.
    fn value(&mut self) -> Result<Value, Fault> {
        let mut stack: Vec<Open> = Vec::new();
        let mut done: Option<Value> = None;
        loop {
            let Some(v) = done.take() else {
                match self.begin(stack.len())? {
                    Begun::Done(v) => done = Some(v),
                    Begun::Open(open) => stack.push(open),
                }
                continue;
            };
            // A value is complete: it belongs to the container being read, if any.
            if stack.is_empty() {
                return Ok(v);
            }
            done = self.feed(&mut stack, v)?;
        }
    }

    /// The start of a value at nesting `depth`: a finished scalar or empty container, or a
    /// container to fill.
    fn begin(&mut self, depth: usize) -> Result<Begun, Fault> {
        if depth >= MAX_JSON_DEPTH {
            return Err(self.fail("nested deeper than 128"));
        }
        self.ws();
        match self.s.get(self.i) {
            Some(b'[') => {
                self.i += 1;
                self.ws();
                if self.s.get(self.i) == Some(&b']') {
                    self.i += 1;
                    let list = List::from_vec(self.heap, Vec::new())?;
                    Ok(Begun::Done(self.node(Json::Array(list))?))
                } else {
                    Ok(Begun::Open(Open::Array(Vec::new())))
                }
            }
            Some(b'{') => {
                self.i += 1;
                self.ws();
                if self.s.get(self.i) == Some(&b'}') {
                    self.i += 1;
                    Ok(Begun::Done(self.node(Json::Object(Box::default()))?))
                } else {
                    let key = self.key()?;
                    Ok(Begun::Open(Open::Object {
                        entries: Vec::new(),
                        seen: std::collections::HashMap::new(),
                        key,
                    }))
                }
            }
            _ => Ok(Begun::Done(self.scalar()?)),
        }
    }

    /// Adds the completed value `v` to the innermost open container and reads the separator
    /// after it; the container's value when that separator closes it.
    fn feed(&mut self, stack: &mut Vec<Open>, v: Value) -> Result<Option<Value>, Fault> {
        match stack.last_mut() {
            Some(Open::Array(items)) => {
                items.push(v);
                self.after_item(stack)
            }
            Some(Open::Object { entries, seen, key }) => {
                let name = key.as_text().unwrap_or("").to_owned();
                crate::work::add(2 * crate::work::len_cost(&name));
                if let Some(&at) = seen.get(&name) {
                    if !matches!(self.mode, ParseMode::Legacy) {
                        return Err(self.fail("a repeated object key"));
                    }
                    // Ordinary JSON keeps the later value in the first key's place.
                    entries[at].1 = v;
                } else {
                    if entries.len() as u64 >= crate::value::MAX_ELEMS {
                        return Err(Fault::TooLarge("an object of more than 1,000,000 keys"));
                    }
                    seen.insert(name, entries.len());
                    entries.push((key.clone(), v));
                }
                self.after_item(stack)
            }
            None => Ok(Some(v)),
        }
    }

    /// The separator after an item of the innermost container: `,` reads on (the next key of
    /// an object too), the closing bracket finishes the container.
    fn after_item(&mut self, stack: &mut Vec<Open>) -> Result<Option<Value>, Fault> {
        self.ws();
        let byte = self.s.get(self.i).copied();
        match (stack.last_mut(), byte) {
            (Some(Open::Array(_)), Some(b',')) => self.i += 1,
            (Some(Open::Object { key, .. }), Some(b',')) => {
                self.i += 1;
                *key = self.key()?;
            }
            (Some(Open::Array(_)), Some(b']')) => {
                self.i += 1;
                if let Some(Open::Array(items)) = stack.pop() {
                    let list = List::from_vec(self.heap, items)?;
                    return Ok(Some(self.node(Json::Array(list))?));
                }
            }
            (Some(Open::Object { .. }), Some(b'}')) => {
                self.i += 1;
                if let Some(Open::Object { entries, .. }) = stack.pop() {
                    return Ok(Some(self.node(Json::Object(entries.into_boxed_slice()))?));
                }
            }
            (Some(Open::Array(_)), _) => return Err(self.fail("expected `,` or `]`")),
            _ => return Err(self.fail("expected `,` or `}`")),
        }
        Ok(None)
    }

    fn number(&mut self) -> Result<Value, Fault> {
        let start = self.i;
        if self.s.get(self.i) == Some(&b'-') {
            self.i += 1;
        }
        let digits = |p: &mut Self| {
            let from = p.i;
            while let Some(b'0'..=b'9') = p.s.get(p.i) {
                p.i += 1;
            }
            p.i - from
        };
        let int_digits = digits(self);
        if int_digits == 0 || (int_digits > 1 && self.s[self.i - int_digits] == b'0') {
            return Err(self.fail("a malformed number"));
        }
        let mut float = false;
        if self.s.get(self.i) == Some(&b'.') {
            self.i += 1;
            float = true;
            if digits(self) == 0 {
                return Err(self.fail("a malformed number"));
            }
        }
        if let Some(b'e' | b'E') = self.s.get(self.i) {
            self.i += 1;
            float = true;
            if let Some(b'+' | b'-') = self.s.get(self.i) {
                self.i += 1;
            }
            if digits(self) == 0 {
                return Err(self.fail("a malformed number"));
            }
        }
        let text = std::str::from_utf8(&self.s[start..self.i])
            .map_err(|_| self.fail("a malformed number"))?;
        if !float && let Ok(i) = text.parse::<i64>() {
            return self.node(Json::Int(i));
        }
        if matches!(self.mode, ParseMode::Refinement) {
            return Err(self.fail("expected a signed 64-bit integer"));
        }
        match text.parse::<f64>() {
            Ok(f) if f.is_finite() => self.node(Json::Float(f)),
            _ => Err(self.fail("a number out of range")),
        }
    }

    fn hex4(&mut self) -> Result<u32, Fault> {
        let h = self
            .s
            .get(self.i..self.i + 4)
            .ok_or_else(|| self.fail("a short \\u escape"))?;
        // Exactly four hexadecimal digits (`from_str_radix` would also take a sign).
        if !h.iter().all(u8::is_ascii_hexdigit) {
            return Err(self.fail("a bad \\u escape"));
        }
        let h = std::str::from_utf8(h).map_err(|_| self.fail("a bad \\u escape"))?;
        let v = u32::from_str_radix(h, 16).map_err(|_| self.fail("a bad \\u escape"))?;
        self.i += 4;
        Ok(v)
    }

    fn string(&mut self) -> Result<String, Fault> {
        self.i += 1;
        let mut out = String::new();
        loop {
            let start = self.i;
            while let Some(&b) = self.s.get(self.i) {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.i += 1;
            }
            out.push_str(
                std::str::from_utf8(&self.s[start..self.i]).map_err(|_| self.fail("bad UTF-8"))?,
            );
            match self.s.get(self.i) {
                Some(b'"') => {
                    self.i += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.i += 1;
                    let c = match self.s.get(self.i) {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            self.i += 1;
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) {
                                if self.s.get(self.i..self.i + 2) != Some(b"\\u") {
                                    return Err(self.fail("a lone surrogate"));
                                }
                                self.i += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    return Err(self.fail("a lone surrogate"));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else {
                                hi
                            };
                            let c = char::from_u32(code)
                                .ok_or_else(|| self.fail("a lone surrogate"))?;
                            out.push(c);
                            continue;
                        }
                        _ => return Err(self.fail("an unknown escape")),
                    };
                    self.i += 1;
                    out.push(c);
                }
                _ => return Err(self.fail("an unterminated string")),
            }
        }
    }
}
