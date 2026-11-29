//! `model.render` and `model.prompt_hash` (chapter 06, `model`): a prompt's rendered messages,
//! and the hash of their canonical form, without sending anything.

use super::{Args, arg};
use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::prompt::RenderError;
use crate::value::Value;

fn rendered(cx: &mut Cx<'_>, args: &Args) -> Result<(crate::prompt::Rendered, Labels), RtError> {
    let p = arg(cx, args, 0)?;
    let labels = p.quick();
    match crate::prompt::render::render(cx.p, p) {
        Ok((r, work)) => {
            // Rendering past the value's own weight (framing, defusing) is paid for too.
            cx.debit = cx.debit.saturating_add(work.div_ceil(64));
            Ok((r, labels))
        }
        Err(RenderError::Invalid(m)) => Err(raise(cx.p, Kind::Invalid, &m, labels, cx.loc)),
        Err(RenderError::Unsupported(m)) => Err(raise(cx.p, Kind::Unsupported, &m, labels, cx.loc)),
    }
}

/// `model.render(p, model)`: the messages, system first, as `Message` records.
pub(super) fn render(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (r, labels) = rendered(cx, args)?;
    let fault = |cx: &Cx<'_>, f| cx.fault(f, labels);
    let mut out = Vec::new();
    let mut push = |cx: &mut Cx<'_>, role: crate::prompt::Role, text: String, l: Labels| {
        let role = crate::model::util_unit(cx.p, "Role", role.name()).map_err(|f| fault(cx, f))?;
        let empty = Value::list(Vec::new()).map_err(|f| fault(cx, f))?;
        let m = crate::model::util_rec(
            cx.heap,
            vec![
                ("role", role),
                (
                    "text",
                    Value::new_text(cx.heap, text)
                        .map_err(|f| fault(cx, f))?
                        .with_labels(l),
                ),
                ("images", empty.clone()),
                ("tool_calls", empty),
                ("tool_call_id", Value::none()),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        out.push(m);
        Ok::<(), RtError>(())
    };
    if !r.system.is_empty() {
        let l = r.system.iter().fold(Labels::NONE, |a, p| a | p.labels);
        push(cx, crate::prompt::Role::System, r.system_text(), l)?;
    }
    for m in &r.messages {
        push(cx, m.role, m.text(), m.labels())?;
    }
    Value::list(out)
        .map(|v| v.with_labels(labels))
        .map_err(|f| cx.fault(f, labels))
}

/// `model.prompt_hash(p)`: `sha256:` of the canonical rendered prompt.
pub(super) fn prompt_hash(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let (r, labels) = rendered(cx, args)?;
    Ok(Value::text(&r.hash()).with_labels(labels))
}

/// `model.route(tier, location, tags, min_context)`: `ModelRef.Routed { tier, location, tags }`
/// (resolved only when a call uses it; `min_context` is the router's, not part of the value).
pub(super) fn route(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let get = |i: usize| args.get(i).cloned().flatten();
    let labels = args
        .iter()
        .flatten()
        .fold(Labels::NONE, |l, v| l | v.quick());
    let tags = match get(2) {
        Some(t) => t,
        None => Value::list(Vec::new()).map_err(|f| cx.fault(f, labels))?,
    };
    // Payload fields in name order: location, tags, tier.
    crate::model::util_payload(
        cx.p,
        cx.heap,
        "ModelRef",
        "Routed",
        vec![
            get(1).unwrap_or_else(Value::none),
            tags,
            get(0).unwrap_or_else(Value::none),
        ],
    )
    .map(|v| v.with_labels(labels))
    .map_err(|f| cx.fault(f, labels))
}
