//! `model.render`, `model.prompt_hash` and `model.prioritize` (chapter 06, `model`): a prompt's
//! rendered messages, the hash of their canonical form, without sending anything, and a prompt
//! with the priority its trimmable sections give `model.fit`.

use super::{Args, arg};
use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::prompt::RenderError;
use crate::value::{Repr, Section, Value};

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
    let mut push = |cx: &mut Cx<'_>,
                    role: crate::prompt::Role,
                    text: String,
                    parts: &[crate::prompt::Part],
                    l: Labels| {
        let role = crate::model::util_unit(cx.p, "Role", role.name()).map_err(|f| fault(cx, f))?;
        let empty = Value::list(Vec::new()).map_err(|f| fault(cx, f))?;
        let images = parts
            .iter()
            .filter_map(|part| {
                let image = part.image.clone()?;
                Some(Value::from_image(image).with_labels(part.labels))
            })
            .collect();
        let images = crate::plist::List::from_vec(cx.heap, images)
            .map(Value::new_list)
            .map_err(|f| fault(cx, f))?;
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
                ("images", images),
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
        push(
            cx,
            crate::prompt::Role::System,
            r.system_text(),
            &r.system,
            l,
        )?;
    }
    for m in &r.messages {
        push(cx, m.role, m.text(), &m.parts, m.labels())?;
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

/// `model.prioritize(p, priority)`: `p` with `priority` (1 to 9; 1 goes first) on every trimmable
/// section (`context`, `data`, `image`, `example`, those of an included prompt too); a required
/// section keeps none. The priority's labels become the prompt's own: which sections `model.fit`
/// drops depends on it.
pub(super) fn prioritize(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    use ratio_ir::SectionKind;

    let p = arg(cx, args, 0)?;
    let n = arg(cx, args, 1)?;
    let labels = p.quick() | n.quick();
    let Some(level) = n
        .as_int()
        .filter(|n| (1..=crate::prompt::fit::MAX_PRIORITY).contains(n))
        .and_then(|n| u8::try_from(n).ok())
    else {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "a priority is an integer from 1 to 9",
            labels,
            cx.loc,
        ));
    };
    let Repr::Prompt(pd) = &p.repr else {
        return Err(raise(
            cx.p,
            Kind::Invalid,
            "`model.prioritize` takes a prompt",
            labels,
            cx.loc,
        ));
    };
    let mut sections = Vec::with_capacity(pd.sections.len());
    for s in &pd.sections {
        let trimmable = s.format.is_none()
            && matches!(
                s.kind,
                SectionKind::Context
                    | SectionKind::Data
                    | SectionKind::Image
                    | SectionKind::Example
            );
        let mut c = Section::new(cx.heap, s.kind, s.format.clone(), s.values.clone())
            .map_err(|f| cx.fault(f, labels))?
            .with_priority(if trimmable { Some(level) } else { None });
        c.included = s.included;
        c.kept = s.kept;
        sections.push(c);
    }
    Value::new_prompt(cx.heap, sections, pd.trusted)
        .map(|v| v.with_labels(p.labels() | n.quick()))
        .map_err(|f| cx.fault(f, labels))
}
