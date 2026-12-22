//! Schemas and type digests (chapter 03, "Types are schemas" and "Type digests").
//!
//! A type built only from scalars, text, options, lists, tuples, records, maps, enums and
//! `Json` is **schema-able**. Its JSON Schema (draft 2020-12) is derived mechanically by
//! chapter 03's table, with the labels dropped (`Untrusted<T>` and `Secret<T>` have `T`'s
//! schema) and the field descriptions and refinements (`@len`, `@range`, `@pattern`,
//! `@example`) of the record's declaration added. The output is canonical JSON text: no
//! whitespace, keys in a fixed order (below), so equal types give equal bytes on every
//! platform.
//!
//! - Object keys come in this order: `$ref`, `type`, `const`, `enum`, `anyOf`, `oneOf`,
//!   `properties`, `required`, `additionalProperties`, `propertyNames`, `prefixItems`,
//!   `items`, `pattern`, then a field's `description`, `minItems`, `maxItems`, `minLength`, `minimum`,
//!   `maximum`, `pattern`, `examples`, and last, at the root only, `$defs`.
//! - `()` is `{"type":"null"}`. Record properties are in field-name order; a field declared
//!   `b?: B` or `b: B?` is not `required` and has `B`'s schema.
//! - A unit-only enum is a `string` with the variant names in `snake_case`; another enum is a
//!   `oneOf` of objects whose `kind` is the variant's name in `snake_case`, in declaration
//!   order. An enum that contains itself is written once under `$defs` and referred to by
//!   `$ref`, named by its name, or, when an earlier definition took that name, the first of
//!   `Name_2`, `Name_3`, … still free.
//! - `Map<K, V>` is an `object` with `additionalProperties: V`; a key type other than text
//!   adds `propertyNames` (`^-?[0-9]+$` for `Int`, the names for `Bool` and unit-only enums).
//!
//! **Type digests** are `sha256` over a canonical form that keeps the labels, so `Str` and
//! `Untrusted<Str>` digest differently, and leaves out descriptions and refinements: a digest
//! is a key for the *structure* of the values (state, caches), and a changed description or
//! `@len` does not make stored values another type. `@range` bounds are written as the
//! decimal literals of the source (`1.5`, `-3`), never reformatted. The form is `ratio-type-1;` followed by the type's form
//! and then, for each enum met (numbered in the order first met, depth first, left to right),
//! `;#n=` and its definition:
//!
//! ```text
//! bool  int  float  duration  money  str  user_text  brief  json  quote  unit
//! untrusted(T)  secret(T)  opt(T)  list(T)  map(K,V)  tuple(A,B,…)
//! record("a":A,"b"?:B)       fields in name order, names as JSON strings
//! #n                         the n-th enum met (its arguments substituted)
//! #n= "Name"{"v1","v2":record(…),…}   variants in declaration order
//! ```
//!
//! Both are bounded: the work is linear in the type's shared structure, the output is at most
//! [`MAX_SCHEMA_BYTES`], and nesting deeper than [`MAX_SCHEMA_DEPTH`] is refused.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use crate::types::{Ty, TypeId, Types};

mod form;
mod meta;
mod regex_subset;
mod writer;

pub use regex_subset::regex_problem;

use form::FormWriter;
use writer::{J, SchemaWriter};

/// The sentence every `Quote`'s schema starts its description with (chapter 03).
pub const QUOTE_DESCRIPTION: &str =
    "Copy this exactly as written in the source text, word for word.";

/// The largest schema or canonical form written, in bytes.
pub const MAX_SCHEMA_BYTES: usize = 1 << 20;

/// The deepest nesting a schema or canonical form is written to.
pub const MAX_SCHEMA_DEPTH: usize = 256;

/// The work budget of one schema or digest query after the check.
const QUERY_FUEL: u64 = 2_000_000;

/// Why a type has no schema or digest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SchemaError {
    /// The type is not schema-able; the text says which part is not.
    NotSchemaable(String),
    /// The schema or form would be larger or deeper than the bounds.
    TooLarge,
}

