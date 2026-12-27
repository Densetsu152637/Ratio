//! Shared helpers of the `model` and `think` tasks: arguments by name, values the interpreter
//! builds (records, variants), errors, and the built-in prompts' builder.

use std::sync::Arc;

use super::Ctx;
use crate::error::{Kind, RtError, raise, raise_with};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::fault_pub;
use crate::prepare::Prepared;
use crate::prompt::render::Renderer;
use crate::prompt::{RenderError, Rendered};
use crate::value::{Fault, Layout, Repr, Value};

/// The argument named `name` (by the checker's parameter order), if given.
pub(crate) fn arg(c: &Ctx, name: &str) -> Option<Value> {
    arg_of(&c.builtin, &c.args, name)
}

pub(crate) fn arg_of(builtin: &str, args: &[Option<Value>], name: &str) -> Option<Value> {
    let params = &crate::host::bridge::traits(builtin)?.params;
    let i = params.iter().position(|p| &**p == name)?;
    args.get(i).cloned().flatten()
}

/// The union of every argument's labels (a superset, in O(1) per argument).
pub(crate) fn args_labels(args: &[Option<Value>]) -> Labels {
    args.iter()
        .flatten()
        .fold(Labels::NONE, |l, v| l | v.quick())
}

pub(crate) fn invalid(c: &Ctx, msg: &str, labels: Labels) -> RtError {
    raise(&c.p, Kind::Invalid, msg, labels, c.loc)
}

pub(crate) fn fault(c: &Ctx, f: Fault, labels: Labels) -> RtError {
    fault_pub(&c.p, f, labels, c.loc)
}

/// `SchemaMismatch` with the violations as its message, labelled.
pub(crate) fn mismatch(c: &Ctx, violations: &[String], labels: Labels) -> RtError {
    let mut msg = String::from("the reply does not match the schema");
    for v in violations.iter().take(20) {
        msg.push_str("; ");
        msg.push_str(v);
    }
    raise_with(
        &c.p,
        Kind::SchemaMismatch,
        Value::text(&msg).with_labels(labels),
        None,
        c.loc,
    )
}

pub(crate) fn render_error(c: &Ctx, e: RenderError, labels: Labels) -> RtError {
    match e {
        RenderError::Invalid(m) => raise(&c.p, Kind::Invalid, &m, labels, c.loc),
        RenderError::Unsupported(m) => raise(&c.p, Kind::Unsupported, &m, labels, c.loc),
    }
}

/// A record of these fields (in any order), charged to `heap`.
pub(crate) fn rec(heap: &Heap, mut fields: Vec<(&str, Value)>) -> Result<Value, Fault> {
    fields.sort_by(|a, b| a.0.cmp(b.0));
    let layout = Arc::new(Layout {
        names: fields.iter().map(|(n, _)| Arc::from(*n)).collect(),
    });
    Value::new_record(heap, layout, fields.into_iter().map(|(_, v)| v).collect())
}

/// A unit variant of a prelude enum the interpreter builds (`RUNTIME_ENUMS`).
pub(crate) fn unit(p: &Prepared, enum_name: &str, name: &str) -> Result<Value, Fault> {
    let e = prelude(p, enum_name)?;
    let i = p.enums[e as usize]
        .variant(name)
        .ok_or_else(|| Fault::Invalid(format!("`{enum_name}` has no variant `{name}`")))?;
    Value::new_variant(&Heap::unmetered(), e, i, p.variant_weight(e, i), None)
}

/// A variant with a record payload of a prelude enum (`Fold.Next { acc }`).
pub(crate) fn with_payload(
    p: &Prepared,
    heap: &Heap,
    enum_name: &str,
    name: &str,
    fields: Vec<Value>,
) -> Result<Value, Fault> {
    let e = prelude(p, enum_name)?;
    let i = p.enums[e as usize]
        .variant(name)
        .ok_or_else(|| Fault::Invalid(format!("`{enum_name}` has no variant `{name}`")))?;
    let layout = p
        .layout_of(e, i)
        .cloned()
        .ok_or_else(|| Fault::Invalid(format!("`{enum_name}.{name}` has no payload")))?;
    let payload = Value::new_record(heap, layout, fields)?;
    Value::new_variant(heap, e, i, p.variant_weight(e, i), Some(payload))
}

fn prelude(p: &Prepared, enum_name: &str) -> Result<u32, Fault> {
    p.rt.prelude_enums
        .get(enum_name)
        .copied()
        .ok_or_else(|| Fault::Invalid(format!("the prelude enum `{enum_name}` is missing")))
}

