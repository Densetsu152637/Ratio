//! Decoding a model's `run_harness` arguments (chapter 07, "Harnesses reached by models";
//! chapter 06, `meta`, model-facing harness tools).
//!
//! `run_harness` is Imperium's tool; the decoding is the part of it that depends on Ratio's
//! types, so the library provides it: [`decode_arguments`] reads the model's JSON object
//! through the harness's parameter schemas and gives the values in parameter order, for
//! [`crate::evaluate_with`]. Every argument is untrusted whatever the harness declares: a
//! harness whose parameter types hold trusted text anywhere (`Str`, `UserText`, `Brief`,
//! `TrustedPrompt`, or any type this walk cannot see into) is refused before anything is
//! decoded, so the values can only reach the body at the untrusted types it declares.
//! Model-written text never appears in an error's own words: the parameter names are the
//! harness's, and each violation names a JSON pointer, whose segments are shortened and
//! escaped (`json.decode`'s rules), and which a host still shows as untrusted.
//!
//! A host can already supply a `Turn` containing opaque image values. Argument admission
//! controls when the entry receives those attachments.

use std::sync::Arc;

use crate::heap::Heap;
use crate::labels::Labels;
use crate::prepare::{Entry, PItemKind, Prepared};
use crate::value::{Fault, Json, Repr, Value};

/// Whether this prepared function is an actual `@turn` entry.
pub(crate) fn is_turn_entry(p: &Prepared, func: u32) -> bool {
    p.signatures.iter().any(|(&item, sig)| {
        sig.entry.as_deref() == Some("turn")
            && matches!(p.items.get(item as usize).map(|it| &it.kind),
                Some(PItemKind::Func(candidate)) if *candidate == func)
    })
}

/// A copy of the host's turn with an empty attachments list, if it needs changing.
/// Preserve the original labels and other fields without inspecting attachment contents.
pub(crate) fn hidden_turn_attachments(heap: &Heap, turn: &Value) -> Result<Option<Value>, Fault> {
    let Repr::Record(record) = &turn.repr else {
        return Ok(None);
    };
    let Some(index) = record.layout.index("attachments") else {
        return Ok(None);
    };
    let old = &record.items[index];
    if matches!(&old.repr, Repr::List(items) if items.is_empty()) && old.quick().is_empty() {
        return Ok(None);
    }
    let mut items = record.items.to_vec();
    items[index] = Value::list(Vec::new())?;
    Value::new_record(heap, Arc::clone(&record.layout), items)
        .map(|hidden| Some(hidden.with_labels(turn.labels())))
}

/// Why a model's arguments were refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgumentsError {
    /// The entry is not a harness of the program.
    NotAHarness,
    /// The harness is not `pub`, or is an entry (`@turn`, `@task`): `run_harness` reaches only
    /// public harnesses that are not entries.
    NotReachable,
    /// A parameter's type holds trusted text, or has no JSON form a model could write.
    NotOfferable { param: String },
    /// The text is not one JSON object (or is over a limit while reading it).
    NotAnObject(String),
    /// A key that names no parameter (by its position in the object; the key itself is the
    /// model's text).
    Unknown { key_index: usize },
    /// A parameter the object gives twice: which value counts would be the reader's choice,
    /// so neither does. (A repeated key that names no parameter is [`Self::Unknown`].)
    Repeated { param: String },
    /// A parameter without a default that the object leaves out.
    Missing { param: String },
    /// A parameter with a default left out while a later one is given: values are passed in
    /// parameter order, so a host must ask the model for it (or the harness must reorder).
    Gap { param: String },
    /// An argument does not fit its parameter's schema: the violations, as JSON pointers
    /// below the parameter.
    Mismatch {
        param: String,
        violations: Vec<String>,
    },
    /// The heap limit was reached while decoding.
    Heap,
}