impl std::fmt::Display for SchemaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SchemaError::NotSchemaable(why) => f.write_str(why),
            SchemaError::TooLarge => f.write_str("its schema is too large or too deep to write"),
        }
    }
}

/// A type digest: `sha256` of the canonical form.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest(pub [u8; 32]);

impl Digest {
    /// The digest as lower-case hexadecimal.
    #[must_use]
    pub fn hex(&self) -> String {
        crate::sha256::hex(&self.0)
    }
}

/// `name` in `snake_case`: an underscore before each upper-case letter that follows a
/// lower-case letter or digit, or that starts a word after an acronym (`HTTPError` is
/// `http_error`), and every letter lower case.
#[must_use]
pub fn snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, c) in chars.iter().enumerate() {
        if c.is_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(|n| n.is_lowercase());
            if prev.is_lowercase() || prev.is_ascii_digit() || (prev.is_uppercase() && next_lower) {
                out.push('_');
            }
        }
        out.extend(c.to_lowercase());
    }
    out
}

/// Writes `s` as a JSON string.
pub(crate) fn json_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Runs `f` with a fresh work budget, restoring the table's afterwards.
fn with_fuel<R>(types: &mut Types, f: impl FnOnce(&mut Types) -> R) -> R {
    let saved = types.fuel;
    types.fuel = QUERY_FUEL;
    let out = f(types);
    types.fuel = saved;
    out
}

