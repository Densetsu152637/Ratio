//! `Json` values and the conversions that keep secrecy labels on their leaves (chapter 03,
//! "Secrecy": `json.encode` and `json.stringify` of a labelled value give labelled JSON, and
//! `json.decode` keeps them).
//!
//! A JSON node is a [`Value`] whose own labels are the node's; reading a child out of an
//! array or object adds the container's own labels, as for every container. `parse` labels
//! every node with the text's labels; `encode` gives each node the labels of the value it came
//! from; `decode` gives each value the labels of the node it came from; `write` renders text
//! whose labels the caller sets from the value's.

mod decoder;
mod parser;
#[cfg(test)]
mod refinement_tests;

use std::fmt::Write as _;

use ratio_ir::Type;

use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Fault, Json, MAX_DEPTH, Repr, Str, Value};

pub(crate) use decoder::{QuoteMode, decode, decode_quoted, decode_record_fields};
pub use parser::JSON_FROM_STR_HEAP;
pub(crate) use parser::{parse, parse_refinement, parse_unique};

/// The deepest JSON `parse` and `decode` accept (chapter 07: 128).
pub const MAX_JSON_DEPTH: usize = 128;

const MAX_REFINEMENT_JSON_BYTES: usize = 1024 * 1024;

pub(crate) fn quote(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub(crate) fn number(f: f64, out: &mut String) {
    if f.is_finite() {
        let _ = write!(out, "{f:?}");
    } else {
        out.push_str("null");
    }
}

fn key_text(p: &Prepared, k: &Value) -> String {
    match &k.repr {
        Repr::Str(s) => s.as_str().to_owned(),
        Repr::Variant(e, i, _) => p
            .enums
            .get(*e as usize)
            .and_then(|en| en.variants.get(*i as usize))
            .map_or_else(String::new, |v| v.json.to_string()),
        _ => crate::ops::show(p, k),
    }
}

/// Compact JSON for any value, without its type (for `text.show`, the `json` format spec and
/// printing results): records as objects with every field (`none` as `null`), tuples and
/// lists as arrays, maps as objects, variants as their `snake_case` names or `{"kind": …}`
/// objects, durations and money as their literal text.
/// Whether the text being written is already longer than any string may be: the writers
/// stop there, so rendering a large or widely shared value never builds more than that (the
/// caller then refuses the result as too long).
pub(crate) fn full(out: &str) -> bool {
    out.len() > crate::value::MAX_STR_BYTES
}

pub(crate) fn write(p: &Prepared, v: &Value, out: &mut String) {
    if full(out) {
        return;
    }
    match &v.repr {
        Repr::Unit | Repr::None => out.push_str("null"),
        Repr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Repr::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Repr::Float(f) => number(*f, out),
        Repr::Duration(d) => quote(&crate::ops::duration_text(*d), out),
        Repr::Money(m) => quote(&crate::ops::money_text(*m), out),
        Repr::Str(s) | Repr::Tool(s) => quote(s.as_str(), out),
        Repr::Range(r) => {
            let _ = write!(out, "[{},{}]", r.start, r.end);
        }
        Repr::Tuple(a) => array(p, a.items.iter(), out),
        Repr::List(l) => list_array(p, l, out),
        Repr::Record(r) | Repr::Computed(r) | Repr::Quote(r) => write_record(p, r, out),
        Repr::Map(m) => write_map(p, m, out),
        Repr::Variant(e, i, _) => write_unit_variant(p, *e, *i, out),
        Repr::VariantP(vd) => write_payload_variant(p, vd, out),
        Repr::Json(j) => write_json(p, &j.node, out),
        Repr::Item(_) | Repr::Builtin(_) | Repr::Closure(_) | Repr::Memo(_) | Repr::Native(_) => {
            quote("<fn>", out);
        }
        Repr::Prompt(_) => quote("<prompt>", out),
        Repr::Image(_) => quote(crate::value::IMAGE_TOKEN, out),
        // The digest is keyed per process: never written (`text.show`, interpolation).
        Repr::Verified(_) => quote(crate::value::VERIFIED_TOKEN, out),
        #[cfg(all(test, feature = "r6-token-pilot"))]
        Repr::CheckedArgs(_) => quote(crate::value::CHECKED_ARGUMENTS_DISPLAY, out),
    }
}

/// A record as an object with every field.
fn write_record(p: &Prepared, r: &crate::value::RecordData, out: &mut String) {
    out.push('{');
    for (i, (n, x)) in r.layout.names.iter().zip(r.items.iter()).enumerate() {
        if full(out) {
            return;
        }
        if i > 0 {
            out.push(',');
        }
        quote(n, out);
        out.push(':');
        write(p, x, out);
    }
    out.push('}');
}

/// A map as an object keyed by the text of its keys.
fn write_map(p: &Prepared, m: &crate::pmap::Map, out: &mut String) {
    out.push('{');
    let mut cursor = m.cursor();
    let mut first = true;
    while let Some((k, x)) = cursor.next() {
        if full(out) {
            return;
        }
        if !first {
            out.push(',');
        }
        first = false;
        quote(&key_text(p, &k), out);
        out.push(':');
        write(p, &x, out);
    }
    out.push('}');
}

/// A variant without a payload: its name when every variant of the enum is bare, else
/// `{"kind": …}`.
fn write_unit_variant(p: &Prepared, e: u32, i: u32, out: &mut String) {
    let en = p.enums.get(e as usize);
    let name = en
        .and_then(|en| en.variants.get(i as usize))
        .map_or_else(String::new, |v| v.json.to_string());
    if en.is_some_and(|en| en.unit_only) {
        quote(&name, out);
    } else {
        out.push_str("{\"kind\":");
        quote(&name, out);
        out.push('}');
    }
}

/// A variant with a payload: `{"kind": …}` followed by the fields of a record payload.
fn write_payload_variant(p: &Prepared, vd: &crate::value::VariantData, out: &mut String) {
    let name = p
        .enums
        .get(vd.enum_ as usize)
        .and_then(|en| en.variants.get(vd.index as usize))
        .map_or_else(String::new, |v| v.json.to_string());
    out.push_str("{\"kind\":");
    quote(&name, out);
    if let Repr::Record(r) = &vd.payload.repr {
        for (n, x) in r.layout.names.iter().zip(r.items.iter()) {
            out.push(',');
            quote(n, out);
            out.push(':');
            write(p, x, out);
        }
    }
    out.push('}');
}

fn array<'a>(p: &Prepared, items: impl Iterator<Item = &'a Value>, out: &mut String) {
    out.push('[');
    for (i, x) in items.enumerate() {
        if full(out) {
            return;
        }
        if i > 0 {
            out.push(',');
        }
        write(p, x, out);
    }
    out.push(']');
}

