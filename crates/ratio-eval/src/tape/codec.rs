//! Values and host errors on the tape, with their labels.
//!
//! A value is an array whose first element names its kind: `["u"]` unit, `["n"]` none,
//! `["b",true]`, `["i",5]`, `["f","<bits as hex>"]` (exact), `["d",us]` duration, `["m",µ$]`
//! money, `["s","text"]`, `["l",[…]]` list, `["t",[…]]` tuple, `["r",{…}]` record, and JSON
//! as `["jn"]`, `["jb",b]`, `["ji",i]`, `["jf","<bits>"]`, `["js","…"]`, `["ja",[…]]`,
//! `["jo",[[k,v],…]]`. A labelled value is wrapped: `["L",bits,…]`. A variant (tape version 10)
//! is written by its enum's and its own name, `["e","PendingKind","steering"]`, with its payload
//! record after them when it has one (`["e","ModelRef","Named",["r",{…}]]`): an enum's index is
//! the prepared program's own, so names are what a later run of the program reads back. Writing
//! and reading one needs that program ([`encode_in`], [`decode_in`]); without it a variant is
//! refused, so a digest (which never has the program) is that of earlier versions. Other kinds
//! (functions, maps) never come from a host and are not written.

use std::sync::Arc;

use super::json::J;
use crate::heap::Heap;
use crate::host::{CancelOutcome, DeniedBy, HostError, Labelled};
use crate::labels::Labels;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Json, Repr, Str, Value};

fn tag(t: &str, rest: impl IntoIterator<Item = J>) -> J {
    let mut v = vec![J::Str(t.to_owned())];
    v.extend(rest);
    J::Arr(v)
}

fn float_bits(f: f64) -> J {
    J::Str(format!("{:016x}", f.to_bits()))
}

/// Encodes `v`; `labels` keeps the labels (a digest leaves them out, since replay may add
/// labels but must reproduce the value). A variant is refused: see [`encode_in`].
pub(crate) fn encode(v: &Value, labels: bool) -> Result<J, String> {
    encode_in(v, labels, None)
}

/// Encodes `v` as [`encode`] does, and a variant by its names in `program` (refused without
/// one, or when its enum's name is not the only enum of that name in the program).
pub(crate) fn encode_in(v: &Value, labels: bool, program: Option<&Prepared>) -> Result<J, String> {
    let encode = |x: &Value, labels: bool| encode_in(x, labels, program);
    let inner = match &v.repr {
        Repr::Unit => tag("u", []),
        Repr::None => tag("n", []),
        Repr::Bool(b) => tag("b", [J::Bool(*b)]),
        Repr::Int(i) => tag("i", [J::Int(*i)]),
        Repr::Float(f) => tag("f", [float_bits(*f)]),
        Repr::Duration(d) => tag("d", [J::Int(*d)]),
        Repr::Money(m) => tag("m", [J::Int(*m)]),
        Repr::Str(s) => tag("s", [J::Str(s.as_str().to_owned())]),
        Repr::List(l) => {
            let mut xs = Vec::new();
            let mut err = None;
            l.for_each(&mut |x| match encode(x, labels) {
                Ok(j) => xs.push(j),
                Err(e) => err = Some(e),
            });
            if let Some(e) = err {
                return Err(e);
            }
            tag("l", [J::Arr(xs)])
        }
        Repr::Tuple(a) => tag(
            "t",
            [J::Arr(
                a.items
                    .iter()
                    .map(|x| encode(x, labels))
                    .collect::<Result<_, _>>()?,
            )],
        ),
        // A `Verified` is written as a fixed token (its digest is keyed per process); the
        // token decodes to nothing, so no proof comes back from a tape.
        Repr::Verified(_) => tag("v", [J::Str(crate::value::VERIFIED_TOKEN.to_owned())]),
        // A `Computed` is written under a tag of its own, so that a request holding one (a
        // log's data, an effect's argument) digests its fields: but it is never restored, no
        // tape, store or cache can check one on its way back (`decode` refuses the tag).
        Repr::Computed(r) => tag(
            "c",
            [J::Obj(
                r.layout
                    .names
                    .iter()
                    .zip(r.items.iter())
                    .map(|(n, x)| Ok((n.to_string(), encode(x, labels)?)))
                    .collect::<Result<_, String>>()?,
            )],
        ),
        // A `Quote` is written as the record it always was, so a digest holding one is
        // unchanged; it decodes to a plain record, never to a `Quote`.
        Repr::Record(r) | Repr::Quote(r) => tag(
            "r",
            [J::Obj(
                r.layout
                    .names
                    .iter()
                    .zip(r.items.iter())
                    .map(|(n, x)| Ok((n.to_string(), encode(x, labels)?)))
                    .collect::<Result<_, String>>()?,
            )],
        ),
        Repr::Json(j) => encode_json(&j.node, labels, program)?,
        Repr::Variant(..) | Repr::VariantP(_) => encode_variant(v, labels, program)?,
        _ => return Err(format!("a {} cannot be recorded", v.kind_name())),
    };
    Ok(if labels && !v.labels.is_empty() {
        tag("L", [J::Int(i64::from(v.labels.bits())), inner])
    } else {
        inner
    })
}