/// A variant's enum name, variant name and payload.
pub(crate) fn variant_of(p: &Prepared, v: &Value) -> Option<(String, String, Option<Value>)> {
    let (e, i, payload) = match &v.repr {
        Repr::Variant(e, i, _) => (*e, *i, None),
        Repr::VariantP(vd) => (vd.enum_, vd.index, Some(vd.payload.clone())),
        _ => return None,
    };
    let en = p.enums.get(e as usize)?;
    Some((
        en.name.to_string(),
        en.variants.get(i as usize)?.name.to_string(),
        payload,
    ))
}

/// A `Result`'s outcome: `Ok(value)` or `Err(error value)`.
pub(crate) fn result_of(p: &Prepared, r: &Value) -> Result<Value, Value> {
    match variant_of(p, r) {
        Some((_, name, Some(payload))) if name == "Ok" => Ok(payload
            .field("value")
            .unwrap_or_default()
            .with_labels(r.labels())),
        Some((_, _, payload)) => Err(payload
            .and_then(|x| x.field("error"))
            .unwrap_or_default()
            .with_labels(r.labels())),
        None => Err(Value::unit()),
    }
}

/// An error value raised again.
pub(crate) fn reraise(e: Value) -> RtError {
    RtError {
        value: e,
        class: crate::error::Class::Catchable,
        scope: 0,
    }
}

/// An integer argument with its default, within `lo..=hi`.
pub(crate) fn int_in(c: &Ctx, name: &str, default: i64, lo: i64, hi: i64) -> Result<i64, RtError> {
    match arg(c, name) {
        None => Ok(default),
        Some(v) => match v.as_int() {
            Some(i) if (lo..=hi).contains(&i) => Ok(i),
            _ => Err(invalid(
                c,
                &format!("`{name}` must be an integer from {lo} to {hi}"),
                v.quick(),
            )),
        },
    }
}

/// `opts.repairs`, or `default`; at most [`super::MAX_REPAIRS`].
pub(crate) fn repairs(c: &Ctx, default: u32) -> Result<u32, RtError> {
    let Some(r) = arg(c, "opts").and_then(|o| o.field("repairs")) else {
        return Ok(default);
    };
    if r.is_none() {
        return Ok(default);
    }
    match r.as_int() {
        Some(i) if (0..=super::MAX_REPAIRS).contains(&i) => Ok(u32::try_from(i).unwrap_or(0)),
        _ => Err(invalid(
            c,
            &format!("`opts.repairs` must be from 0 to {}", super::MAX_REPAIRS),
            r.quick(),
        )),
    }
}

/// The text of a value (text as is, anything else as compact JSON).
pub(crate) fn text_of(p: &Prepared, v: &Value) -> String {
    if let Some(t) = v.as_text() {
        t.to_owned()
    } else {
        let mut s = String::new();
        crate::json::write(p, v, &mut s);
        s
    }
}

/// The builder of a built-in prompt: its system text, trusted instructions (with trusted
/// arguments filled in), framed data, and a schema.
pub(crate) struct Prompt<'a> {
    r: Renderer<'a>,
    bp: Option<&'static ratio_ir::prompts::BuiltinPrompt>,
}

impl<'a> Prompt<'a> {
    pub(crate) fn new(p: &'a Prepared, builtin: &str) -> Result<Prompt<'a>, RenderError> {
        let bp = ratio_ir::prompts::of(builtin);
        let mut r = Renderer::new(p);
        if let Some(b) = bp {
            r.system(b.text("system"), Labels::NONE)?;
        }
        Ok(Prompt { r, bp })
    }

    /// Starts from a program's prompt value.
    pub(crate) fn from_prompt(
        p: &'a Prepared,
        builtin: &str,
        v: &Value,
    ) -> Result<Prompt<'a>, RenderError> {
        Prompt::from_renderer(Renderer::new(p), builtin, v)
    }