impl std::fmt::Display for ArgumentsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ArgumentsError::NotAHarness => f.write_str("not a harness"),
            ArgumentsError::NotReachable => {
                f.write_str("not runnable by models: not `pub`, or an entry")
            }
            ArgumentsError::NotOfferable { param } => write!(
                f,
                "not runnable by models: the parameter `{param}` holds trusted text or has \
                 no JSON form"
            ),
            ArgumentsError::NotAnObject(m) => write!(f, "the arguments are not a JSON object: {m}"),
            ArgumentsError::Unknown { key_index } => {
                write!(f, "key {key_index} of the arguments names no parameter")
            }
            ArgumentsError::Repeated { param } => write!(f, "`{param}` is given twice"),
            ArgumentsError::Missing { param } => write!(f, "`{param}` is missing"),
            ArgumentsError::Gap { param } => write!(
                f,
                "`{param}` is left to its default while a later parameter is given"
            ),
            ArgumentsError::Mismatch { param, violations } => {
                write!(
                    f,
                    "`{param}` does not fit its schema: {}",
                    violations.join("; ")
                )
            }
            ArgumentsError::Heap => f.write_str("the arguments are over the heap limit"),
        }
    }
}

impl std::error::Error for ArgumentsError {}

/// Why a resolved workflow's JSON arguments were refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkflowArgumentsError {
    /// The selected entry has no checked workflow signature.
    NotAWorkflow,
    /// A trusted or opaque parameter cannot be constructed from JSON.
    JsonUnsupported { param: String },
    /// JSON parsing, parameter validation, or heap accounting failed.
    Arguments(ArgumentsError),
}

