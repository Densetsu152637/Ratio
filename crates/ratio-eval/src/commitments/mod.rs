//! The `commitments` built-ins (chapter 06, `commitments`; R-HL/S8): a shared, append-only
//! record of findings, decisions and questions, one owner per decision key.
//!
//! This module is the interpreter's half; the store is the host's (the reference store,
//! [`store::Store`], is what the testing host answers from). The interpreter:
//!
//! - **derives every key** from a declared [`KeyTarget`](self) (`Key`, `Path` or `Symbol`),
//!   normalising its case, separators and path form ([`derive_key`]), so `auth.tokenFormat`
//!   and `auth.token_format` are one key. The checker refuses a target a model or another
//!   agent stated (`C0058`), so no key comes from model text;
//! - **gates reads** by the frame's `sees: { commitments: … }` keys and **writes** by its
//!   `commitments` capability, both attenuated like the other dimensions ([`KeySet`]);
//! - **labels every write untrusted** (`taint`), since a Ratio frame's statement is a
//!   worker's own conclusion (CHK C7), and builds the program's `Commitment` values from the
//!   host's answer ([`program_value`]), dropping any entry outside the frame's read keys.
//!
//! The arguments the interpreter adds to a request (the derived keys, the writable keys and
//! the taint) are named by [`injected`]; they are part of the request's tape digest.

pub mod refinement;
pub mod store;

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::host::{DeniedBy, HostError};
use crate::prepare::Prepared;
use crate::value::{Repr, Value};

/// The longest key, in bytes, prefix included.
pub const MAX_KEY_BYTES: usize = 256;

/// The most keys a `CommitmentView` or a read may name.
pub const MAX_KEYS: usize = 1024;

/// The taint a Ratio frame's write carries: every statement is a worker's own conclusion.
pub const WRITE_TAINT: &str = "untrusted";

/// A set of normalised commitment keys: every key, or these.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum KeySet {
    All,
    Keys(Arc<BTreeSet<Arc<str>>>),
}

impl Default for KeySet {
    fn default() -> KeySet {
        KeySet::none()
    }
}

impl KeySet {
    /// No key.
    #[must_use]
    pub fn none() -> KeySet {
        KeySet::Keys(Arc::new(BTreeSet::new()))
    }

    /// These keys (already normalised).
    #[must_use]
    pub fn of<I: IntoIterator<Item = Arc<str>>>(keys: I) -> KeySet {
        KeySet::Keys(Arc::new(keys.into_iter().collect()))
    }

    /// Whether `key` is in the set.
    #[must_use]
    pub fn has(&self, key: &str) -> bool {
        match self {
            KeySet::All => true,
            KeySet::Keys(k) => k.contains(key),
        }
    }

    /// Whether the set holds no key.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        matches!(self, KeySet::Keys(k) if k.is_empty())
    }

    /// Whether every key of `self` is in `other`.
    #[must_use]
    pub fn within(&self, other: &KeySet) -> bool {
        match (self, other) {
            (_, KeySet::All) => true,
            (KeySet::All, KeySet::Keys(_)) => false,
            (KeySet::Keys(a), KeySet::Keys(b)) => a.is_subset(b),
        }
    }

    /// The first key of `self` not in `other` (`*` for every key), if any.
    #[must_use]
    pub fn first_outside(&self, other: &KeySet) -> Option<Arc<str>> {
        match (self, other) {
            (_, KeySet::All) => None,
            (KeySet::All, KeySet::Keys(_)) => Some(Arc::from("*")),
            (KeySet::Keys(a), KeySet::Keys(b)) => a.iter().find(|k| !b.contains(*k)).cloned(),
        }
    }

    /// The keys as a program value: `none` for every key, else the list.
    #[must_use]
    pub fn value(&self) -> Value {
        match self {
            KeySet::All => Value::none(),
            KeySet::Keys(k) => Value::list(k.iter().map(|k| Value::text(k)).collect())
                .unwrap_or_else(|_| Value::none()),
        }
    }
}

/// A frame's commitment authority: the keys it may read (`sees`) and write.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct CommitmentCaps {
    pub reads: KeySet,
    pub writes: KeySet,
}

impl CommitmentCaps {
    /// Every key, both ways: what a host grants a session it does not restrict.
    #[must_use]
    pub fn all() -> CommitmentCaps {
        CommitmentCaps {
            reads: KeySet::All,
            writes: KeySet::All,
        }
    }
}

/// What a key target names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TargetKind {
    /// An entry of a declared key list (`auth.token_format`).
    Key,
    /// A source path (`src/auth.rs`).
    Path,
    /// A symbol (`auth::Token`).
    Symbol,
}

