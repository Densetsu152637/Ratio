//! Conversion between model replies and their tape values.

use super::super::{self as host, Labelled};
use crate::value::Value;

/// The value a model reply is given to the machine (and taped) as: its text, or, when it came
/// with token log probabilities or a mechanism, `{ text, tokens?: [{ token, logprob,
/// top: [{ token, logprob }] }], mechanism?: "native" | "grammar" }`.
pub(crate) fn response_value(r: &host::ModelResponse) -> Value {
    let v = tokens_value(r);
    let Some(m) = r.constrained else {
        return v;
    };
    let mut fields = vec![("mechanism", Value::text(m.name()))];
    if v.as_text().is_some() {
        fields.push(("text", v.clone()));
    } else {
        fields.push(("text", v.field("text").unwrap_or_default()));
        fields.push(("tokens", v.field("tokens").unwrap_or_default()));
    }
    Value::record(fields).unwrap_or(v)
}

/// The mechanism a taped or delivered model answer names (`None` when it names none).
///
/// # Errors
///
/// When it names one this library does not know.
pub(crate) fn answer_mechanism(v: &Value) -> Result<Option<host::Mechanism>, String> {
    if v.as_text().is_some() {
        return Ok(None);
    }
    match v.field("mechanism").filter(|m| !m.is_none()) {
        None => Ok(None),
        Some(m) => m
            .as_text()
            .and_then(host::Mechanism::named)
            .map(Some)
            .ok_or_else(|| "a model answer names an unknown mechanism".to_owned()),
    }
}

fn tokens_value(r: &host::ModelResponse) -> Value {
    let text = Value::text(&r.text.value).with_labels(r.text.labels);
    let Some(tokens) = &r.tokens else {
        return text;
    };
    let tok = |t: &str, lp: f64| {
        Value::record(vec![
            ("logprob", Value::float(lp)),
            ("token", Value::text(t).with_labels(r.text.labels)),
        ])
    };
    let mut items = Vec::with_capacity(tokens.len());
    for t in tokens {
        let top: Vec<Value> = t
            .top
            .iter()
            .filter_map(|(s, lp)| tok(s, *lp).ok())
            .collect();
        let Ok(top) = Value::list(top) else {
            return text;
        };
        let Ok(rec) = Value::record(vec![
            ("logprob", Value::float(t.logprob)),
            ("token", Value::text(&t.token).with_labels(r.text.labels)),
            ("top", top),
        ]) else {
            return text;
        };
        items.push(rec);
    }
    match Value::list(items)
        .and_then(|l| Value::record(vec![("text", text.clone()), ("tokens", l)]))
    {
        Ok(v) => v,
        Err(_) => text,
    }
}

/// A `Finish` as the tape and the language name it (`stop`, `length`, `cancelled`).
pub(crate) fn finish_name(f: host::Finish) -> &'static str {
    match f {
        host::Finish::Done => "stop",
        host::Finish::MaxTokens => "length",
        host::Finish::Cancelled => "cancelled",
        host::Finish::ToolCalls => "tool_calls",
    }
}

/// What a plain `model.chat` records: the host's reply facts, `{ text, usage: { input, output,
/// cost }, finish, model, tool_calls? }` (`finish` a plain string; `tool_calls`, `[{ id, name,
/// arguments }]` with the arguments as labelled JSON text, only when the reply has some, so a
/// reply without them is taped as before), never the program's `ModelReply`, which both live
/// and replay build from this ([`value_response`] reads it back).
pub(crate) fn chat_tape_value(r: &host::ModelResponse, model: &str) -> Value {
    let int = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    let text = Value::text(&r.text.value).with_labels(r.text.labels);
    let Ok(usage) = Value::record(vec![
        ("cost", int(r.usage.cost)),
        ("input", int(r.usage.input_tokens)),
        ("output", int(r.usage.output_tokens)),
    ]) else {
        return text;
    };
    let mut fields = vec![
        ("finish", Value::text(finish_name(r.finish))),
        ("model", Value::text(model)),
        ("text", text.clone()),
        ("usage", usage),
    ];
    if !r.tool_calls.is_empty() {
        let calls: Vec<Value> = r
            .tool_calls
            .iter()
            .filter_map(|c| {
                Value::record(vec![
                    (
                        "arguments",
                        Value::text(&c.arguments.value).with_labels(c.arguments.labels),
                    ),
                    ("id", Value::text(&c.id)),
                    ("name", Value::text(&c.name)),
                ])
                .ok()
            })
            .collect();
        let Ok(calls) = Value::list(calls) else {
            return text;
        };
        fields.push(("tool_calls", calls));
    }
    Value::record(fields).unwrap_or(text)
}