/// A variant by its enum's and its own name, then its payload record.
fn encode_variant(v: &Value, labels: bool, program: Option<&Prepared>) -> Result<J, String> {
    // Without the program, the text of earlier versions: a request digest (which never has the
    // program) names a variant argument by it, so digests are unchanged.
    let Some(p) = program else {
        return Err(format!("a {} cannot be recorded", v.kind_name()));
    };
    let (e, i, payload) = match &v.repr {
        Repr::Variant(e, i, _) => (*e, *i, None),
        Repr::VariantP(d) => (d.enum_, d.index, Some(&d.payload)),
        _ => return Err("not a variant".to_owned()),
    };
    let en = p
        .enums
        .get(e as usize)
        .ok_or_else(|| format!("a variant of enum {e}, which the program lacks"))?;
    if enum_named(p, &en.name) != Some(e) {
        return Err(format!(
            "a variant of `{}`, a name several enums of the program share, cannot be recorded",
            en.name
        ));
    }
    let name = en
        .variants
        .get(i as usize)
        .ok_or_else(|| format!("a variant `{}` #{i}, which the enum lacks", en.name))?;
    let mut rest = vec![J::Str(en.name.to_string()), J::Str(name.name.to_string())];
    if let Some(payload) = payload {
        rest.push(encode_in(payload, labels, program)?);
    }
    Ok(tag("e", rest))
}

/// The enum the program names `name`: a prelude enum, else the only enum of that name.
fn enum_named(p: &Prepared, name: &str) -> Option<u32> {
    if let Some(e) = p.rt.prelude_enums.get(name) {
        return Some(*e);
    }
    let mut found = p
        .enums
        .iter()
        .enumerate()
        .filter(|(_, en)| &*en.name == name)
        .map(|(i, _)| u32::try_from(i).ok());
    match (found.next(), found.next()) {
        (Some(e), None) => e,
        _ => None,
    }
}

fn encode_json(n: &Json, labels: bool, program: Option<&Prepared>) -> Result<J, String> {
    let encode = |x: &Value, labels: bool| encode_in(x, labels, program);
    Ok(match n {
        Json::Null => tag("jn", []),
        Json::Bool(b) => tag("jb", [J::Bool(*b)]),
        Json::Int(i) => tag("ji", [J::Int(*i)]),
        Json::Float(f) => tag("jf", [float_bits(*f)]),
        Json::Str(s) => tag("js", [J::Str(s.as_str().to_owned())]),
        Json::Array(l) => {
            let mut xs = Vec::new();
            let mut err = None;
            l.for_each(&mut |x| match encode(x, labels) {
                Ok(j) => xs.push(j),
                Err(e) => err = Some(e),
            });
            if let Some(e) = err {
                return Err(e);
            }
            tag("ja", [J::Arr(xs)])
        }
        Json::Object(entries) => tag(
            "jo",
            [J::Arr(
                entries
                    .iter()
                    .map(|(k, v)| Ok(J::Arr(vec![encode(k, labels)?, encode(v, labels)?])))
                    .collect::<Result<_, String>>()?,
            )],
        ),
    })
}

fn bits(j: &J) -> Result<f64, String> {
    match j {
        J::Str(s) => u64::from_str_radix(s, 16)
            .map(f64::from_bits)
            .map_err(|_| "a malformed float".to_owned()),
        _ => Err("a malformed float".to_owned()),
    }
}

/// Decodes a value (bounded by the parser's own depth bound). A variant is refused: see
/// [`decode_in`].
pub(crate) fn decode(j: &J) -> Result<Value, String> {
    decode_in(j, None)
}