fn list_array(p: &Prepared, l: &List, out: &mut String) {
    out.push('[');
    let mut cursor = l.cursor();
    let mut first = true;
    while let Some(x) = cursor.next() {
        if full(out) {
            return;
        }
        if !first {
            out.push(',');
        }
        first = false;
        write(p, &x, out);
    }
    out.push(']');
}

/// JSON data written without a program (a host's view of a `Json` value: a tool call's
/// arguments): `Json`, text, numbers, booleans, `none`, lists and records; anything else (which
/// no `Json` value holds) is written `null`.
pub(crate) fn write_data(v: &Value, out: &mut String) {
    if full(out) {
        return;
    }
    let items = |xs: Vec<Value>, out: &mut String| {
        out.push('[');
        for (i, x) in xs.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_data(x, out);
        }
        out.push(']');
    };
    match &v.repr {
        Repr::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Repr::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Repr::Float(f) => number(*f, out),
        Repr::Str(s) | Repr::Tool(s) => quote(s.as_str(), out),
        Repr::List(_) => items(v.elements().unwrap_or_default(), out),
        Repr::Record(r) => {
            out.push('{');
            for (i, (n, x)) in r.layout.names.iter().zip(r.items.iter()).enumerate() {
                if i > 0 {
                    out.push(',');
                }
                quote(n, out);
                out.push(':');
                write_data(x, out);
            }
            out.push('}');
        }
        Repr::Json(j) => match &j.node {
            Json::Null => out.push_str("null"),
            Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Json::Int(i) => {
                let _ = write!(out, "{i}");
            }
            Json::Float(f) => number(*f, out),
            Json::Str(s) => quote(s.as_str(), out),
            Json::Array(_) => items(v.elements().unwrap_or_default(), out),
            Json::Object(entries) => {
                out.push('{');
                for (i, (k, x)) in entries.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    quote(k.as_text().unwrap_or(""), out);
                    out.push(':');
                    write_data(x, out);
                }
                out.push('}');
            }
        },
        _ => out.push_str("null"),
    }
}

