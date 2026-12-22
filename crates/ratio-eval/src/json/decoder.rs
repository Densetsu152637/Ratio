//! Typed decoding of JSON values, including model reply quotations.

use std::fmt::Write as _;

use ratio_ir::Type;

use super::{Env, MAX_JSON_DEPTH, enum_env, payload_type, resolve};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Fault, Json, Repr, Value};

/// The labels of a JSON value and its children reached so far.
struct Decoder<'a> {
    p: &'a Prepared,
    heap: &'a Heap,
    violations: Vec<String>,
    /// Where the walk is, as segments: rendered into a JSON pointer only for a violation, so
    /// decoding costs nothing per element for its paths (a key may be megabytes long).
    path: Vec<Seg>,
    /// How a `Quote` is read.
    quotes: QuoteMode,
    /// The violation of a quote that was not found and may be replaced by absence: set when a
    /// value could not be made for that reason alone, and taken by whatever holds the value
    /// (an optional field, a list or map element, an option) or reported by what cannot.
    absent: Option<String>,
}

/// How a `Quote` in a type is decoded: never from a program's own JSON, only from a model's
/// reply, in the steps of the reply's check (chapter 05, "Quoted fields").
#[derive(Debug)]
pub(crate) enum QuoteMode {
    /// Refused: a `Quote` has no JSON a program can decode.
    Off,
    /// The shape of a reply: each quote's string is collected, and stands for the `Quote` it
    /// will become.
    Shape(Vec<Value>),
    /// The outcome of the check for each quote, in the order the quotes are met: the `Quote`,
    /// or the code of why it was not found.
    Resolve {
        outcomes: Vec<Value>,
        strings: Vec<Value>,
        next: usize,
        opts: crate::model::QuoteOpts,
        /// A quote not found is replaced by absence where its position allows it, and is a
        /// violation only where it does not.
        forgive: bool,
        /// How many quotes were not found.
        missed: u64,
    },
}

/// One step of a JSON pointer.
enum Seg {
    Index(usize),
    /// An object key, as the JSON holds it.
    Key(Value),
}

/// The longest a segment is shown in a violation.
const SEGMENT_SHOWN: usize = 64;

/// `json.decode::<T>(j)`: the value of type `T` the JSON holds, each part labelled as the node
/// it came from; or every violation, with its JSON pointer.
pub(crate) fn decode(
    p: &Prepared,
    heap: &Heap,
    j: &Value,
    ty: u32,
) -> Result<Result<Value, Vec<String>>, Fault> {
    decode_quoted(p, heap, j, ty, QuoteMode::Off).map(|(r, _)| r)
}

/// [`decode`] with `Quote`s read as `mode` says; the mode comes back with what it counted.
pub(crate) fn decode_quoted(
    p: &Prepared,
    heap: &Heap,
    j: &Value,
    ty: u32,
    mode: QuoteMode,
) -> Result<(Result<Value, Vec<String>>, QuoteMode), Fault> {
    decode_with(p, heap, mode, |d| d.value(j, ty, &[], 0))
}

/// Decodes a closed record of the supplied fields using the usual field and label rules.
/// Unknown keys and missing required fields are violations, as in [`decode`].
pub(crate) fn decode_record_fields(
    p: &Prepared,
    heap: &Heap,
    j: &Value,
    fields: &[ratio_ir::FieldType],
) -> Result<Result<Value, Vec<String>>, Fault> {
    decode_with(p, heap, QuoteMode::Off, |d| {
        let Repr::Json(node) = &j.repr else {
            return Ok(d.bad("not JSON"));
        };
        crate::work::add(1);
        let Json::Object(entries) = &node.node else {
            return Ok(d.bad("the wrong kind of value"));
        };
        d.record(entries, fields, &[], 0, j.labels)
    })
    .map(|(r, _)| r)
}