/// Decodes a value as [`decode`] does, and a variant by its names in `program` (refused
/// without one, or when the program has no such enum or variant, or the payload does not fit).
#[allow(
    clippy::too_many_lines,
    reason = "a match with one arm per kind of value"
)]
pub(crate) fn decode_in(j: &J, program: Option<&Prepared>) -> Result<Value, String> {
    let decode = |x: &J| decode_in(x, program);
    let bad = || "a malformed value on the tape".to_owned();
    let J::Arr(xs) = j else { return Err(bad()) };
    let Some(J::Str(t)) = xs.first() else {
        return Err(bad());
    };
    let arg = |i: usize| xs.get(i).ok_or_else(bad);
    let heap = Heap::unmetered();
    let fault = |f: crate::value::Fault| format!("{f:?}");
    Ok(match t.as_str() {
        "L" => {
            let J::Int(b) = arg(1)? else {
                return Err(bad());
            };
            let b = u32::try_from(*b).map_err(|_| bad())?;
            let v = decode(arg(2)?)?;
            let own = v.labels | Labels::from_bits(b);
            v.with_labels(own)
        }
        "u" => Value::unit(),
        "n" => Value::none(),
        "b" => match arg(1)? {
            J::Bool(b) => Value::bool(*b),
            _ => return Err(bad()),
        },
        "i" => match arg(1)? {
            J::Int(i) => Value::int(*i),
            _ => return Err(bad()),
        },
        "f" => Value::float(bits(arg(1)?)?),
        "d" => match arg(1)? {
            J::Int(i) => Value::duration(*i),
            _ => return Err(bad()),
        },
        "m" => match arg(1)? {
            J::Int(i) => Value::money(*i),
            _ => return Err(bad()),
        },
        "s" => match arg(1)? {
            J::Str(s) => Value::text(s),
            _ => return Err(bad()),
        },
        "l" | "t" => {
            let J::Arr(items) = arg(1)? else {
                return Err(bad());
            };
            let items = items.iter().map(decode).collect::<Result<Vec<_>, _>>()?;
            if t == "l" {
                Value::list(items).map_err(fault)?
            } else {
                Value::tuple(items).map_err(fault)?
            }
        }
        "c" => {
            return Err("a `Computed` cannot be restored: only an evaluator makes one".to_owned());
        }
        "e" => {
            let (Some(J::Str(en)), Some(J::Str(variant))) = (xs.get(1), xs.get(2)) else {
                return Err(bad());
            };
            if xs.len() > 4 {
                return Err(bad());
            }
            let Some(p) = program else {
                return Err(format!(
                    "the variant `{en}.{variant}` cannot be restored without its program"
                ));
            };
            let e = enum_named(p, en)
                .ok_or_else(|| format!("the program has no single enum `{en}`"))?;
            let payload = xs.get(3).map(decode).transpose()?;
            p.variant_value(e, variant, payload)
                .map_err(|f| format!("the variant `{en}.{variant}`: {f:?}"))?
        }
        "r" => {
            let J::Obj(m) = arg(1)? else {
                return Err(bad());
            };
            let fields = m
                .iter()
                .map(|(k, v)| Ok((k.as_str(), decode(v)?)))
                .collect::<Result<Vec<_>, String>>()?;
            Value::record(fields).map_err(fault)?
        }
        "jn" => Value::new_json(&heap, Json::Null).map_err(fault)?,
        "jb" => match arg(1)? {
            J::Bool(b) => Value::new_json(&heap, Json::Bool(*b)).map_err(fault)?,
            _ => return Err(bad()),
        },
        "ji" => match arg(1)? {
            J::Int(i) => Value::new_json(&heap, Json::Int(*i)).map_err(fault)?,
            _ => return Err(bad()),
        },
        "jf" => Value::new_json(&heap, Json::Float(bits(arg(1)?)?)).map_err(fault)?,
        "js" => match arg(1)? {
            J::Str(s) => Value::new_json(&heap, Json::Str(Str::plain(s))).map_err(fault)?,
            _ => return Err(bad()),
        },
        "ja" => {
            let J::Arr(items) = arg(1)? else {
                return Err(bad());
            };
            let items = items.iter().map(decode).collect::<Result<Vec<_>, _>>()?;
            let l = List::from_vec(&heap, items).map_err(fault)?;
            Value::new_json(&heap, Json::Array(l)).map_err(fault)?
        }
        "jo" => {
            let J::Arr(items) = arg(1)? else {
                return Err(bad());
            };
            let mut entries = Vec::with_capacity(items.len());
            for it in items {
                let J::Arr(kv) = it else { return Err(bad()) };
                let [k, v] = kv.as_slice() else {
                    return Err(bad());
                };
                entries.push((decode(k)?, decode(v)?));
            }
            Value::new_json(&heap, Json::Object(entries.into())).map_err(fault)?
        }
        _ => return Err(bad()),
    })
}