impl TargetKind {
    /// The key prefix.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            TargetKind::Key => "key:",
            TargetKind::Path => "path:",
            TargetKind::Symbol => "symbol:",
        }
    }
}

/// The normalised key of a target (chapter 06, `commitments`, "Keys").
///
/// - `Key` and `Symbol`: split at `.`, `/` and `::`; each segment lowercased with a `_` at
///   each word boundary (`tokenFormat`, `TokenFormat`, `token-format` and `token format` are
///   all `token_format`; `HTTPServer` is `http_server`); joined by `.` for a key, `::` for a
///   symbol.
/// - `Path`: `\` read as `/`; empty and `.` segments dropped; each segment lowercased, of
///   ASCII letters, digits, `.`, `_` and `-`.
///
/// # Errors
///
/// A message for `Invalid`: text that is not ASCII, a character outside those forms, an empty
/// target or segment, a `..` segment, or a key longer than [`MAX_KEY_BYTES`].
pub fn derive_key(kind: TargetKind, text: &str) -> Result<String, String> {
    if !text.is_ascii() {
        return Err("a commitment key target is ASCII text".to_owned());
    }
    let body = match kind {
        TargetKind::Key => words(text)?.join("."),
        TargetKind::Symbol => words(text)?.join("::"),
        TargetKind::Path => path_form(text)?,
    };
    let key = format!("{}{body}", kind.prefix());
    if key.len() > MAX_KEY_BYTES {
        return Err(format!(
            "a commitment key is at most {MAX_KEY_BYTES} bytes, and this one is {}",
            key.len()
        ));
    }
    Ok(key)
}

/// A dotted name's segments, each normalised.
fn words(text: &str) -> Result<Vec<String>, String> {
    let segments: Vec<&str> = text.split("::").flat_map(|s| s.split(['.', '/'])).collect();
    segments.into_iter().map(word).collect()
}

/// One segment: lowercase, `_` at word boundaries and for `-`, `_` and spaces.
fn word(seg: &str) -> Result<String, String> {
    let chars: Vec<char> = seg.chars().collect();
    let mut out = String::with_capacity(seg.len() + 4);
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|j| chars.get(j)).copied();
        let next = chars.get(i + 1).copied();
        if c.is_ascii_uppercase() {
            let after_word = prev.is_some_and(|p| p.is_ascii_lowercase() || p.is_ascii_digit());
            let acronym_end = prev.is_some_and(|p| p.is_ascii_uppercase())
                && next.is_some_and(|n| n.is_ascii_lowercase());
            if (after_word || acronym_end) && !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if matches!(c, '-' | '_' | ' ') {
            if !out.is_empty() && !out.ends_with('_') {
                out.push('_');
            }
        } else {
            return Err(format!(
                "`{}` is not allowed in a commitment key target",
                c.escape_default()
            ));
        }
    }
    let trimmed = out.trim_end_matches('_');
    if trimmed.is_empty() {
        return Err("a commitment key target has an empty segment".to_owned());
    }
    Ok(trimmed.to_owned())
}

/// A path's normal form.
fn path_form(text: &str) -> Result<String, String> {
    let replaced = text.replace('\\', "/");
    let mut parts = Vec::new();
    for seg in replaced.split('/') {
        match seg {
            "" | "." => {}
            ".." => return Err("a commitment path target has a `..` segment".to_owned()),
            s => {
                if let Some(c) = s
                    .chars()
                    .find(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')))
                {
                    return Err(format!(
                        "`{}` is not allowed in a commitment path target",
                        c.escape_default()
                    ));
                }
                parts.push(s.to_ascii_lowercase());
            }
        }
    }
    if parts.is_empty() {
        return Err("a commitment path target is empty".to_owned());
    }
    Ok(parts.join("/"))
}

/// A variant value's variant name and payload.
pub(crate) fn variant_parts<'a>(
    p: &'a Prepared,
    v: &Value,
) -> Option<(&'a str, &'a str, Option<Value>)> {
    let (e, i, payload) = match &v.repr {
        Repr::Variant(e, i, _) => (*e, *i, None),
        Repr::VariantP(d) => (d.enum_, d.index, Some(d.payload.clone())),
        _ => return None,
    };
    // Only the prelude's enums: a program's own `KeyTarget` is not one.
    let en = p.enums.get(e as usize)?;
    if p.rt.prelude_enums.get(&*en.name) != Some(&e) {
        return None;
    }
    let var = en.variants.get(i as usize)?;
    Some((&*en.name, &*var.name, payload))
}

