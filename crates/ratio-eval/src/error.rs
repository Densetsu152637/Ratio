//! Run-time errors (chapter 03, "Errors"): values of the prelude's `Error` record, with the
//! class that says who may catch them.

use std::sync::Arc;

use ratio_ir::Loc;

use crate::heap::Heap;
use crate::labels::Labels;
use crate::prepare::Prepared;
use crate::value::{Json, Value};

/// Who may catch an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Any `try` may catch it.
    Catchable,
    /// A budget ran out: no code inside the scope whose budget it was may catch it (chapter
    /// 03, "Budgets cannot be swallowed where they run out"). A frame's own budget becomes
    /// catchable by the code that opened the frame; the turn's never does.
    Budget,
    /// Cancellation passes through every `catch`; `defer` blocks observe it.
    Cancelled,
    /// A replay diverged (stage 11): never catchable.
    Replay,
    /// A defect of the program that ends the evaluation, such as assigning, inside a
    /// concurrent branch, a `var` declared outside it: no `catch`, `result` or `race` may
    /// swallow it.
    Fatal,
}

/// A raised error: the `Error` value a `catch` binds, and its class.
#[derive(Clone, Debug)]
pub struct RtError {
    pub(crate) value: Value,
    pub(crate) class: Class,
    /// For a `Budget` error, the frame (its index in the evaluation's stack of frames) whose
    /// own budget ran out: the error becomes catchable once it leaves that frame. 0 is the
    /// turn's, which no code inside the turn may catch.
    pub(crate) scope: u32,
}

impl RtError {
    /// The `Error` record.
    #[must_use]
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// The cost class of the built-in that raised it.
    #[must_use]
    pub fn class(&self) -> Class {
        self.class
    }

    /// The `ErrorKind` variant's name (`Invalid`, `Budget`), given the program it was raised in.
    #[must_use]
    pub fn kind(&self, p: &Prepared) -> String {
        match self.value.field("kind").map(|k| k.repr) {
            Some(crate::value::Repr::Variant(e, i, _)) => variant_name(p, e, i),
            Some(crate::value::Repr::VariantP(v)) => variant_name(p, v.enum_, v.index),
            _ => "?".to_owned(),
        }
    }

    /// The message, if it is text.
    #[must_use]
    pub fn message(&self) -> Option<String> {
        self.value
            .field("message")
            .and_then(|m| m.as_text().map(str::to_owned))
    }

    /// For a `Budget` error, which budget (`steps`, `heap`, `call_depth`).
    #[must_use]
    pub fn budget(&self, p: &Prepared) -> Option<String> {
        self.payload_variant(p, "which")
    }

    /// For a `Denied` error, what refused (`attenuation`, `sees`, `secrecy`).
    #[must_use]
    pub fn denied_by(&self, p: &Prepared) -> Option<String> {
        self.payload_variant(p, "by")
    }

    fn payload_variant(&self, p: &Prepared, field: &str) -> Option<String> {
        let kind = self.value.field("kind")?;
        let crate::value::Repr::VariantP(v) = &kind.repr else {
            return None;
        };
        match v.payload.field(field)?.repr {
            crate::value::Repr::Variant(e, i, _) => Some(variant_name(p, e, i)),
            _ => None,
        }
    }
}

fn variant_name(p: &Prepared, e: u32, i: u32) -> String {
    p.enums
        .get(e as usize)
        .and_then(|en| en.variants.get(i as usize))
        .map_or_else(|| "?".to_owned(), |v| v.name.to_string())
}

