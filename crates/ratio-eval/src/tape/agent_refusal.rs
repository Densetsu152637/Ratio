//! Structural checks for terminal spawn refusals. The driver checks active caps in replay.

use std::collections::{HashMap, HashSet};

use super::{Event, Loaded, NodeId, event_at, in_frame, open};

pub(super) fn check_conflicts(loaded: &Loaded) -> Result<(), String> {
    if loaded.agent_refusals.is_empty() {
        return Ok(());
    }

    let refused = |key: &str| loaded.agent_refusals.contains_key(open::base(key));
    let mut seen = HashSet::new();
    for (i, event) in loaded.events.iter().enumerate() {
        if let Event::AgentRefuse { key, .. } = event {
            if !seen.insert(key.as_str()) {
                return Err(format!(
                    "{}: duplicate agent refusal at `{key}`",
                    event_at(i)
                ));
            }
        } else if let Some(key) = competing_key(event).filter(|key| refused(key)) {
            return Err(format!(
                "{}: `{}` at `{key}` conflicts with an agent refusal",
                event_at(i),
                event.name()
            ));
        }
    }
    if let Some(key) = loaded
        .entries
        .keys()
        .chain(loaded.outputs.keys())
        .filter(|key| refused(key))
        .min()
    {
        return Err(format!(
            "an effect entry at `{key}` conflicts with an agent refusal"
        ));
    }
    Ok(())
}

fn competing_key(event: &Event) -> Option<&str> {
    Some(match event {
        Event::Admit { key, .. }
        | Event::Wait { key }
        | Event::Refuse { key, .. }
        | Event::Complete { key, .. }
        | Event::Ended { key, .. }
        | Event::Reparent { key, .. }
        | Event::Clock { key, .. }
        | Event::Reading { key, .. }
        | Event::Fit { key, .. }
        | Event::Select { key, .. }
        | Event::Issue { key, .. }
        | Event::Interrupted { key, .. }
        | Event::Honoured { key } => key,
        Event::Cap { node, .. } => node,
        Event::CacheMiss { at, .. }
        | Event::CacheWait { at, .. }
        | Event::CacheCycle { at, .. }
        | Event::CacheHit { at, .. }
        | Event::CacheDone { at, .. }
        | Event::CachePromote { at, .. }
        | Event::CacheLeave { at, .. } => at,
        _ => return None,
    })
}

pub(super) fn check_ancestry(
    i: usize,
    key: &str,
    limiter: &str,
    root: &str,
    opened: &HashMap<&str, NodeId>,
) -> Result<(), String> {
    let owner = owner(key, root)
        .filter(|owner| opened.contains_key(owner))
        .ok_or_else(|| {
            format!(
                "{}: agent refusal at `{key}` has no valid effect key in an opened frame",
                event_at(i)
            )
        })?;
    let ancestor = owner == limiter
        || owner
            .strip_prefix(limiter)
            .is_some_and(|suffix| suffix.starts_with('/'));
    if !ancestor || !opened.contains_key(limiter) {
        return Err(format!(
            "{}: agent refusal limiter `{limiter}` is not an opened ancestor of `{owner}`",
            event_at(i)
        ));
    }
    Ok(())
}

fn owner<'a>(key: &'a str, root: &'a str) -> Option<&'a str> {
    let (_, effect) = key.rsplit_once('/')?;
    let (site, occurrence) = effect.strip_prefix('e')?.split_once('#')?;
    if !canonical_u32(site) || !canonical_u32(occurrence) {
        return None;
    }

    let frame = super::resumable::key_frame(key, root);
    in_frame(key, frame, root).then_some(frame)
}

fn canonical_u32(text: &str) -> bool {
    text.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && (text == "0" || !text.starts_with('0'))
        && text.parse::<u32>().is_ok()
}