/// The key a `KeyTarget` value names.
///
/// # Errors
///
/// A message for `Invalid` when `v` is no `KeyTarget`, or its text does not normalise.
pub(crate) fn target_key(p: &Prepared, v: &Value) -> Result<String, String> {
    let Some(("KeyTarget", name, Some(payload))) = variant_parts(p, v) else {
        return Err("a commitment key target is a `KeyTarget`".to_owned());
    };
    let (kind, field) = match name {
        "Key" => (TargetKind::Key, "name"),
        "Path" => (TargetKind::Path, "path"),
        "Symbol" => (TargetKind::Symbol, "name"),
        _ => return Err(format!("`KeyTarget.{name}` is no key target")),
    };
    let text = payload
        .field(field)
        .and_then(|t| t.as_text().map(str::to_owned))
        .ok_or_else(|| format!("`KeyTarget.{name}` has no text `{field}`"))?;
    derive_key(kind, &text)
}

/// The keys of a list of `KeyTarget` values.
pub(crate) fn target_keys(p: &Prepared, list: &Value) -> Result<KeySet, String> {
    let items = list.elements().ok_or("commitment key targets are a list")?;
    if items.len() > MAX_KEYS {
        return Err(format!("at most {MAX_KEYS} commitment keys"));
    }
    let keys = items
        .iter()
        .map(|t| target_key(p, t).map(Arc::from))
        .collect::<Result<Vec<Arc<str>>, String>>()?;
    Ok(KeySet::of(keys))
}

/// The keys a `CommitmentView` value names (`all`, or `Keys { keys }`).
///
/// # Errors
///
/// A message for `Invalid` when `v` is no `CommitmentView`, or a key does not normalise.
pub(crate) fn view(p: &Prepared, v: &Value) -> Result<KeySet, String> {
    match variant_parts(p, v) {
        Some(("CommitmentView", "all", None)) => Ok(KeySet::All),
        Some(("CommitmentView", "Keys", Some(payload))) => {
            let keys = payload
                .field("keys")
                .ok_or("`CommitmentView.Keys` has no `keys`")?;
            target_keys(p, &keys)
        }
        _ => Err("a commitment view is a `CommitmentView` (`all` or `Keys { keys }`)".to_owned()),
    }
}

/// The parameters each built-in takes, before the arguments the interpreter adds.
fn arity(builtin: &str) -> Option<usize> {
    Some(match builtin {
        "commitments.read" => 1,
        "commitments.propose" => 4,
        "commitments.cas" => 3,
        "commitments.supersede" => 2,
        _ => return None,
    })
}

/// The name of an argument the interpreter adds to a commitments request, by its index.
#[must_use]
pub(crate) fn injected(builtin: &str, index: usize) -> Option<&'static str> {
    let at = index.checked_sub(arity(builtin)?)?;
    let names: &[&str] = match builtin {
        "commitments.read" => &["derived_keys"],
        "commitments.propose" => &["key", "taint", "kind_name"],
        "commitments.cas" => &["writable", "status_name"],
        "commitments.supersede" => &["writable", "taint"],
        _ => &[],
    };
    names.get(at).copied()
}

/// Why a commitments request is refused before a host is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Refused {
    /// A read outside the frame's `sees` (`Denied { by: sees }`).
    Sees(String),
    /// A write outside the frame's `commitments` capability (`Denied { by: attenuation }`).
    Attenuation(String),
    /// A target that does not normalise (`Invalid`).
    Invalid(String),
}

impl Refused {
    /// The host error the branch is resumed with.
    #[must_use]
    pub(crate) fn into_host_error(self) -> HostError {
        match self {
            Refused::Sees(message) => HostError::Denied {
                by: DeniedBy::Sees,
                message,
            },
            Refused::Attenuation(message) => HostError::Denied {
                by: DeniedBy::Attenuation,
                message,
            },
            Refused::Invalid(message) => HostError::Invalid { message },
        }
    }
}