/// Whether an encoded value holds a variant (`["e",…]`) anywhere.
pub(crate) fn holds_variant(j: &J) -> bool {
    let J::Arr(xs) = j else { return false };
    let Some(J::Str(t)) = xs.first() else {
        return false;
    };
    match (t.as_str(), xs.get(1)) {
        ("e", _) => true,
        ("L", _) => xs.get(2).is_some_and(holds_variant),
        ("l" | "t" | "ja", Some(J::Arr(items))) => items.iter().any(holds_variant),
        ("jo", Some(J::Arr(items))) => items.iter().any(|kv| match kv {
            J::Arr(kv) => kv.iter().any(holds_variant),
            _ => false,
        }),
        ("r" | "c", Some(J::Obj(m))) => m.iter().any(|(_, v)| holds_variant(v)),
        _ => false,
    }
}

/// An encoded value without its labels: what [`encode`] writes for a digest, from what it
/// wrote with them (a label only ever wraps a value, `["L",bits,…]`).
pub(crate) fn unlabelled(j: &J) -> J {
    let J::Arr(xs) = j else { return j.clone() };
    let Some(J::Str(t)) = xs.first() else {
        return j.clone();
    };
    let each = |items: &[J]| J::Arr(items.iter().map(unlabelled).collect());
    match (t.as_str(), xs.get(1)) {
        ("L", _) => xs.get(2).map_or_else(|| j.clone(), unlabelled),
        ("l" | "t" | "ja", Some(J::Arr(items))) => tag(t, [each(items)]),
        ("jo", Some(J::Arr(items))) => tag(
            t,
            [J::Arr(
                items
                    .iter()
                    .map(|kv| match kv {
                        J::Arr(kv) => each(kv),
                        other => other.clone(),
                    })
                    .collect(),
            )],
        ),
        ("r" | "c", Some(J::Obj(m))) => tag(
            t,
            [J::Obj(
                m.iter().map(|(k, v)| (k.clone(), unlabelled(v))).collect(),
            )],
        ),
        ("e", _) => J::Arr(
            xs.iter()
                .enumerate()
                .map(|(i, x)| if i == 3 { unlabelled(x) } else { x.clone() })
                .collect(),
        ),
        _ => j.clone(),
    }
}

/// A host error on the tape.
pub(crate) fn encode_error(e: &HostError) -> J {
    let text = |k: &str, m: &str| {
        J::Obj(vec![
            ("err".to_owned(), J::Str(k.to_owned())),
            ("msg".to_owned(), J::Str(m.to_owned())),
        ])
    };
    match e {
        HostError::Denied { by, message } => J::Obj(vec![
            ("err".to_owned(), J::Str("denied".to_owned())),
            ("by".to_owned(), J::Str(by.name().to_owned())),
            ("msg".to_owned(), J::Str(message.clone())),
        ]),
        HostError::ToolFailed { message, data } => J::Obj(vec![
            ("err".to_owned(), J::Str("tool_failed".to_owned())),
            ("msg".to_owned(), J::Str(message.value.clone())),
            ("l".to_owned(), J::Int(i64::from(message.labels.bits()))),
            (
                "data".to_owned(),
                encode(data, true).unwrap_or_else(|_| tag("u", [])),
            ),
        ]),
        HostError::ModelFailed { message } => J::Obj(vec![
            ("err".to_owned(), J::Str("model_failed".to_owned())),
            ("msg".to_owned(), J::Str(message.value.clone())),
            ("l".to_owned(), J::Int(i64::from(message.labels.bits()))),
        ]),
        HostError::Timeout { message } => text("timeout", message),
        HostError::NotFound { message } => text("not_found", message),
        HostError::Unsupported { message } => text("unsupported", message),
        HostError::Invalid { message } => text("invalid", message),
        HostError::RateLimited { message } => text("rate_limited", message),
        HostError::Cancelled(o) => text("cancelled", o.name()),
    }
}