fn write_json(p: &Prepared, j: &Json, out: &mut String) {
    match j {
        Json::Null => out.push_str("null"),
        Json::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Json::Int(i) => {
            let _ = write!(out, "{i}");
        }
        Json::Float(f) => number(*f, out),
        Json::Str(s) => quote(s.as_str(), out),
        Json::Array(l) => list_array(p, l, out),
        Json::Object(entries) => {
            out.push('{');
            for (i, (k, x)) in entries.iter().enumerate() {
                if full(out) {
                    return;
                }
                if i > 0 {
                    out.push(',');
                }
                quote(k.as_text().unwrap_or(""), out);
                out.push(':');
                write(p, x, out);
            }
            out.push('}');
        }
    }
}

// ---- encode ----

/// Type parameters bound while walking a generic enum's payload.
type Env<'a> = &'a [(String, u32)];

fn resolve<'a>(p: &'a Prepared, mut ty: u32, env: Env<'_>) -> Option<&'a Type> {
    for _ in 0..64 {
        match p.types.get(ty as usize)? {
            Type::Param(name) => ty = env.iter().find(|(n, _)| n == name)?.1,
            t => return Some(t),
        }
    }
    None
}

fn enum_env(p: &Prepared, e: u32, args: &[u32]) -> Vec<(String, u32)> {
    p.enums
        .get(e as usize)
        .map(|en| {
            en.params
                .iter()
                .cloned()
                .zip(args.iter().copied())
                .collect()
        })
        .unwrap_or_default()
}

/// What encoding one value passes down to its parts.
struct EncodeCtx<'a> {
    p: &'a Prepared,
    heap: &'a Heap,
    env: Env<'a>,
    /// The depth of the value being encoded; its parts are one deeper.
    depth: u32,
}

impl EncodeCtx<'_> {
    /// A part of the value, as `Json` of type `ty`.
    fn child(&self, v: &Value, ty: u32) -> Result<Value, Fault> {
        encode(self.p, self.heap, v, ty, self.env, self.depth + 1)
    }

    /// The parts, each with its type, as a JSON array.
    fn array<'v>(&self, parts: impl Iterator<Item = (&'v Value, u32)>) -> Result<Json, Fault> {
        let mut items = Vec::new();
        for (x, ty) in parts {
            items.push(self.child(x, ty)?);
        }
        Ok(Json::Array(List::from_vec(self.heap, items)?))
    }

    /// A record of the type's `fields` as a JSON object; an optional field that is absent is
    /// left out.
    fn record(
        &self,
        fields: &[ratio_ir::FieldType],
        r: &crate::value::RecordData,
    ) -> Result<Json, Fault> {
        let mut entries = Vec::new();
        for f in fields {
            let x = r
                .layout
                .index(&f.name)
                .and_then(|i| r.items.get(i))
                .cloned()
                .unwrap_or_else(Value::none);
            if f.optional && x.is_none() {
                continue;
            }
            let k = Value::new_text(self.heap, f.name.clone())?;
            entries.push((k, self.child(&x, f.ty)?));
        }
        Ok(Json::Object(entries.into_boxed_slice()))
    }

    /// A map as a JSON object keyed by the text of its keys, its values of type `vt`.
    fn map(&self, m: &crate::pmap::Map, vt: u32) -> Result<Json, Fault> {
        let mut entries = Vec::new();
        let mut pairs = Vec::new();
        m.for_each(&mut |k, x| pairs.push((k.clone(), x.clone())));
        for (k, x) in pairs {
            let key = Value::new_text(self.heap, key_text(self.p, &k))?.with_labels(k.labels);
            entries.push((key, self.child(&x, vt)?));
        }
        Ok(Json::Object(entries.into_boxed_slice()))
    }
}

