//! The suite files' JSON, read with floats: the value parser, not the tape's.

use std::fmt::Write as _;

use crate::value::{Repr, Value};

// ---- JSON (with floats: the value parser, not the tape's) ----

pub(super) fn parse_json(text: &str) -> Result<Value, String> {
    crate::json::parse(&crate::Heap::unmetered(), text, crate::Labels::NONE).map_err(|f| match f {
        crate::value::Fault::Invalid(m) => m,
        _ => "too large or nested too deeply".to_owned(),
    })
}

pub(super) fn node(v: &Value) -> Option<&crate::value::Json> {
    match &v.repr {
        Repr::Json(j) => Some(&j.node),
        _ => None,
    }
}

pub(super) fn members(v: &Value) -> Option<&[(Value, Value)]> {
    match node(v)? {
        crate::value::Json::Object(e) => Some(e),
        _ => None,
    }
}

pub(super) fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    members(v)?
        .iter()
        .find(|(k, _)| k.as_text() == Some(key))
        .map(|(_, v)| v)
}

fn text_of(v: &Value) -> Option<&str> {
    match node(v)? {
        crate::value::Json::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

pub(super) fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    get(v, key).and_then(text_of)
}

pub(super) fn uint_at(v: &Value, key: &str) -> Option<u64> {
    match node(get(v, key)?)? {
        crate::value::Json::Int(i) => u64::try_from(*i).ok(),
        _ => None,
    }
}

pub(super) fn float_at(v: &Value, key: &str) -> Option<f64> {
    match node(get(v, key)?)? {
        #[allow(
            clippy::cast_precision_loss,
            reason = "a small integer written as a number"
        )]
        crate::value::Json::Int(i) => Some(*i as f64),
        crate::value::Json::Float(x) => Some(*x),
        _ => None,
    }
}

pub(super) fn items_of(v: &Value) -> Option<Vec<Value>> {
    match node(v)? {
        crate::value::Json::Array(_) => v.elements(),
        _ => None,
    }
}

/// A JSON value's compact text, members in document order.
pub(super) fn json_text(v: &Value) -> String {
    let mut out = String::new();
    write_json(v, &mut out);
    out
}

fn write_json(v: &Value, out: &mut String) {
    use crate::value::Json;
    match node(v) {
        None | Some(Json::Null) => out.push_str("null"),
        Some(Json::Bool(b)) => out.push_str(if *b { "true" } else { "false" }),
        Some(Json::Int(i)) => {
            let _ = write!(out, "{i}");
        }
        Some(Json::Float(x)) => crate::json::number(*x, out),
        Some(Json::Str(s)) => crate::json::quote(s.as_str(), out),
        Some(Json::Array(_)) => {
            out.push('[');
            for (i, x) in v.elements().unwrap_or_default().iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(x, out);
            }
            out.push(']');
        }
        Some(Json::Object(e)) => {
            out.push('{');
            for (i, (k, x)) in e.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                crate::json::quote(k.as_text().unwrap_or_default(), out);
                out.push(':');
                write_json(x, out);
            }
            out.push('}');
        }
    }
}