/// Decodes a host error.
pub(crate) fn decode_error(j: &J) -> Result<HostError, String> {
    let bad = || "a malformed error on the tape".to_owned();
    let msg = j.str("msg").ok_or_else(bad)?.to_owned();
    let labels = Labels::from_bits(j.int("l").and_then(|l| u32::try_from(l).ok()).unwrap_or(0));
    Ok(match j.str("err").ok_or_else(bad)? {
        "denied" => {
            let by = j.str("by").ok_or_else(bad)?;
            let by = [
                DeniedBy::Rule,
                DeniedBy::Mode,
                DeniedBy::Floor,
                DeniedBy::User,
                DeniedBy::Hook,
                DeniedBy::Profile,
                DeniedBy::Attenuation,
                DeniedBy::Unattended,
                DeniedBy::Secrecy,
                DeniedBy::Sees,
            ]
            .into_iter()
            .find(|d| d.name() == by)
            .ok_or_else(bad)?;
            HostError::Denied { by, message: msg }
        }
        "tool_failed" => HostError::ToolFailed {
            message: Labelled::new(msg, labels),
            data: j.get("data").map(decode).transpose()?.unwrap_or_default(),
        },
        "model_failed" => HostError::ModelFailed {
            message: Labelled::new(msg, labels),
        },
        "timeout" => HostError::Timeout { message: msg },
        "not_found" => HostError::NotFound { message: msg },
        "unsupported" => HostError::Unsupported { message: msg },
        "invalid" => HostError::Invalid { message: msg },
        "rate_limited" => HostError::RateLimited { message: msg },
        "cancelled" => HostError::Cancelled(CancelOutcome::named(&msg).ok_or_else(bad)?),
        _ => return Err(bad()),
    })
}

/// The canonical text of a request: the built-in and its named arguments, without labels
/// (labels a replay adds to earlier answers must not change a request's digest).
pub(crate) fn request_text(builtin: &str, args: &[(Arc<str>, Value)]) -> String {
    let args = args
        .iter()
        .map(|(n, v)| (n.to_string(), encode(v, false).unwrap_or_else(J::Str)))
        .collect();
    J::Obj(vec![
        ("b".to_owned(), J::Str(builtin.to_owned())),
        ("a".to_owned(), J::Obj(args)),
    ])
    .text()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `Verified` is written as a fixed token: the digest, keyed per process, never reaches a
    /// tape's request digests (which cover an effect's arguments with this encoding), and the
    /// token decodes to no value.
    #[test]
    fn a_verified_is_encoded_as_a_fixed_token() {
        let digest = "ab".repeat(32);
        let v = Value::verified(&Heap::unmetered(), digest.clone()).unwrap();
        for labels in [false, true] {
            let text = encode(&v, labels).unwrap().text();
            assert!(text.contains(crate::value::VERIFIED_TOKEN), "{text}");
            assert!(!text.contains(&digest), "{text}");
        }
        let inside = Value::list(vec![v]).unwrap();
        let text = encode(&inside, false).unwrap().text();
        assert!(!text.contains(&digest), "{text}");
    }

    /// A `Quote` is written as the record it always was (the tag `"r"`), so the digests of a
    /// request or an output holding one are those of earlier tapes; it decodes to a plain
    /// record, never to a `Quote`.
    #[test]
    fn a_quote_is_encoded_as_its_record() {
        let heap = Heap::unmetered();
        let layout = Arc::new(crate::value::Layout {
            names: ["end", "start", "text"]
                .into_iter()
                .map(Arc::from)
                .collect(),
        });
        let items = vec![Value::int(7), Value::int(4), Value::text("cat")];
        let record = Value::new_record(&heap, Arc::clone(&layout), items.clone()).unwrap();
        let quote = Value::quote_of(&heap, layout, items).unwrap();
        for labels in [false, true] {
            let text = encode(&quote, labels).unwrap().text();
            assert_eq!(text, encode(&record, labels).unwrap().text());
            assert!(text.starts_with("[\"r\","), "{text}");
        }
        let back = decode(&encode(&quote, false).unwrap()).unwrap();
        assert!(matches!(back.repr, Repr::Record(_)));
    }
}