/// Checks a commitments request against the frame's authority and adds what the interpreter
/// derives: a read's keys, a proposal's key and taint, a write's writable keys.
///
/// # Errors
///
/// [`Refused`] when a key target does not normalise, a read names a key outside `sees` (or
/// the frame sees none), or a write names a key outside the frame's `commitments` (or it may
/// write none).
pub(crate) fn prepare(
    p: &Prepared,
    caps: &CommitmentCaps,
    builtin: &str,
    args: &mut Vec<Option<Value>>,
) -> Result<(), Refused> {
    let Some(n) = arity(builtin) else {
        return Ok(());
    };
    args.resize(n, None);
    match builtin {
        "commitments.read" => {
            let derived = read_keys(p, &caps.reads, args.first().cloned().flatten())?;
            args.push(Some(derived));
        }
        "commitments.propose" => {
            let target = args
                .first()
                .cloned()
                .flatten()
                .ok_or_else(|| Refused::Invalid("`propose` needs a target".to_owned()))?;
            let key = target_key(p, &target).map_err(Refused::Invalid)?;
            if !caps.writes.has(&key) {
                return Err(Refused::Attenuation(format!(
                    "this frame's `commitments` does not let it write `{key}`"
                )));
            }
            let kind = enum_arg(p, args.get(1), "CommitmentKind")?;
            args.push(Some(Value::text(&key)));
            args.push(Some(Value::text(WRITE_TAINT)));
            args.push(Some(Value::text(kind)));
        }
        "commitments.cas" | "commitments.supersede" => {
            if caps.writes.is_empty() {
                return Err(Refused::Attenuation(
                    "this frame's `commitments` lets it write no key".to_owned(),
                ));
            }
            let status = if builtin == "commitments.cas" {
                Some(enum_arg(p, args.get(2), "CommitmentStatus")?)
            } else {
                None
            };
            args.push(Some(caps.writes.value()));
            match status {
                Some(s) => args.push(Some(Value::text(s))),
                None => args.push(Some(Value::text(WRITE_TAINT))),
            }
        }
        _ => {}
    }
    Ok(())
}

/// The variant name of an enum argument, which a host reads as text (it holds no enum table).
fn enum_arg<'a>(
    p: &'a Prepared,
    arg: Option<&Option<Value>>,
    enum_name: &str,
) -> Result<&'a str, Refused> {
    match arg
        .cloned()
        .flatten()
        .as_ref()
        .and_then(|v| variant_parts(p, v))
    {
        Some((e, name, None)) if e == enum_name => Ok(name),
        _ => Err(Refused::Invalid(format!(
            "the argument is no `{enum_name}`"
        ))),
    }
}

/// The keys a read asks the host for: those named (each within `sees`), else every key the
/// frame sees (`none` for every key).
fn read_keys(p: &Prepared, reads: &KeySet, named: Option<Value>) -> Result<Value, Refused> {
    let named = named.filter(|v| !v.is_none());
    let Some(list) = named else {
        if reads.is_empty() {
            return Err(Refused::Sees(
                "this frame's `sees` lacks `commitments`".to_owned(),
            ));
        }
        return Ok(reads.value());
    };
    let keys = target_keys(p, &list).map_err(Refused::Invalid)?;
    if let Some(k) = keys.first_outside(reads) {
        return Err(Refused::Sees(format!(
            "this frame's `sees` lacks the commitment key `{k}`"
        )));
    }
    Ok(keys.value())
}

/// A host's raw entry, read and checked.
struct Raw {
    id: Value,
    key: Arc<str>,
    kind: String,
    statement: Value,
    basis: Value,
    author: Value,
    epoch: i64,
    status: String,
    supersedes: Value,
    untrusted: bool,
}

fn bad(message: String) -> HostError {
    HostError::Invalid { message }
}

fn text_field(v: &Value, name: &str) -> Result<Value, HostError> {
    v.field(name)
        .filter(|t| t.as_text().is_some())
        .ok_or_else(|| bad(format!("a commitment entry's `{name}` is not text")))
}

fn read_raw(v: &Value) -> Result<Raw, HostError> {
    let key = text_field(v, "key")?;
    let kind = text_field(v, "kind")?;
    let status = text_field(v, "status")?;
    let basis = v
        .field("basis")
        .filter(|b| {
            b.elements()
                .is_some_and(|e| e.iter().all(|x| x.as_text().is_some()))
        })
        .ok_or_else(|| bad("a commitment entry's `basis` is not a list of text".to_owned()))?;
    let epoch = v
        .field("epoch")
        .and_then(|e| e.as_int())
        .filter(|e| *e >= 0)
        .ok_or_else(|| bad("a commitment entry's `epoch` is not a count".to_owned()))?;
    let supersedes = match v.field("supersedes").filter(|s| !s.is_none()) {
        None => Value::none(),
        Some(s) if s.as_text().is_some() => s,
        Some(_) => {
            return Err(bad(
                "a commitment entry's `supersedes` is not text".to_owned()
            ));
        }
    };
    // Fail closed: only an entry the host marks `trusted` (an authoritative result, CHK C7)
    // is read as trusted; anything else, a missing taint included, is untrusted.
    let untrusted = v
        .field("taint")
        .and_then(|t| t.as_text().map(str::to_owned))
        .is_none_or(|t| t != "trusted");
    Ok(Raw {
        id: text_field(v, "id")?,
        key: Arc::from(key.as_text().unwrap_or_default()),
        kind: kind.as_text().unwrap_or_default().to_owned(),
        statement: text_field(v, "statement")?,
        basis,
        author: text_field(v, "author")?,
        epoch,
        status: status.as_text().unwrap_or_default().to_owned(),
        supersedes,
        untrusted,
    })
}