fn decode_with(
    p: &Prepared,
    heap: &Heap,
    mode: QuoteMode,
    read: impl FnOnce(&mut Decoder<'_>) -> Result<Option<Value>, Fault>,
) -> Result<(Result<Value, Vec<String>>, QuoteMode), Fault> {
    let mut d = Decoder {
        p,
        heap,
        violations: Vec::new(),
        path: Vec::new(),
        quotes: mode,
        absent: None,
    };
    let v = read(&mut d)?;
    if v.is_none() {
        d.fatal_absent();
    }
    let out = match v {
        Some(v) if d.violations.is_empty() => Ok(v),
        _ => Err(d.violations),
    };
    Ok((out, d.quotes))
}

impl Decoder<'_> {
    /// The JSON pointer of the current path (plus `extra`, a missing or unknown field).
    fn pointer(&self, extra: Option<&str>) -> String {
        {
            let mut at = String::new();
            let shown = |s: &str, at: &mut String| {
                at.push('/');
                // Only the head of a long key is shown, and only it is escaped.
                let head: String = s.chars().take(SEGMENT_SHOWN).collect();
                at.push_str(&pointer_escape(&head));
                if s.len() > head.len() {
                    at.push('…');
                }
            };
            for seg in &self.path {
                match seg {
                    Seg::Index(i) => {
                        let _ = write!(at, "/{i}");
                    }
                    Seg::Key(k) => shown(k.as_text().unwrap_or(""), &mut at),
                }
            }
            if let Some(e) = extra {
                shown(e, &mut at);
            }
            if at.is_empty() {
                at.push('/');
            }
            at
        }
    }

    /// Records a violation at the current path (plus `extra`, a missing or unknown field).
    fn bad_at(&mut self, extra: Option<&str>, what: &str) -> Option<Value> {
        if self.violations.len() < 100 {
            let at = self.pointer(extra);
            self.violations.push(format!("{at}: {what}"));
        }
        None
    }

    /// Reports the violation of a forgivable quote that nothing forgave.
    fn fatal_absent(&mut self) {
        if let Some(v) = self.absent.take()
            && self.violations.len() < 100
        {
            self.violations.push(v);
        }
    }

    /// A `Quote` read from the string `s`.
    fn quote(&mut self, s: &crate::value::Str, labels: Labels) -> Option<Value> {
        let text = Value::from_str(s.clone()).with_labels(labels);
        let (code, shown, opts, forgive) = match &mut self.quotes {
            QuoteMode::Off => {
                return self
                    .bad("a `Quote` cannot be decoded: only a model's reply is checked into one");
            }
            QuoteMode::Shape(list) => {
                list.push(text.clone());
                return Some(text);
            }
            QuoteMode::Resolve {
                outcomes,
                strings,
                next,
                opts,
                forgive,
                missed,
            } => {
                let i = *next;
                *next += 1;
                match outcomes.get(i) {
                    Some(v) if matches!(v.repr, Repr::Quote(_)) => {
                        return Some(v.clone().with_labels(labels));
                    }
                    Some(v) => {
                        *missed += 1;
                        (
                            v.as_int(),
                            strings
                                .get(i)
                                .and_then(Value::as_text)
                                .unwrap_or("")
                                .to_owned(),
                            *opts,
                            *forgive,
                        )
                    }
                    None => (None, String::new(), *opts, *forgive),
                }
            }
        };
        let Some(miss) = code.and_then(crate::model::QuoteMiss::from_code) else {
            return self.bad("the quote was not checked");
        };
        let message = miss.message(&shown, &opts);
        if forgive {
            let at = self.pointer(None);
            self.absent = Some(format!("{at}: {message}"));
            None
        } else {
            self.bad(&message)
        }
    }

    fn bad(&mut self, what: &str) -> Option<Value> {
        self.bad_at(None, what)
    }

    /// Decodes `j` as the child at `seg`.
    fn child(
        &mut self,
        seg: Seg,
        j: &Value,
        ty: u32,
        env: Env<'_>,
        depth: usize,
    ) -> Result<Option<Value>, Fault> {
        self.path.push(seg);
        let out = self.value(j, ty, env, depth);
        self.path.pop();
        out
    }

    fn value(
        &mut self,
        j: &Value,
        ty: u32,
        env: Env<'_>,
        depth: usize,
    ) -> Result<Option<Value>, Fault> {
        if depth > MAX_JSON_DEPTH {
            return Ok(self.bad("nested deeper than 128"));
        }
        let Repr::Json(node) = &j.repr else {
            return Ok(self.bad("not JSON"));
        };
        crate::work::add(1);
        let labels = j.labels;
        let t = resolve(self.p, ty, env).cloned().unwrap_or(Type::Error);
        let out = match (&t, &node.node) {
            (Type::Json, _) => Some(j.clone()),
            (Type::Untrusted(inner) | Type::Secret(inner), _) => {
                return self.value(j, *inner, env, depth);
            }
            (Type::Option(_), Json::Null) => Some(Value::none().with_labels(labels)),
            (Type::Option(inner), _) => {
                let got = self.value(j, *inner, env, depth)?;
                // A quote that was not found, where an option can hold nothing instead.
                if got.is_none() && self.absent.take().is_some() {
                    return Ok(Some(Value::none().with_labels(labels)));
                }
                return Ok(got);
            }
            (Type::Quote, Json::Str(s)) => self.quote(s, labels),
            // Never read from JSON, a model's or a program's: the checker refuses the type
            // (`C0057`), so this is a value that reached here through a function value.
            (Type::Computed(_), _) => {
                return Err(Fault::Invalid(
                    "a `Computed` cannot be decoded: only an evaluator makes one".to_owned(),
                ));
            }
            (Type::Unit, Json::Null) => Some(Value::unit().with_labels(labels)),
            (Type::Bool, Json::Bool(b)) => Some(Value::bool(*b).with_labels(labels)),
            (Type::Int, Json::Int(i)) => Some(Value::int(*i).with_labels(labels)),
            #[allow(
                clippy::cast_possible_truncation,
                reason = "checked to be integral and in range"
            )]
            (Type::Int, Json::Float(f)) if f.fract() == 0.0 && f.abs() < 9.0e18 => {
                Some(Value::int(*f as i64).with_labels(labels))
            }
            #[allow(clippy::cast_precision_loss, reason = "a JSON integer read as a Float")]
            (Type::Float, Json::Int(i)) => Some(Value::float(*i as f64).with_labels(labels)),
            (Type::Float, Json::Float(f)) => Some(Value::float(*f).with_labels(labels)),
            (Type::Str | Type::UserText | Type::Brief | Type::UntrustedStr, Json::Str(s)) => {
                Some(Value::from_str(s.clone()).with_labels(labels))
            }
            (Type::Duration, Json::Str(s)) => match parse_duration(s.as_str()) {
                Some(d) => Some(Value::duration(d).with_labels(labels)),
                None => self.bad("not a duration"),
            },
            (Type::Money, Json::Str(s)) => match parse_money(s.as_str()) {
                Some(m) => Some(Value::money(m).with_labels(labels)),
                None => self.bad("not an amount"),
            },
            (Type::List(elem), Json::Array(l)) => self.list(l, *elem, env, depth, labels)?,
            (Type::Tuple(ts), Json::Array(l)) => self.tuple(l, ts, env, depth, labels)?,
            (Type::Record(fields), Json::Object(entries)) => {
                self.record(entries, fields, env, depth, labels)?
            }
            (Type::Map(kt, vt), Json::Object(entries)) => {
                self.map(entries, (*kt, *vt), env, depth, labels)?
            }
            (Type::Enum(e, _), Json::Str(s))
                if self.p.enums.get(*e as usize).is_some_and(|en| en.unit_only) =>
            {
                match self.unit_variant(*e, s.as_str()) {
                    Some(v) => Some(v.with_labels(labels)),
                    None => self.bad("not one of the enum's names"),
                }
            }
            (Type::Enum(e, args), Json::Object(entries)) => {
                self.variant(*e, args, entries, depth, labels)?
            }
            _ => self.bad("the wrong kind of value"),
        };
        Ok(out)
    }

    /// A JSON array as a list of `elem`.
    fn list(
        &mut self,
        l: &List,
        elem: u32,
        env: Env<'_>,
        depth: usize,
        labels: Labels,
    ) -> Result<Option<Value>, Fault> {
        let mut items = Vec::new();
        let mut ok = true;
        let mut cursor = l.cursor();
        let mut i = 0;
        while let Some(x) = cursor.next() {
            let got = self.child(Seg::Index(i), &x.with_labels(labels), elem, env, depth + 1)?;
            i += 1;
            match got {
                Some(v) => items.push(v),
                // A quote not found is left out of a list.
                None if self.absent.take().is_some() => {}
                None => ok = false,
            }
        }
        if ok {
            Ok(Some(
                Value::new_list(List::from_vec(self.heap, items)?).with_labels(labels),
            ))
        } else {
            Ok(None)
        }
    }

    /// A JSON array as a tuple of the types `ts`.
    fn tuple(
        &mut self,
        l: &List,
        ts: &[u32],
        env: Env<'_>,
        depth: usize,
        labels: Labels,
    ) -> Result<Option<Value>, Fault> {
        let xs = l.to_vec();
        if xs.len() != ts.len() {
            return Ok(self.bad(&format!("expected {} elements", ts.len())));
        }
        let mut items = Vec::new();
        let mut ok = true;
        for (i, (x, t)) in xs.iter().zip(ts.iter()).enumerate() {
            let got = self.child(
                Seg::Index(i),
                &x.clone().with_labels(labels),
                *t,
                env,
                depth + 1,
            )?;
            if let Some(v) = got {
                items.push(v);
            } else {
                self.fatal_absent();
                ok = false;
            }
        }
        if ok {
            Ok(Some(
                Value::new_tuple(self.heap, items)?.with_labels(labels),
            ))
        } else {
            Ok(None)
        }
    }

    /// A map key from its object key text, by the map's key type.
    fn map_key(&self, kt: u32, ktext: &str, k: &Value, env: Env<'_>) -> Option<Value> {
        match resolve(self.p, kt, env) {
            Some(Type::Int) => ktext.parse::<i64>().ok().map(Value::int),
            Some(Type::Bool) => match ktext {
                "true" => Some(Value::bool(true)),
                "false" => Some(Value::bool(false)),
                _ => None,
            },
            Some(Type::Enum(e, _)) => self.unit_variant(*e, ktext),
            _ => Some(k.clone()),
        }
    }

    /// A JSON object as a map from `kt` to `vt` (`types`).
    fn map(
        &mut self,
        entries: &[(Value, Value)],
        types: (u32, u32),
        env: Env<'_>,
        depth: usize,
        labels: Labels,
    ) -> Result<Option<Value>, Fault> {
        let (kt, vt) = types;
        let mut m = crate::pmap::Map::empty();
        let mut ok = true;
        for (k, x) in entries {
            let ktext = k.as_text().unwrap_or("");
            let Some(key) = self.map_key(kt, ktext, k, env) else {
                self.bad_at(Some(ktext), "not a key of the map's key type");
                ok = false;
                continue;
            };
            let key = key.with_labels(k.labels | labels);
            match self.child(
                Seg::Key(k.clone()),
                &x.clone().with_labels(labels),
                vt,
                env,
                depth + 1,
            )? {
                Some(v) => m = m.insert(self.heap, key, v)?,
                // A quote not found is left out of a map.
                None if self.absent.take().is_some() => {}
                None => ok = false,
            }
        }
        if ok {
            Ok(Some(Value::new_map(m).with_labels(labels)))
        } else {
            Ok(None)
        }
    }

    /// A JSON object as a variant of enum `e`, chosen by its `kind`, with the record payload
    /// the variant's type names.
    fn variant(
        &mut self,
        e: u32,
        args: &[u32],
        entries: &[(Value, Value)],
        depth: usize,
        labels: Labels,
    ) -> Result<Option<Value>, Fault> {
        let heap = self.heap;
        let kind = entries.iter().find(|(k, _)| crate::work::key_is(k, "kind"));
        // The variant is chosen by the `kind` node: its labels (and its key's) reach the result.
        let chosen = kind.map_or(Labels::NONE, |(k, v)| k.labels | v.quick());
        let labels = labels | chosen;
        let name = kind.and_then(|(_, v)| match &v.repr {
            Repr::Json(n) => match &n.node {
                Json::Str(s) => Some(s.as_str().to_owned()),
                _ => None,
            },
            _ => None,
        });
        let en = self.p.enums.get(e as usize);
        let index = name
            .as_deref()
            .and_then(|n| en.and_then(|en| en.variants.iter().position(|v| &*v.json == n)))
            .and_then(|i| u32::try_from(i).ok());
        let Some(i) = index else {
            return Ok(self.bad("no variant of that `kind`"));
        };
        let Some(pt) = payload_type(self.p, e, i) else {
            return Ok(Some(
                Value::new_variant(heap, e, i, self.p.variant_weight(e, i), None)?
                    .with_labels(labels),
            ));
        };
        let env2 = enum_env(self.p, e, args);
        let rest: Vec<(Value, Value)> = entries
            .iter()
            .filter(|(k, _)| k.as_text() != Some("kind"))
            .cloned()
            .collect();
        let Some(Type::Record(fields)) = resolve(self.p, pt, &env2).cloned() else {
            return Ok(self.bad("a variant without a record payload"));
        };
        let Some(payload) = self.record(&rest, &fields, &env2, depth, Labels::NONE)? else {
            return Ok(None);
        };
        Ok(Some(
            Value::new_variant(heap, e, i, self.p.variant_weight(e, i), Some(payload))?
                .with_labels(labels),
        ))
    }

    fn unit_variant(&self, e: u32, name: &str) -> Option<Value> {
        let en = self.p.enums.get(e as usize)?;
        let i = en.variants.iter().position(|v| &*v.json == name)?;
        let i = u32::try_from(i).ok()?;
        Value::new_variant(&Heap::unmetered(), e, i, self.p.variant_weight(e, i), None).ok()
    }

    fn record(
        &mut self,
        entries: &[(Value, Value)],
        fields: &[ratio_ir::FieldType],
        env: Env<'_>,
        depth: usize,
        labels: Labels,
    ) -> Result<Option<Value>, Fault> {
        let mut items = Vec::with_capacity(fields.len());
        let mut ok = true;
        for f in fields {
            match entries
                .iter()
                .find(|(k, _)| crate::work::key_is(k, f.name.as_str()))
            {
                Some((key, x)) => {
                    // The field was found by its key: the key's labels reach its value.
                    let x = x.clone().with_labels(labels | key.labels);
                    match self.child(Seg::Key(key.clone()), &x, f.ty, env, depth + 1)? {
                        Some(v) => items.push(v),
                        // A quote not found is absent from an optional field.
                        None if f.optional && self.absent.take().is_some() => {
                            items.push(Value::none());
                        }
                        None => {
                            self.fatal_absent();
                            ok = false;
                        }
                    }
                }
                None if f.optional => items.push(Value::none()),
                None => {
                    self.bad_at(Some(&f.name), "a required field is missing");
                    ok = false;
                }
            }
        }
        for (k, _) in entries {
            let name = k.as_text().unwrap_or("");
            if !fields.iter().any(|f| f.name == name) {
                self.bad_at(Some(name), "a field the type does not have");
                ok = false;
            }
        }
        if !ok {
            return Ok(None);
        }
        let layout = std::sync::Arc::new(crate::value::Layout {
            names: fields
                .iter()
                .map(|f| std::sync::Arc::from(f.name.as_str()))
                .collect(),
        });
        Ok(Some(
            Value::new_record(self.heap, layout, items)?.with_labels(labels),
        ))
    }
}

fn pointer_escape(s: &str) -> String {
    s.replace('~', "~0").replace('/', "~1")
}

fn parse_duration(s: &str) -> Option<i64> {
    let (digits, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit())?);
    let n: i64 = digits.parse().ok()?;
    let per = match unit {
        "ms" => 1_000,
        "s" => 1_000_000,
        "m" => 60_000_000,
        "h" => 3_600_000_000,
        _ => return None,
    };
    n.checked_mul(per)
}

fn parse_money(s: &str) -> Option<i64> {
    let rest = s.strip_prefix('$')?;
    let (whole, frac) = rest.split_once('.').unwrap_or((rest, ""));
    if whole.is_empty()
        || !whole.bytes().all(|b| b.is_ascii_digit())
        || frac.len() > 6
        || !frac.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let w: i64 = whole.parse().ok()?;
    let f: i64 = if frac.is_empty() {
        0
    } else {
        format!("{frac:0<6}").parse().ok()?
    };
    w.checked_mul(1_000_000)?.checked_add(f)
}
