//! Operand preparation (chapter 06, `formal.eval`): every operand is converted to its evaluation
//! form, and bounded, once, before anything is evaluated or any model is called.
//!
//! A number becomes an exact rational: an `Int` as itself, a `Float` as the exact dyadic rational
//! it is, a `Quote` by the one fixed grammar over its text, and a `Computed` as the exact value it
//! was converted from. A value that alone breaks a bound (a `NaN`, an infinity, a `Float` that
//! is not an `i128` rational, too many fields or elements) is refused here, naming the field, so
//! no error that depends on one operand's value alone can arise later.

use super::rational::Rat;
use crate::value::{Repr, Value};

/// The most fields of an operand record.
pub(crate) const MAX_FIELDS: usize = 64;
/// The most list elements in all.
pub(crate) const MAX_ELEMENTS: usize = 10_000;

/// A prepared operand.
#[derive(Clone, Debug)]
pub(crate) enum Operand {
    Num(Rat),
    Bool(bool),
    List(Vec<Rat>),
}

/// The prepared operands of a call, in field order.
#[derive(Debug, Default)]
pub(crate) struct OperandSet {
    items: Vec<(String, Operand)>,
    elements: usize,
}

impl OperandSet {
    pub(crate) fn get(&self, name: &str) -> Option<&Operand> {
        self.items.iter().find(|(n, _)| n == name).map(|(_, o)| o)
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// The list elements in all.
    pub(crate) fn elements(&self) -> usize {
        self.elements
    }
}

impl OperandSet {
    /// A set of numbers, for the tests of the evaluator.
    #[cfg(test)]
    pub(crate) fn of(items: Vec<(&str, Operand)>) -> OperandSet {
        let elements = items
            .iter()
            .map(|(_, o)| match o {
                Operand::List(xs) => xs.len(),
                _ => 0,
            })
            .sum();
        OperandSet {
            items: items.into_iter().map(|(n, o)| (n.to_owned(), o)).collect(),
            elements,
        }
    }
}

/// An operand that cannot be prepared: the field's name and why.
#[derive(Debug)]
pub(crate) struct Refusal {
    pub field: String,
    pub reason: String,
}

fn refuse<T>(field: &str, reason: impl Into<String>) -> Result<T, Refusal> {
    Err(Refusal {
        field: field.to_owned(),
        reason: reason.into(),
    })
}

/// What the charge of operand preparation reads from the record, without converting anything
/// (chapter 06, "Budgets and step charges"): the fields, the list elements and the bytes of
/// `Quote` text. `None` when a bound is already broken, so the refusal costs nothing.
pub(crate) fn measure(record: &Value) -> Option<(u64, u64, u64)> {
    let Repr::Record(r) = &record.repr else {
        return Some((0, 0, 0));
    };
    if r.items.len() > MAX_FIELDS {
        return None;
    }
    let (mut elements, mut bytes) = (0u64, 0u64);
    for v in r.items.iter() {
        if let Repr::List(_) = &v.repr {
            let items = v.elements().unwrap_or_default();
            elements += items.len() as u64;
            if elements > MAX_ELEMENTS as u64 {
                return None;
            }
            bytes += items
                .iter()
                .map(|x| quote_text(x).map_or(0, |t| t.len() as u64))
                .sum::<u64>();
        } else {
            bytes += quote_text(v).map_or(0, |t| t.len() as u64);
        }
    }
    Some((r.items.len() as u64, elements, bytes))
}

/// The steps operand preparation costs: `1 + n + E + ⌈Q / 16⌉`.
pub(crate) fn charge(n: u64, elements: u64, quote_bytes: u64) -> u64 {
    1 + n + elements + quote_bytes.div_ceil(16)
}

/// The text of a `Quote` value, if it is one.
fn quote_text(v: &Value) -> Option<String> {
    let Repr::Record(r) = &v.repr else {
        return None;
    };
    let quote = [
        "end", "found", "label", "matches", "source", "start", "text",
    ];
    if r.layout.names.len() != quote.len()
        || !r.layout.names.iter().zip(quote).all(|(a, b)| **a == *b)
    {
        return None;
    }
    v.field("text")?.as_text().map(str::to_owned)
}

/// Prepares the operand record of a call for the `expr` evaluator.
pub(crate) fn prepare(record: &Value) -> Result<OperandSet, Refusal> {
    let Repr::Record(r) = &record.repr else {
        return refuse("operands", "the operands are not a record");
    };
    if r.items.len() > MAX_FIELDS {
        return refuse("operands", format!("more than {MAX_FIELDS} operand fields"));
    }
    let mut set = OperandSet::default();
    for (name, v) in r.layout.names.iter().zip(r.items.iter()) {
        // An optional field that was left out is absent from the operands.
        if v.is_none() {
            continue;
        }
        let op = operand(name, v, &mut set.elements)?;
        set.items.push((name.to_string(), op));
    }
    Ok(set)
}

fn operand(name: &str, v: &Value, elements: &mut usize) -> Result<Operand, Refusal> {
    if let Repr::List(_) = &v.repr {
        let items = v.elements().unwrap_or_default();
        *elements += items.len();
        if *elements > MAX_ELEMENTS {
            return refuse(
                name,
                format!("more than {MAX_ELEMENTS} list elements in all"),
            );
        }
        let mut out = Vec::with_capacity(items.len());
        for (i, x) in items.iter().enumerate() {
            let label = format!("{name}[{i}]");
            match scalar(&label, x)? {
                Operand::Num(q) => out.push(q),
                _ => return refuse(&label, "an `expr` list holds numbers"),
            }
        }
        return Ok(Operand::List(out));
    }
    scalar(name, v)
}

fn scalar(name: &str, v: &Value) -> Result<Operand, Refusal> {
    match &v.repr {
        Repr::Int(i) => Ok(Operand::Num(Rat::from_i64(*i))),
        Repr::Float(f) => float(name, *f).map(Operand::Num),
        Repr::Bool(b) => Ok(Operand::Bool(*b)),
        Repr::Computed(_) => computed(name, v),
        Repr::Record(_) => match quote_text(v) {
            Some(t) => parse_quote_number(&t)
                .map(Operand::Num)
                .map_err(|why| Refusal {
                    field: name.to_owned(),
                    reason: why,
                }),
            None => refuse(name, "a record is not an operand"),
        },
        Repr::Str(_) => refuse(name, "text is an operand of `regex` only, not of `expr`"),
        _ => refuse(name, "this value cannot be an operand"),
    }
}

fn float(name: &str, f: f64) -> Result<Rat, Refusal> {
    if f.is_nan() {
        return refuse(name, "a NaN is not a number to compute with");
    }
    if f.is_infinite() {
        return refuse(name, "an infinity is not a number to compute with");
    }
    match Rat::from_f64(f) {
        Some(q) => Ok(q),
        None => refuse(
            name,
            "this Float is not an exact rational of 127-bit parts (too large or too small)",
        ),
    }
}

fn computed(name: &str, v: &Value) -> Result<Operand, Refusal> {
    let Some(value) = v.field("value") else {
        return refuse(name, "a Computed without a value");
    };
    match &value.repr {
        Repr::Bool(b) => Ok(Operand::Bool(*b)),
        Repr::Int(i) => Ok(Operand::Num(
            v.exact()
                .and_then(|(n, d)| Rat::new(n, d))
                .unwrap_or_else(|| Rat::from_i64(*i)),
        )),
        Repr::Float(f) => match v.exact().and_then(|(n, d)| Rat::new(n, d)) {
            // The exact rational the value was converted from: a chain rounds once, at the end.
            Some(q) => Ok(Operand::Num(q)),
            None => float(name, *f).map(Operand::Num),
        },
        _ => refuse(
            name,
            "only a Computed number or boolean is an operand of `expr`",
        ),
    }
}

/// Reads a `Quote`'s text as a number by the one fixed grammar: an optional sign (`-`, `+` or
/// U+2212), digits with optional thousands separators `,` in groups of three, an optional `.`
/// fraction, and nothing else.
pub(crate) fn parse_quote_number(text: &str) -> Result<Rat, String> {
    let bad = || format!("the quote `{}` is not a number", cut(text));
    let (neg, rest) = match text.chars().next() {
        Some('-' | '\u{2212}') => (true, &text[text.chars().next().map_or(0, char::len_utf8)..]),
        Some('+') => (false, &text[1..]),
        _ => (false, text),
    };
    let (int, frac) = match rest.split_once('.') {
        Some((i, f)) => (i, f),
        None => (rest, ""),
    };
    if rest.contains('.') && frac.is_empty() {
        return Err(bad());
    }
    if int.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let digits: String = if int.contains(',') {
        let groups: Vec<&str> = int.split(',').collect();
        let first_ok = (1..=3).contains(&groups[0].len());
        if !first_ok || groups[1..].iter().any(|g| g.len() != 3) {
            return Err(bad());
        }
        groups.concat()
    } else {
        int.to_owned()
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad());
    }
    let Some(q) = Rat::from_decimal(&digits, frac) else {
        return Err(format!(
            "the quote `{}` is too large or too precise for an exact rational",
            cut(text)
        ));
    };
    Ok(if neg { q.neg() } else { q })
}

/// At most 40 characters of a quote, for a message.
fn cut(text: &str) -> String {
    let mut out: String = text.chars().take(40).collect();
    if text.chars().count() > 40 {
        out.push_str("...");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn num(s: &str) -> Result<(i128, i128), String> {
        parse_quote_number(s).map(|q| (q.numer(), q.denom()))
    }

    #[test]
    fn the_quote_grammar() {
        assert_eq!(num("12"), Ok((12, 1)));
        assert_eq!(num("-12.5"), Ok((-25, 2)));
        assert_eq!(num("+3"), Ok((3, 1)));
        assert_eq!(num("\u{2212}7"), Ok((-7, 1)));
        assert_eq!(num("1,234,567"), Ok((1_234_567, 1)));
        assert_eq!(num("1,234.50"), Ok((2469, 2)));
        for bad in [
            "", "-", "1.5e3", "12%", "$5", "1.234,5", "1,23", "1234,567", ",123", "1,,234", "5.",
            ".5", " 5", "5 ", "1 000", "0x10", "--1", "1,234,56",
        ] {
            assert!(num(bad).is_err(), "{bad:?} should not parse");
        }
    }
}