/// The kinds the interpreter raises itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind<'a> {
    Invalid,
    Unsupported,
    Assertion,
    NotFound,
    SchemaMismatch,
    /// `Budget { which }`.
    Budget(&'static str),
    Cancelled,
    /// `Denied { by }`.
    Denied(&'static str),
    /// `User { tag }`, from `fail`, with the tag's labels.
    User(&'a str, Labels),
    Timeout,
    ToolFailed,
    ModelFailed,
    RateLimited,
    /// A replay diverged from its tape: never catchable.
    Replay,
}

impl Kind<'_> {
    fn name(self) -> &'static str {
        match self {
            Kind::Invalid => "Invalid",
            Kind::Unsupported => "Unsupported",
            Kind::Assertion => "Assertion",
            Kind::NotFound => "NotFound",
            Kind::SchemaMismatch => "SchemaMismatch",
            Kind::Budget(_) => "Budget",
            Kind::Cancelled => "Cancelled",
            Kind::Denied(_) => "Denied",
            Kind::User(..) => "User",
            Kind::Timeout => "Timeout",
            Kind::ToolFailed => "ToolFailed",
            Kind::ModelFailed => "ModelFailed",
            Kind::RateLimited => "RateLimited",
            Kind::Replay => "Replay",
        }
    }

    fn class(self) -> Class {
        match self {
            Kind::Budget(_) => Class::Budget,
            Kind::Cancelled => Class::Cancelled,
            Kind::Replay => Class::Replay,
            _ => Class::Catchable,
        }
    }
}

/// The `Site` record for a position.
pub(crate) fn site(p: &Prepared, loc: Loc) -> Value {
    let file = p
        .modules
        .get(loc.module as usize)
        .map_or_else(|| Arc::from("?"), |(_, path)| Arc::clone(path));
    let items = vec![
        Value::int(i64::from(loc.col)),
        Value::from_str(crate::value::Str::plain(&file)),
        Value::new_list(crate::plist::List::empty()),
        Value::int(i64::from(loc.line)),
    ];
    Value::new_record(&Heap::unmetered(), Arc::clone(&p.rt.site), items)
        .unwrap_or_else(|_| Value::unit())
}

/// The tag every `User` error has once it leaves an authored frame (stage 21).
pub const AUTHORED_TAG: &str = "authored";

/// An error leaving a frame of an authored harness (chapter 07; stage 21): the `User` tag,
/// which the authored code wrote and a caller reads as trusted `Str`, becomes the fixed
/// [`AUTHORED_TAG`], and the original tag moves into `data` as untrusted JSON
/// (`{ "tag": <tag>, "data": <the original data> }`, the tag keeping its labels); the site
/// becomes the engine's blank one (no file, line or column, no frame path). `message` and
/// `data` are untrusted already and stay. An error already rewritten (the fixed tag and a
/// blank site) is left as it is, so nested authored frames do not nest its data.
pub(crate) fn from_authored(p: &Prepared, mut e: RtError) -> RtError {
    let v = &e.value;
    let (Some(kind), Some(message), Some(site_v)) =
        (v.field("kind"), v.field("message"), v.field("site"))
    else {
        return e;
    };
    let data = v.field("data").unwrap_or_else(null);
    let heap = Heap::unmetered();
    let ek = p.rt.error_kind;
    let user = p.enums.get(ek as usize).and_then(|en| en.variant("User"));
    let blank_site = site_v
        .field("file")
        .and_then(|f| f.as_text().map(str::is_empty))
        .unwrap_or(false);
    let mut new_kind = kind.clone();
    let mut new_data = data.clone();
    if let crate::value::Repr::VariantP(vp) = &kind.repr
        && vp.enum_ == ek
        && Some(vp.index) == user
        && let Some(tag) = vp.payload.field("tag")
    {
        let text = tag.as_text().unwrap_or("");
        if text == AUTHORED_TAG && blank_site {
            return e;
        }
        let tag_json = Value::new_json(&heap, Json::Str(crate::value::Str::plain(text)))
            .map_or_else(|_| null(), |j| j.with_labels(tag.labels()));
        let entries = vec![(Value::text("tag"), tag_json), (Value::text("data"), data)];
        new_data = Value::new_json(&heap, Json::Object(entries.into_boxed_slice()))
            .unwrap_or_else(|_| null());
        new_kind = kind_value(p, Kind::User(AUTHORED_TAG, Labels::NONE));
    }
    let site = Value::new_record(
        &heap,
        Arc::clone(&p.rt.site),
        vec![
            Value::int(0),
            Value::text(""),
            Value::new_list(crate::plist::List::empty()),
            Value::int(0),
        ],
    )
    .unwrap_or_else(|_| Value::unit());
    if let Ok(value) = Value::new_record(
        &heap,
        Arc::clone(&p.rt.error),
        vec![new_data, new_kind, message, site],
    ) {
        e.value = value;
    }
    e
}