/// The program's `Commitment` for a raw entry.
fn typed(p: &Prepared, raw: Raw) -> Result<Value, HostError> {
    let variant = |e: &str, name: &str| {
        p.enum_value(e, name, None)
            .map_err(|_| bad(format!("`{name}` is no `{e}`")))
    };
    let kind = variant("CommitmentKind", &raw.kind)?;
    let status = variant("CommitmentStatus", &raw.status)?;
    Value::record(vec![
        ("id", raw.id),
        ("key", Value::text(&raw.key)),
        ("kind", kind),
        ("statement", raw.statement),
        ("basis", raw.basis),
        ("author", raw.author),
        ("epoch", Value::int(raw.epoch)),
        ("status", status),
        ("supersedes", raw.supersedes),
        ("untrusted", Value::bool(raw.untrusted)),
    ])
    .map_err(|f| bad(format!("a commitment entry: {f:?}")))
}

/// The program's value for a host's answer to a commitments built-in: a read's entries
/// outside the frame's read keys are dropped; a write's entry must be on a key the frame may
/// write. The tape holds the host's answer as given, so replay builds the same value.
///
/// # Errors
///
/// `Invalid` when the answer is not an entry (or a list of them for a read) of the shape
/// chapter 06 gives, or a write's entry is on a key the frame may not write.
pub(crate) fn program_value(
    p: &Prepared,
    caps: &CommitmentCaps,
    builtin: &str,
    v: &Value,
) -> Result<Value, HostError> {
    if builtin == "commitments.read" {
        let items = v
            .elements()
            .ok_or_else(|| bad("a commitments read is answered with a list".to_owned()))?;
        let mut out = Vec::with_capacity(items.len());
        for item in &items {
            let raw = read_raw(item)?;
            if caps.reads.has(&raw.key) {
                out.push(typed(p, raw)?);
            }
        }
        return Value::list(out).map_err(|f| bad(format!("the commitment entries: {f:?}")));
    }
    let raw = read_raw(v)?;
    if !caps.writes.has(&raw.key) {
        return Err(bad(format!(
            "the host answered `{builtin}` with an entry on `{}`, a key this frame may not write",
            raw.key
        )));
    }
    typed(p, raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synonym_keys_normalise_to_one_key() {
        let k = |t| derive_key(TargetKind::Key, t).unwrap();
        assert_eq!(k("auth.token_format"), "key:auth.token_format");
        assert_eq!(k("auth.tokenFormat"), "key:auth.token_format");
        assert_eq!(k("Auth/TokenFormat"), "key:auth.token_format");
        assert_eq!(k("auth::token-format"), "key:auth.token_format");
        assert_eq!(k("auth.token format"), "key:auth.token_format");
        assert_eq!(k("net.HTTPServer"), "key:net.http_server");
        assert_eq!(
            derive_key(TargetKind::Symbol, "auth.Token").unwrap(),
            "symbol:auth::token"
        );
    }

    #[test]
    fn paths_take_one_form() {
        let k = |t| derive_key(TargetKind::Path, t).unwrap();
        assert_eq!(k("src/Auth.rs"), "path:src/auth.rs");
        assert_eq!(k(".\\src\\auth.rs"), "path:src/auth.rs");
        assert_eq!(k("src//./auth.rs/"), "path:src/auth.rs");
    }

    #[test]
    fn bad_targets_are_refused() {
        assert!(derive_key(TargetKind::Path, "../etc/passwd").is_err());
        assert!(derive_key(TargetKind::Path, "").is_err());
        assert!(derive_key(TargetKind::Key, "a..b").is_err());
        assert!(derive_key(TargetKind::Key, "caf\u{e9}").is_err());
        assert!(derive_key(TargetKind::Key, "a;b").is_err());
        assert!(derive_key(TargetKind::Key, &"a".repeat(300)).is_err());
    }

    #[test]
    fn key_sets_attenuate() {
        let ab = KeySet::of([Arc::from("key:a"), Arc::from("key:b")]);
        let a = KeySet::of([Arc::from("key:a")]);
        assert!(a.within(&ab) && ab.within(&KeySet::All) && !KeySet::All.within(&ab));
        assert_eq!(ab.first_outside(&a).as_deref(), Some("key:b"));
        assert!(KeySet::none().is_empty() && !KeySet::All.is_empty());
    }
}