    /// [`Prompt::from_prompt`] without the program's format sections, for a free call.
    pub(crate) fn free_from_prompt(
        p: &'a Prepared,
        builtin: &str,
        v: &Value,
    ) -> Result<Prompt<'a>, RenderError> {
        Prompt::from_renderer(Renderer::new(p).without_formats(), builtin, v)
    }

    /// Skips the format sections of the program's prompts added from here on.
    pub(crate) fn without_formats(mut self) -> Prompt<'a> {
        self.r = self.r.without_formats();
        self
    }

    fn from_renderer(
        mut r: Renderer<'a>,
        builtin: &str,
        v: &Value,
    ) -> Result<Prompt<'a>, RenderError> {
        r.prompt(v)?;
        Ok(Prompt {
            r,
            bp: ratio_ir::prompts::of(builtin),
        })
    }

    /// Adds the built-in's part `name`, with `args` filled in; `labels` are the labels of the
    /// (trusted) arguments.
    pub(crate) fn part(
        &mut self,
        name: &str,
        args: &[(&str, &str)],
        labels: Labels,
    ) -> Result<(), RenderError> {
        let text = self.bp.map_or("", |b| b.text(name));
        if text.is_empty() {
            return Ok(());
        }
        let t = ratio_ir::prompts::fill(text, args);
        self.r.user("instruct", t, true, labels)
    }

    /// Adds trusted text of the program's own (a rubric's lines).
    pub(crate) fn trusted(&mut self, text: String, labels: Labels) -> Result<(), RenderError> {
        self.r.user("instruct", text, true, labels)
    }

    pub(crate) fn data(&mut self, label: &str, v: &Value) -> Result<(), RenderError> {
        self.r.data_value(label, v)
    }

    /// A program's `context: Prompt` argument: its sections rendered in place, each part
    /// keeping its trust and labels (framed data stays framed; the prompt's own trusted text
    /// stays trusted, its system text included; prior turns are framed as data).
    pub(crate) fn context(&mut self, v: &Value) -> Result<(), RenderError> {
        self.r.include_prompt(v)
    }

    pub(crate) fn schema(&mut self, schema: &str) -> Result<(), RenderError> {
        self.r.format(schema)
    }

    pub(crate) fn finish(self) -> Result<(Rendered, u64), RenderError> {
        self.r.finish()
    }
}

/// A repair request: the request as it was, the previous reply and the violations as data,
/// and the repair instruction.
pub(crate) fn repair(
    p: &Prepared,
    base: &Rendered,
    reply: &Value,
    violations: &[String],
    quotes: bool,
) -> Result<(Rendered, u64), RenderError> {
    // Quotes not found are asked for again in their own words.
    let instruction = if quotes {
        ratio_ir::prompts::of("quote").map_or(ratio_ir::prompts::REPAIR, |b| b.text("repair"))
    } else {
        ratio_ir::prompts::REPAIR
    };
    repair_with(p, base, reply, violations, instruction)
}

/// [`repair`] with the instruction a built-in gives itself.
pub(crate) fn repair_with(
    p: &Prepared,
    base: &Rendered,
    reply: &Value,
    violations: &[String],
    instruction: &str,
) -> Result<(Rendered, u64), RenderError> {
    let mut r = Renderer::from_rendered(p, base.clone());
    r.data_as(
        "repair",
        "previous reply",
        reply.as_text().unwrap_or_default(),
        reply.quick(),
    )?;
    let mut problems = String::new();
    for v in violations.iter().take(50) {
        problems.push_str(v);
        problems.push('\n');
    }
    r.data_as("repair", "problems", problems.trim_end(), reply.quick())?;
    r.user("instruct", instruction.to_owned(), true, Labels::NONE)?;
    r.finish()
}

/// The text an entry's `system` setting replaces the main conversation's system prompt with,
/// or its `system_append` adds after the engine's own (chapter 04, `context: main`): a `Str`,
/// or a trusted prompt's whole rendered text. A labelled or untrusted one is refused (the
/// checker refuses it too).
///
/// # Errors
///
/// When it is labelled, or does not render.
pub(crate) fn main_system(p: &Prepared, v: &Value) -> Result<Arc<str>, String> {
    if crate::sink::check(v).is_err() {
        return Err("a secret in the main conversation's system prompt".to_owned());
    }
    if let Some(t) = v.as_text() {
        return Ok(Arc::from(t));
    }
    let mut r = Renderer::new(p);
    r.prompt(v).map_err(|e| format!("{e:?}"))?;
    system_text(r.out)
}

/// A rendered prompt's whole text as a system prompt; refused when any part of it is not the
/// program's own trusted text (the checker's rule, held at run time too).
fn system_text(out: Rendered) -> Result<Arc<str>, String> {
    let mut parts = out.system;
    for m in out.messages {
        parts.extend(m.parts);
    }
    if parts.iter().any(|x| !x.trusted) {
        return Err("an untrusted prompt as the main conversation's system prompt".to_owned());
    }
    let text = parts
        .iter()
        .map(|x| x.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    Ok(Arc::from(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompt::{Plain, render_plain};

    #[test]
    fn an_untrusted_part_is_refused_as_a_system_prompt() {
        let ok = render_plain(&[
            Plain::System("Be good.".to_owned()),
            Plain::Instruct("Hi".to_owned()),
        ])
        .unwrap();
        assert_eq!(&*system_text(ok).unwrap(), "Be good.\n\nHi");
        let bad = render_plain(&[Plain::Data {
            label: "x".to_owned(),
            text: "evil".to_owned(),
        }])
        .unwrap();
        assert!(system_text(bad).is_err());
    }
}