/// The `ErrorKind` value of `kind`.
fn kind_value(p: &Prepared, kind: Kind<'_>) -> Value {
    let heap = Heap::unmetered();
    let ek = p.rt.error_kind;
    let Some(index) = p.enums[ek as usize].variant(kind.name()) else {
        return Value::unit();
    };
    let payload = match kind {
        Kind::Budget(which) => {
            let bk = p.rt.budget_kind;
            let w = p.enums[bk as usize].variant(which).unwrap_or(0);
            p.layout_of(ek, index).and_then(|layout| {
                Value::new_record(
                    &heap,
                    Arc::clone(layout),
                    vec![Value::new_variant(&heap, bk, w, p.variant_weight(bk, w), None).ok()?],
                )
                .ok()
            })
        }
        Kind::Denied(by) => {
            let db = p.rt.denied_by;
            let b = p.enums[db as usize].variant(by).unwrap_or(0);
            p.layout_of(ek, index).and_then(|layout| {
                Value::new_record(
                    &heap,
                    Arc::clone(layout),
                    vec![Value::new_variant(&heap, db, b, p.variant_weight(db, b), None).ok()?],
                )
                .ok()
            })
        }
        Kind::User(tag, labels) => p.layout_of(ek, index).and_then(|layout| {
            Value::new_record(
                &heap,
                Arc::clone(layout),
                vec![Value::text(tag).with_labels(labels)],
            )
            .ok()
        }),
        _ => None,
    };
    Value::new_variant(&heap, ek, index, p.variant_weight(ek, index), payload)
        .unwrap_or_else(|_| Value::unit())
}

/// A JSON `null`.
pub(crate) fn null() -> Value {
    Value::new_json(&Heap::unmetered(), Json::Null).unwrap_or_else(|_| Value::unit())
}

/// An error of `kind` raised at `loc`. `labels` are those of the data the failed operation
/// read: they label the message, which may describe it.
pub(crate) fn raise(
    p: &Prepared,
    kind: Kind<'_>,
    message: &str,
    labels: Labels,
    loc: Loc,
) -> RtError {
    raise_with(p, kind, Value::text(message).with_labels(labels), None, loc)
}

/// An error with a given message value and `data`.
pub(crate) fn raise_with(
    p: &Prepared,
    kind: Kind<'_>,
    message: Value,
    data: Option<Value>,
    loc: Loc,
) -> RtError {
    RtError {
        value: error_value(p, kind, message, data, loc),
        class: kind.class(),
        scope: 0,
    }
}

/// The `Error` record for `kind` (what `fail` returns, without raising it).
pub(crate) fn error_value(
    p: &Prepared,
    kind: Kind<'_>,
    message: Value,
    data: Option<Value>,
    loc: Loc,
) -> Value {
    // An error record must always be built: data too deep to nest in it is left out.
    let data = data.filter(|d| d.depth() + 2 < crate::value::MAX_DEPTH);
    let items = vec![
        data.unwrap_or_else(null),
        kind_value(p, kind),
        message,
        site(p, loc),
    ];
    Value::new_record(&Heap::unmetered(), Arc::clone(&p.rt.error), items)
        .unwrap_or_else(|_| Value::unit())
}