/// The tool calls a taped `model.chat` answer holds ([`chat_tape_value`]'s `tool_calls`), each
/// call's arguments with every label read with them.
fn taped_tool_calls(v: &Value) -> Vec<host::ToolCall> {
    let Some(items) = v.field("tool_calls").and_then(|l| l.elements()) else {
        return Vec::new();
    };
    let text = |c: &Value, name: &str| {
        c.field(name)
            .and_then(|x| x.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    items
        .iter()
        .map(|c| {
            let arguments = c.field("arguments").unwrap_or_default();
            host::ToolCall::new(
                &text(c, "id"),
                &text(c, "name"),
                Labelled::new(
                    arguments.as_text().unwrap_or_default().to_owned(),
                    arguments.quick(),
                ),
            )
        })
        .collect()
}

/// The token a taped answer holds with its log probability and its top alternatives.
fn taped_logprob(i: &Value) -> host::TokenLogprob {
    let token = |x: &Value| {
        x.field("token")
            .and_then(|t| t.as_text().map(str::to_owned))
            .unwrap_or_default()
    };
    let logprob = |x: &Value| x.field("logprob").and_then(|l| l.as_float()).unwrap_or(0.0);
    host::TokenLogprob {
        token: token(i),
        logprob: logprob(i),
        top: i
            .field("top")
            .and_then(|x| x.elements())
            .unwrap_or_default()
            .iter()
            .map(|e| (token(e), logprob(e)))
            .collect(),
    }
}

/// The reply a taped model answer holds ([`response_value`] read back).
pub(crate) fn value_response(v: &Value) -> host::ModelResponse {
    let (text, tokens) = if let Some(t) = v.as_text() {
        (Labelled::new(t.to_owned(), v.quick()), None)
    } else {
        let t = v.field("text").unwrap_or_default();
        let tokens = v
            .field("tokens")
            .and_then(|l| l.elements())
            .map(|items| items.iter().map(taped_logprob).collect());
        (
            Labelled::new(t.as_text().unwrap_or_default().to_owned(), v.quick()),
            tokens,
        )
    };
    // A `model.chat` entry also holds the usage and finish the host reported; an older one (a
    // plain text) has the defaults.
    let usage = v
        .field("usage")
        .filter(|u| !u.is_none())
        .map(|u| {
            let n = |k: &str| {
                u.field(k)
                    .and_then(|x| x.as_int())
                    .and_then(|x| u64::try_from(x).ok())
                    .unwrap_or(0)
            };
            host::Usage {
                input_tokens: n("input"),
                output_tokens: n("output"),
                cost: n("cost"),
            }
        })
        .unwrap_or_default();
    let finish = match v.field("finish").as_ref().and_then(Value::as_text) {
        Some("length") => host::Finish::MaxTokens,
        Some("cancelled") => host::Finish::Cancelled,
        Some("tool_calls") => host::Finish::ToolCalls,
        _ => host::Finish::Done,
    };
    host::ModelResponse {
        text,
        usage,
        tokens,
        finish,
        constrained: answer_mechanism(v).ok().flatten(),
        tool_calls: taped_tool_calls(v),
    }
}