/// What `t`'s payloads and parts are, for the walks below.
enum Shape {
    Leaf,
    Not(&'static str),
    Parts(Vec<TypeId>),
}

fn shape(types: &mut Types, t: TypeId) -> Shape {
    if types.is_locked(t) {
        return Shape::Not("a `Locked`, which only commitment-checked refinement returns");
    }
    match types.get(t).clone() {
        Ty::Unit
        | Ty::Bool
        | Ty::Int
        | Ty::Float
        | Ty::Duration
        | Ty::Money
        | Ty::Str
        | Ty::UserText
        | Ty::Brief
        | Ty::UntrustedStr
        | Ty::Quote
        | Ty::Json => Shape::Leaf,
        Ty::Verified => Shape::Not("a `Verified`, which only `model.verify_example` makes"),
        // Written as its record by `json.encode`, `log` and `event`; a model's reply type is
        // refused for holding one (`C0057`), so no schema of it ever reaches a model.
        Ty::Option(a) | Ty::List(a) | Ty::Secret(a) | Ty::Computed(a) => Shape::Parts(vec![a]),
        Ty::Map(k, v) => {
            if !types.is_map_key(k) || matches!(types.get(k), Ty::Param(_) | Ty::Var(_)) {
                return Shape::Not("a map whose key type has no schema");
            }
            Shape::Parts(vec![k, v])
        }
        Ty::Tuple(ts) => Shape::Parts(ts.to_vec()),
        Ty::Record(fields) => Shape::Parts(fields.iter().map(|f| f.ty).collect()),
        Ty::Untrusted(inner) => match types.get(inner) {
            Ty::Enum(..) => enum_parts(types, t),
            _ => Shape::Not("a type parameter"),
        },
        Ty::Enum(..) => enum_parts(types, t),
        Ty::Error => Shape::Not("a type with an error"),
        Ty::Never => Shape::Not("`Never`, which has no values"),
        Ty::Image => Shape::Not("an image"),
        Ty::Prompt | Ty::TrustedPrompt => Shape::Not("a prompt"),
        Ty::Transcript => Shape::Not("a transcript"),
        Ty::Range => Shape::Not("a range"),
        Ty::ToolName | Ty::ToolSet => Shape::Not("a tool name or set"),
        Ty::Handle(_) | Ty::Task(_) => Shape::Not("a handle"),
        Ty::Fn(..) | Ty::Harness(..) => Shape::Not("a function or harness"),
        Ty::Param(_) | Ty::Var(_) => Shape::Not("a type parameter"),
    }
}

fn enum_parts(types: &mut Types, t: TypeId) -> Shape {
    let Some(id) = types.as_enum(t) else {
        return Shape::Not("an enum");
    };
    let def = types.enum_def(id);
    let mut names: HashSet<String> = HashSet::new();
    for v in &def.variants {
        if !names.insert(snake_case(&v.name)) {
            return Shape::Not("an enum two of whose variants have the same `snake_case` name");
        }
    }
    let count = def.variants.len();
    let mut parts = Vec::new();
    for i in 0..count {
        if let Some(p) = types.payload(t, i) {
            let kind_field = match types.get(p) {
                Ty::Record(fields) => fields.iter().any(|f| &*f.name == "kind"),
                _ => false,
            };
            if kind_field {
                return Shape::Not("an enum with a payload field named `kind`");
            }
            parts.push(p);
        }
    }
    Shape::Parts(parts)
}

/// Whether `t` is schema-able, or which part of it is not. Linear in the type's shared
/// structure; out of budget, not schema-able.
pub(crate) fn schema_able(types: &mut Types, t: TypeId) -> Result<(), String> {
    let mut seen: HashSet<TypeId> = HashSet::new();
    let mut work = vec![t];
    while let Some(x) = work.pop() {
        if !seen.insert(x) {
            continue;
        }
        if !types.burn() {
            return Err("it is too large to check".to_owned());
        }
        match shape(types, x) {
            Shape::Leaf => {}
            Shape::Not(why) => {
                let shown = types.display(x);
                return Err(if x == t {
                    format!("it is {why}")
                } else {
                    format!("it holds `{shown}`, {why}")
                });
            }
            Shape::Parts(parts) => work.extend(parts),
        }
    }
    Ok(())
}

/// The JSON Schema of `t` (see the module documentation for its canonical form).
///
/// # Errors
///
/// When `t` is not schema-able, or its schema would exceed the bounds.
pub fn schema(types: &mut Types, t: TypeId) -> Result<String, SchemaError> {
    with_fuel(types, |types| {
        schema_able(types, t).map_err(SchemaError::NotSchemaable)?;
        let mut w = SchemaWriter {
            types,
            defs: Vec::new(),
            size: 0,
        };
        w.find_recursive(t)?;
        let root = w.schema(t, 0)?;
        let mut defs = Vec::new();
        for (e, name) in w.defs.clone() {
            defs.push((name, w.body(e, 1)?));
        }
        let root = match root {
            J::Obj(mut pairs) if !defs.is_empty() => {
                pairs.push(("$defs", J::Map(defs)));
                J::Obj(pairs)
            }
            other => other,
        };
        let mut out = String::new();
        root.write(&mut out);
        if out.len() > MAX_SCHEMA_BYTES {
            return Err(SchemaError::TooLarge);
        }
        Ok(out)
    })
}

/// The canonical form of `t` that its digest is taken over (see the module documentation).
///
/// # Errors
///
/// When `t` is not schema-able, or its form would exceed the bounds.
pub fn canonical_form(types: &mut Types, t: TypeId) -> Result<String, SchemaError> {
    with_fuel(types, |types| {
        schema_able(types, t).map_err(SchemaError::NotSchemaable)?;
        let mut f = FormWriter {
            types,
            out: String::from("ratio-type-1;"),
            enums: Vec::new(),
            index: HashMap::new(),
        };
        f.form(t, 0)?;
        let mut next = 0;
        while next < f.enums.len() {
            let e = f.enums[next];
            let _ = write!(f.out, ";#{next}=");
            f.def(e)?;
            next += 1;
        }
        Ok(f.out)
    })
}

/// The type digest of `t`: `sha256` of its canonical form.
///
/// # Errors
///
/// As [`canonical_form`].
pub fn digest(types: &mut Types, t: TypeId) -> Result<Digest, SchemaError> {
    let form = canonical_form(types, t)?;
    Ok(Digest(crate::sha256::sha256(form.as_bytes())))
}
