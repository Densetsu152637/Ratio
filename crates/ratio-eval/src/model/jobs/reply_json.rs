//! Reading values out of a reply's JSON.

use crate::value::Value;

fn json_node(v: &Value) -> Option<&crate::value::Json> {
    match &v.repr {
        crate::value::Repr::Json(d) => Some(&d.node),
        _ => None,
    }
}

/// The JSON integer `v` holds, if it is one.
pub(crate) fn json_int(v: &Value) -> Option<i64> {
    match json_node(v)? {
        crate::value::Json::Int(i) => Some(*i),
        _ => None,
    }
}

/// The JSON number `v` holds (an integer widened), if it is one.
pub(crate) fn json_num(v: &Value) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "a JSON number")]
    match json_node(v)? {
        crate::value::Json::Int(i) => Some(*i as f64),
        crate::value::Json::Float(f) => Some(*f),
        _ => None,
    }
}

/// The JSON string `v` holds, if it is one.
pub(crate) fn json_str(v: &Value) -> Option<String> {
    match json_node(v)? {
        crate::value::Json::Str(s) => Some(s.as_str().to_owned()),
        _ => None,
    }
}