impl std::fmt::Display for WorkflowArgumentsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotAWorkflow => f.write_str("not a checked workflow entry"),
            Self::JsonUnsupported { param } => {
                write!(
                    f,
                    "JSON cannot construct the trusted or opaque parameter `{param}`"
                )
            }
            Self::Arguments(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for WorkflowArgumentsError {}

/// Whether harness `entry` may be run by a model, as the checker's `runnable_by_models` says:
/// it is `pub` and not an entry, and every parameter type holds no trusted text and has a
/// JSON form a model can write (failing closed on what the walks cannot see into).
///
/// # Errors
///
/// [`ArgumentsError::NotAHarness`], [`ArgumentsError::NotReachable`], or
/// [`ArgumentsError::NotOfferable`] naming the first parameter refused.
pub fn offerable(p: &Prepared, entry: Entry) -> Result<(), ArgumentsError> {
    let sig = p
        .signatures
        .get(&entry.0)
        .ok_or(ArgumentsError::NotAHarness)?;
    if !sig.public || sig.entry.is_some() {
        return Err(ArgumentsError::NotReachable);
    }
    for (name, ty, _) in &sig.params {
        if crate::control::digest::holds_trusted_text_in_arguments(p, *ty)
            || !decodable(p, *ty, &[], &mut Vec::new(), 0)
        {
            return Err(ArgumentsError::NotOfferable {
                param: name.clone(),
            });
        }
    }
    Ok(())
}

/// Whether a model's JSON can give a value of type `ty` (with `env` binding an enum's type
/// parameters): scalars, text, `Json`, options, lists, maps, tuples, records and enums of such
/// types; never an `Image`, a prompt, a handle, a task, a function or harness, a range, a tool
/// name or set, a secret, a prelude `Locked`, an unbound type parameter or anything unknown.
fn decodable(
    p: &Prepared,
    ty: u32,
    env: &[(String, u32)],
    seen: &mut Vec<(u32, Vec<u32>)>,
    depth: usize,
) -> bool {
    use ratio_ir::Type;
    if depth > crate::json::MAX_JSON_DEPTH {
        return false;
    }
    let d = depth + 1;
    match p.types.get(ty as usize) {
        // Trusted text is refused by the other walk; its JSON form is a string.
        Some(
            Type::Unit
            | Type::Bool
            | Type::Int
            | Type::Float
            | Type::Duration
            | Type::Money
            | Type::UntrustedStr
            | Type::Json
            | Type::Str
            | Type::UserText
            | Type::Brief,
        ) => true,
        Some(Type::Param(name)) => match env.iter().find(|(n, _)| n == name) {
            Some((_, t)) => decodable(p, *t, &[], seen, d),
            None => false,
        },
        Some(Type::Option(a) | Type::List(a) | Type::Untrusted(a)) => {
            decodable(p, *a, env, seen, d)
        }
        Some(Type::Map(k, v)) => decodable(p, *k, env, seen, d) && decodable(p, *v, env, seen, d),
        Some(Type::Tuple(ts)) => ts.iter().all(|t| decodable(p, *t, env, seen, d)),
        Some(Type::Record(fields)) => fields.iter().all(|f| decodable(p, f.ty, env, seen, d)),
        Some(Type::Enum(e, args)) => {
            if p.rt.prelude_enums.get("Locked") == Some(e) {
                return false;
            }
            // Distinguish instantiations reached through another enum's type parameters.
            let args: Vec<_> = args.iter().map(|a| resolve_in(p, *a, env)).collect();
            let key = (*e, args.clone());
            if seen.contains(&key) {
                return true;
            }
            seen.push(key);
            let Some(en) = p.enums.get(*e as usize) else {
                return false;
            };
            // The arguments are the caller's types; the payloads are written in the enum's
            // own parameters.
            let bound: Vec<(String, u32)> = en.params.iter().cloned().zip(args).collect();
            en.variants
                .iter()
                .filter_map(|v| v.payload_ty)
                .all(|t| decodable(p, t, &bound, seen, d))
        }
        _ => false,
    }
}

/// `ty` with a type parameter replaced by what `env` binds it to (one level).
fn resolve_in(p: &Prepared, ty: u32, env: &[(String, u32)]) -> u32 {
    match p.types.get(ty as usize) {
        Some(ratio_ir::Type::Param(name)) => {
            env.iter().find(|(n, _)| n == name).map_or(ty, |(_, t)| *t)
        }
        _ => ty,
    }
}

/// The first key the top-level object of `text` (valid JSON, already read) gives twice, with
/// its index among the object's keys.
pub(crate) fn repeated_key(text: &str) -> Option<(usize, String)> {
    let b = text.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    let mut keys: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut index = 0;
    while i < b.len() {
        match b[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let (key, end) = read_string(text, i)?;
                i = end;
                // A key of the outer object is a string followed by `:` at depth 1.
                let mut j = i;
                while j < b.len() && matches!(b[j], b' ' | b'\t' | b'\n' | b'\r') {
                    j += 1;
                }
                if depth == 1 && b.get(j) == Some(&b':') {
                    if !keys.insert(key.clone()) {
                        return Some((index, key));
                    }
                    index += 1;
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The JSON string whose opening quote is at `start`, unescaped, and the index after its
/// closing quote.
fn read_string(text: &str, start: usize) -> Option<(String, usize)> {
    let b = text.as_bytes();
    let mut out = String::new();
    let mut i = start + 1;
    let mut high: Option<u32> = None;
    while i < b.len() {
        match b[i] {
            b'"' => return Some((out, i + 1)),
            b'\\' => {
                let c = *b.get(i + 1)?;
                i += 2;
                let ch = match c {
                    b'u' => {
                        let unit = u32::from_str_radix(text.get(i..i + 4)?, 16).ok()?;
                        i += 4;
                        if (0xD800..0xDC00).contains(&unit) {
                            high = Some(unit);
                            continue;
                        }
                        let code = match high.take() {
                            Some(h) if (0xDC00..0xE000).contains(&unit) => {
                                0x10000 + ((h - 0xD800) << 10) + (unit - 0xDC00)
                            }
                            _ => unit,
                        };
                        char::from_u32(code).unwrap_or('\u{fffd}')
                    }
                    b'n' => '\n',
                    b't' => '\t',
                    b'r' => '\r',
                    b'b' => '\u{8}',
                    b'f' => '\u{c}',
                    other => char::from(other),
                };
                out.push(ch);
            }
            _ => {
                let ch = text.get(i..)?.chars().next()?;
                out.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    None
}

/// Decodes `arguments`, a JSON object a model wrote for `run_harness`, into the arguments of
/// harness `entry`, in parameter order (trailing parameters left out take their defaults).
/// Every value carries `labels` (the labels of the conversation the model wrote on, so a
/// secret-labelled conversation's arguments stay secret) and is charged to a heap of
/// `heap_limit` bytes while it is built.
///
/// # Errors
///
/// See [`ArgumentsError`]; the harness is refused first when it is not offerable.
pub fn decode_arguments(
    p: &Prepared,
    entry: Entry,
    arguments: &str,
    labels: Labels,
    heap_limit: u64,
) -> Result<Vec<Value>, ArgumentsError> {
    offerable(p, entry)?;
    let sig = &p.signatures[&entry.0];
    let heap = Heap::with_limit(heap_limit);
    let json = crate::json::parse(&heap, arguments, labels).map_err(|f| match f {
        Fault::Heap => ArgumentsError::Heap,
        Fault::Invalid(m) => ArgumentsError::NotAnObject(m),
        other => ArgumentsError::NotAnObject(format!("{other:?}")),
    })?;
    // The reader keeps one value of a repeated key; a model's arguments may not repeat one.
    if let Some((index, key)) = repeated_key(arguments) {
        return Err(match sig.params.iter().find(|(n, _, _)| *n == key) {
            Some((n, _, _)) => ArgumentsError::Repeated { param: n.clone() },
            None => ArgumentsError::Unknown { key_index: index },
        });
    }
    decode_object(p, &heap, entry, &json)
}

/// [`decode_arguments`] of arguments already read as a JSON value (a Ratio tool's call, whose
/// arguments the interpreter read when the reply arrived, R-HL/S1), on `heap`: the same
/// offerability check, the same decoding through the parameters' schemas, the same refusals.
///
/// # Errors
///
/// See [`ArgumentsError`].
pub(crate) fn decode_object(
    p: &Prepared,
    heap: &Heap,
    entry: Entry,
    json: &Value,
) -> Result<Vec<Value>, ArgumentsError> {
    offerable(p, entry)?;
    decode_workflow_object(p, heap, entry, json)
}

/// Decodes JSON text against a checked workflow entry's compiled parameter signature.
///
/// Unlike [`decode_arguments`], this is a host-side workflow boundary, not model tool
/// admission: it accepts task and turn entries and does not apply model-offerability rules.
/// JSON still cannot construct opaque host values, assign trusted provenance, or bypass the
/// checked signature. Every decoded value carries `labels`, and all parsing and construction
/// is charged to `heap_limit`.
///
/// # Errors
///
/// Returns [`WorkflowArgumentsError::NotAWorkflow`] for an entry without a checked workflow
/// signature, or the ordinary JSON, schema, required/default, repeated-key, and heap errors.
pub fn decode_workflow_arguments(
    p: &Prepared,
    entry: Entry,
    arguments: &str,
    labels: Labels,
    heap_limit: u64,
) -> Result<Vec<Value>, WorkflowArgumentsError> {
    if !p.workflow_signatures.contains_key(&entry.0) {
        return Err(WorkflowArgumentsError::NotAWorkflow);
    }
    let signature = p
        .signatures
        .get(&entry.0)
        .ok_or(WorkflowArgumentsError::NotAWorkflow)?;
    for (name, ty, _) in &signature.params {
        if crate::control::digest::holds_trusted_text_in_arguments(p, *ty)
            || !decodable(p, *ty, &[], &mut Vec::new(), 0)
        {
            return Err(WorkflowArgumentsError::JsonUnsupported {
                param: name.clone(),
            });
        }
    }
    let heap = Heap::with_limit(heap_limit);
    let json = crate::json::parse(&heap, arguments, labels)
        .map_err(|f| match f {
            Fault::Heap => ArgumentsError::Heap,
            Fault::Invalid(m) => ArgumentsError::NotAnObject(m),
            other => ArgumentsError::NotAnObject(format!("{other:?}")),
        })
        .map_err(WorkflowArgumentsError::Arguments)?;
    if let Some((index, key)) = repeated_key(arguments) {
        let signature = p
            .signatures
            .get(&entry.0)
            .ok_or(WorkflowArgumentsError::NotAWorkflow)?;
        return Err(WorkflowArgumentsError::Arguments(
            match signature.params.iter().find(|(name, _, _)| *name == key) {
                Some((name, _, _)) => ArgumentsError::Repeated {
                    param: name.clone(),
                },
                None => ArgumentsError::Unknown { key_index: index },
            },
        ));
    }
    let values = decode_workflow_object(p, &heap, entry, &json)
        .map_err(WorkflowArgumentsError::Arguments)?;
    p.validate_workflow_args(entry, &values).map_err(|_| {
        WorkflowArgumentsError::Arguments(ArgumentsError::Mismatch {
            param: "arguments".to_owned(),
            violations: vec![
                "decoded values do not match the checked workflow signature".to_owned(),
            ],
        })
    })?;
    Ok(values)
}

/// Whether a checked workflow entry's return type has a JSON representation.
///
/// This is used before a host serializes a workflow result so unsupported runtime values are
/// never rendered as the display placeholders used by generic value printing.
#[must_use]
pub fn workflow_result_json_supported(p: &Prepared, entry: Entry) -> bool {
    let Some(signature) = p.workflow_signatures.get(&entry.0) else {
        return false;
    };
    let Some(ty) = signature.output_type else {
        return false;
    };
    decodable(p, ty, &[], &mut Vec::new(), 0)
}

fn decode_workflow_object(
    p: &Prepared,
    heap: &Heap,
    entry: Entry,
    json: &Value,
) -> Result<Vec<Value>, ArgumentsError> {
    let sig = p
        .signatures
        .get(&entry.0)
        .ok_or(ArgumentsError::NotAHarness)?;
    let Repr::Json(node) = &json.repr else {
        return Err(ArgumentsError::NotAnObject("not JSON".to_owned()));
    };
    let Json::Object(entries) = &node.node else {
        return Err(ArgumentsError::NotAnObject("not an object".to_owned()));
    };
    let mut given: Vec<Option<Value>> = vec![None; sig.params.len()];
    for (k, (key, value)) in entries.iter().enumerate() {
        let name = key.as_text().unwrap_or("");
        let Some(i) = sig.params.iter().position(|(n, _, _)| n == name) else {
            return Err(ArgumentsError::Unknown { key_index: k });
        };
        let (param, ty, _) = &sig.params[i];
        if given[i].is_some() {
            return Err(ArgumentsError::Repeated {
                param: param.clone(),
            });
        }
        match crate::json::decode(p, heap, value, *ty) {
            Ok(Ok(v)) => given[i] = Some(v),
            Ok(Err(violations)) => {
                return Err(ArgumentsError::Mismatch {
                    param: param.clone(),
                    violations,
                });
            }
            Err(Fault::Heap) => return Err(ArgumentsError::Heap),
            Err(f) => {
                return Err(ArgumentsError::Mismatch {
                    param: param.clone(),
                    violations: vec![format!("{f:?}")],
                });
            }
        }
    }
    // Values go in order; a parameter left out must have a default and be followed only by
    // parameters left out.
    let last = given.iter().rposition(Option::is_some).map_or(0, |i| i + 1);
    let mut out = Vec::with_capacity(last);
    for (i, ((param, _, default), v)) in sig.params.iter().zip(given).enumerate() {
        match v {
            Some(v) => out.push(v),
            None if !default => {
                return Err(ArgumentsError::Missing {
                    param: param.clone(),
                });
            }
            None if i < last => {
                return Err(ArgumentsError::Gap {
                    param: param.clone(),
                });
            }
            None => {}
        }
    }
    Ok(out)
}
