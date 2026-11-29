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

use crate::heap::Heap;
use crate::labels::Labels;
use crate::prepare::{Entry, Prepared};
use crate::value::{Fault, Json, Repr, Value};

/// Why a model's arguments were refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ArgumentsError {
    /// The entry is not a harness of the program.
    NotAHarness,
    /// A parameter's type holds trusted text: the harness is not runnable by models.
    NotOfferable { param: String },
    /// The text is not one JSON object (or is over a limit while reading it).
    NotAnObject(String),
    /// A key that names no parameter (by its position in the object; the key itself is the
    /// model's text).
    Unknown { key_index: usize },
    /// A parameter given twice. The JSON reader already keeps one value per key (the later,
    /// as `json.parse` does), so this is a guard that should never be reached.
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
            ArgumentsError::NotOfferable { param } => write!(
                f,
                "not runnable by models: the parameter `{param}` holds trusted text"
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

/// Whether harness `entry` may be run by a model: every parameter type holds no trusted text
/// (failing closed on what the walk cannot see into).
///
/// # Errors
///
/// [`ArgumentsError::NotAHarness`], or [`ArgumentsError::NotOfferable`] naming the first
/// parameter that holds trusted text.
pub fn offerable(p: &Prepared, entry: Entry) -> Result<(), ArgumentsError> {
    let sig = p
        .signatures
        .get(&entry.0)
        .ok_or(ArgumentsError::NotAHarness)?;
    for (name, ty, _) in &sig.params {
        if crate::control::digest::holds_trusted_text_in_arguments(p, *ty) {
            return Err(ArgumentsError::NotOfferable {
                param: name.clone(),
            });
        }
    }
    Ok(())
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
        match crate::json::decode(p, &heap, value, *ty) {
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