/// A `Quote`'s record as a JSON object.
fn encode_quote(heap: &Heap, r: &crate::value::RecordData) -> Result<Json, Fault> {
    let mut entries = Vec::new();
    for (name, x) in r.layout.names.iter().zip(r.items.iter()) {
        let node = match &x.repr {
            Repr::Str(s) => Json::Str(s.clone()),
            Repr::Int(i) => Json::Int(*i),
            Repr::List(l) => {
                let mut items = Vec::new();
                for e in l.to_vec() {
                    let Repr::Int(i) = e.repr else {
                        return Err(Fault::Invalid("a malformed `Quote`".to_owned()));
                    };
                    items.push(Value::new_json(heap, Json::Int(i))?);
                }
                Json::Array(List::from_vec(heap, items)?)
            }
            _ => return Err(Fault::Invalid("a malformed `Quote`".to_owned())),
        };
        let k = Value::new_text(heap, name.to_string())?;
        entries.push((k, Value::new_json(heap, node)?.with_labels(x.labels)));
    }
    Ok(Json::Object(entries.into_boxed_slice()))
}

/// A `Computed`'s record as a JSON object: its `value` as the type says, the rest by shape.
fn encode_computed(
    ctx: &EncodeCtx<'_>,
    r: &crate::value::RecordData,
    inner: u32,
    labels: Labels,
) -> Result<Json, Fault> {
    let mut entries = Vec::new();
    for (name, x) in r.layout.names.iter().zip(r.items.iter()) {
        let labelled = x.clone().with_labels(x.labels | labels);
        let node = if &**name == "value" {
            ctx.child(&labelled, inner)?
        } else {
            encode_plain(ctx.p, ctx.heap, &labelled, ctx.depth + 1)?
        };
        let k = Value::new_text(ctx.heap, name.to_string())?;
        entries.push((k, node));
    }
    Ok(Json::Object(entries.into_boxed_slice()))
}

/// A variant without a payload: its name, or `{"kind": …}` unless every variant is bare.
fn encode_unit_variant(p: &Prepared, heap: &Heap, e: u32, i: u32) -> Result<Json, Fault> {
    let name = variant_json(p, e, i);
    if p.enums.get(e as usize).is_some_and(|en| en.unit_only) {
        Ok(Json::Str(Str::new(heap, name)?))
    } else {
        let k = Value::new_text(heap, "kind".to_owned())?;
        let n = Value::new_json(heap, Json::Str(Str::new(heap, name)?))?;
        Ok(Json::Object(vec![(k, n)].into_boxed_slice()))
    }
}

/// A variant with a payload: `{"kind": …}` and the fields of a record payload.
fn encode_payload_variant(
    ctx: &EncodeCtx<'_>,
    e: u32,
    args: &[u32],
    vd: &crate::value::VariantData,
) -> Result<Json, Fault> {
    let (p, heap) = (ctx.p, ctx.heap);
    let env2 = enum_env(p, e, args);
    let name = variant_json(p, vd.enum_, vd.index);
    let k = Value::new_text(heap, "kind".to_owned())?;
    let n = Value::new_json(heap, Json::Str(Str::new(heap, name)?))?;
    let mut entries = vec![(k, n)];
    if let (Some(pt), Repr::Record(r)) = (payload_type(p, e, vd.index), &vd.payload.repr)
        && let Some(Type::Record(fields)) = p.types.get(pt as usize)
    {
        for f in fields {
            let x = r
                .layout
                .index(&f.name)
                .and_then(|i| r.items.get(i))
                .cloned()
                .unwrap_or_else(Value::none)
                .with_labels(vd.payload.labels);
            if f.optional && x.is_none() {
                continue;
            }
            let key = Value::new_text(heap, f.name.clone())?;
            entries.push((key, encode(p, heap, &x, f.ty, &env2, ctx.depth + 1)?));
        }
    }
    Ok(Json::Object(entries.into_boxed_slice()))
}

/// `json.encode::<T>(v)`: a schema-able value as `Json`, each node labelled as the value it
/// came from (chapter 03).
pub(crate) fn encode(
    p: &Prepared,
    heap: &Heap,
    v: &Value,
    ty: u32,
    env: Env<'_>,
    depth: u32,
) -> Result<Value, Fault> {
    if depth > MAX_DEPTH {
        return Err(Fault::Depth);
    }
    crate::work::add(1);
    let labels = v.labels;
    let t = resolve(p, ty, env).cloned().unwrap_or(Type::Error);
    let ctx = EncodeCtx {
        p,
        heap,
        env,
        depth,
    };
    let node = match (&t, &v.repr) {
        (Type::Option(_), Repr::None) => Json::Null,
        (Type::Option(inner) | Type::Untrusted(inner) | Type::Secret(inner), _) => {
            return encode(p, heap, v, *inner, env, depth);
        }
        (Type::Json, Repr::Json(_)) => return Ok(v.clone()),
        (_, Repr::Str(s)) => Json::Str(s.clone()),
        (_, Repr::Int(i)) => Json::Int(*i),
        (_, Repr::Float(f)) if f.is_finite() => Json::Float(*f),
        (_, Repr::Float(_)) => {
            return Err(Fault::Invalid(
                "a non-finite Float has no JSON form".to_owned(),
            ));
        }
        (_, Repr::Bool(b)) => Json::Bool(*b),
        (_, Repr::Unit | Repr::None) => Json::Null,
        (_, Repr::Duration(d)) => Json::Str(Str::new(heap, crate::ops::duration_text(*d))?),
        (_, Repr::Money(m)) => Json::Str(Str::new(heap, crate::ops::money_text(*m))?),
        (Type::List(elem), Repr::List(l)) => ctx.array(l.to_vec().iter().map(|x| (x, *elem)))?,
        (Type::Tuple(ts), Repr::Tuple(a)) => ctx.array(a.items.iter().zip(ts.iter().copied()))?,
        (Type::Record(fields), Repr::Record(r)) => ctx.record(fields, r)?,
        // A `Quote` encodes as its record (for logs and events); it never decodes back.
        (Type::Quote, Repr::Quote(r)) => encode_quote(heap, r)?,
        // A `Computed` encodes as its record (for logs and events); it never decodes back.
        (Type::Computed(inner), Repr::Computed(r)) => encode_computed(&ctx, r, *inner, labels)?,
        (Type::Map(_, vt), Repr::Map(m)) => ctx.map(m, *vt)?,
        (Type::Enum(e, _), Repr::Variant(_, i, _)) => encode_unit_variant(p, heap, *e, *i)?,
        (Type::Enum(e, args), Repr::VariantP(vd)) => encode_payload_variant(&ctx, *e, args, vd)?,
        (_, Repr::Json(_)) => return Ok(v.clone()),
        _ => {
            return Err(Fault::Invalid(format!(
                "a {} has no JSON form",
                v.kind_name()
            )));
        }
    };
    Ok(Value::new_json(heap, node)?.with_labels(labels))
}

/// A value of a type the program's tables may not name (a `Computed`'s `kind`, `by`, `object`
/// and `used`), as JSON by its shape: text, an enum variant (as `json.encode` writes one), and
/// lists of them.
fn encode_plain(p: &Prepared, heap: &Heap, v: &Value, depth: u32) -> Result<Value, Fault> {
    if depth > MAX_DEPTH {
        return Err(Fault::Depth);
    }
    let labels = v.labels;
    let node = match &v.repr {
        Repr::Str(s) => Json::Str(s.clone()),
        Repr::Variant(e, i, _) => {
            let name = variant_json(p, *e, *i);
            if p.enums.get(*e as usize).is_some_and(|en| en.unit_only) {
                Json::Str(Str::new(heap, name)?)
            } else {
                let k = Value::new_text(heap, "kind".to_owned())?;
                let n = Value::new_json(heap, Json::Str(Str::new(heap, name)?))?;
                Json::Object(vec![(k, n)].into_boxed_slice())
            }
        }
        Repr::VariantP(vd) => {
            let k = Value::new_text(heap, "kind".to_owned())?;
            let n = Value::new_json(
                heap,
                Json::Str(Str::new(heap, variant_json(p, vd.enum_, vd.index))?),
            )?;
            let mut entries = vec![(k, n)];
            if let Repr::Record(r) = &vd.payload.repr {
                for (name, x) in r.layout.names.iter().zip(r.items.iter()) {
                    let key = Value::new_text(heap, name.to_string())?;
                    let x = x.clone().with_labels(vd.payload.labels);
                    entries.push((key, encode_plain(p, heap, &x, depth + 1)?));
                }
            }
            Json::Object(entries.into_boxed_slice())
        }
        Repr::List(l) => {
            let mut items = Vec::new();
            for x in l.to_vec() {
                items.push(encode_plain(p, heap, &x, depth + 1)?);
            }
            Json::Array(List::from_vec(heap, items)?)
        }
        _ => {
            return Err(Fault::Invalid(format!(
                "a {} has no JSON form",
                v.kind_name()
            )));
        }
    };
    Ok(Value::new_json(heap, node)?.with_labels(labels))
}

fn variant_json(p: &Prepared, e: u32, i: u32) -> String {
    p.enums
        .get(e as usize)
        .and_then(|en| en.variants.get(i as usize))
        .map_or_else(String::new, |v| v.json.to_string())
}

/// The payload record type of a variant, from the program's enum table.
fn payload_type(p: &Prepared, e: u32, i: u32) -> Option<u32> {
    p.enums
        .get(e as usize)?
        .variants
        .get(i as usize)?
        .payload_ty
}

/// A lookup in a JSON node: the child found (with the container's own labels and, for an
/// object, its key's), or `none` labelled with everything the miss depended on (every key the
/// key was compared with).
fn child(cur: &Value, key: Option<&str>, at: Option<u64>) -> Result<Value, Value> {
    let miss = || Value::none().with_labels(cur.quick());
    let Repr::Json(n) = &cur.repr else {
        return Err(miss());
    };
    let found = match (&n.node, key, at) {
        (Json::Object(entries), Some(k), _) => {
            crate::work::add(entries.len() as u64);
            entries
                .iter()
                .find(|(k2, _)| crate::work::key_is(k2, k))
                .map(|(k2, v)| v.clone().with_labels(k2.labels))
        }
        (Json::Array(l), _, Some(i)) => l.get(i).cloned(),
        _ => None,
    };
    found.map(|v| v.with_labels(cur.labels)).ok_or_else(miss)
}

/// `json.get(j, pointer)`: the node at an RFC 6901 pointer, with the labels of every container
/// and key on the way; `none` (labelled) when there is none.
pub(crate) fn get(j: &Value, pointer: &str) -> Result<Value, Fault> {
    if pointer.is_empty() {
        return Ok(j.clone());
    }
    // A pointer with more tokens than values nest deep names nothing: a miss, without
    // splitting it (a pointer of 16 MiB of slashes would make millions of tokens).
    if pointer.bytes().filter(|b| *b == b'/').count() > crate::jsonedit::MAX_TOKENS {
        return crate::jsonedit::tokens_checked(pointer)
            .map(|()| Value::none().with_labels(j.quick()));
    }
    let mut cur = j.clone();
    for token in crate::jsonedit::tokens(pointer)? {
        let at = crate::jsonedit::index_token(&token);
        match child(&cur, Some(token.as_str()), at) {
            Ok(v) => cur = v,
            Err(miss) => return Ok(miss),
        }
    }
    Ok(cur)
}

/// `j[i]` on `Json`: an object's field by text, an array's element by index (a labelled `none`
/// when absent).
pub(crate) fn index(j: &Value, i: &Value) -> Value {
    let (key, at) = match &i.repr {
        Repr::Str(k) => (Some(k.as_str()), None),
        Repr::Int(x) => (None, u64::try_from(*x).ok()),
        _ => (None, None),
    };
    child(j, key, at).unwrap_or_else(|miss| miss)
}
