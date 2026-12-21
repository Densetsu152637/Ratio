//! What a run starts from: its entry, its argument, its scope and its seed.

use crate::frame::{Caps, FrameOrigin, Scope, Sees};
use crate::value::Value;
use crate::{Entry, Prepared};

use super::spec::{EntryKind, Task};

/// The session a run starts in: the suite's budget, unattended, and `sees` only `secrets`, as
/// a test's.
pub(super) fn run_scope(budget: Caps) -> Scope {
    let mut scope = Scope::session();
    scope.attended = false;
    scope.budget = budget;
    scope.sees = Sees::NONE.with(crate::frame::SeesItem::Secrets);
    scope
}

/// The entry `kind` of the package `package` in `p`: its origin and item.
pub(super) fn entry_of(
    p: &Prepared,
    package: &str,
    kind: EntryKind,
) -> Result<(Entry, u32, FrameOrigin), String> {
    let want = match kind {
        EntryKind::Turn => "turn",
        EntryKind::Task => "task",
    };
    let mut found = p
        .signatures
        .iter()
        .filter(|(_, s)| s.entry.as_deref() == Some(want))
        .filter_map(|(&item, s)| {
            let module = p.modules.get(s.item.module as usize)?;
            (&*module.0 == package).then_some((item, s))
        })
        .collect::<Vec<_>>();
    found.sort_by_key(|(item, _)| *item);
    let (item, sig) = found
        .first()
        .ok_or_else(|| format!("the package has no `@{want}` entry"))?;
    let param = sig
        .params
        .first()
        .map(|(_, t, _)| *t)
        .ok_or_else(|| format!("the `@{want}` entry takes no input"))?;
    let crate::prepare::PItemKind::Func(func) = p.items[*item as usize].kind else {
        return Err(format!("the `@{want}` entry is not a harness"));
    };
    let FrameOrigin::Harness {
        package,
        entry_hash,
        key,
    } = p.harness_origin(func)
    else {
        return Err("no entry origin".to_owned());
    };
    Ok((
        Entry(*item),
        param,
        FrameOrigin::Entry {
            package,
            entry_hash,
            key,
        },
    ))
}

/// The entry's argument for `task`: the turn's message, or the task's brief.
pub(super) fn entry_arg(
    p: &Prepared,
    kind: EntryKind,
    ty: u32,
    task: &Task,
) -> Result<Value, String> {
    let mut text = String::new();
    crate::json::quote(&task.text, &mut text);
    let mut title = String::new();
    crate::json::quote(&task.id, &mut title);
    let json = match kind {
        EntryKind::Turn => format!(
            "{{\"message\":{text},\"payloads\":[],\"attachments\":[],\"index\":0,\"resumed\":false}}"
        ),
        EntryKind::Task => format!(
            "{{\"brief\":{text},\"title\":{title},\"access\":\"read\",\"follow_up\":false}}"
        ),
    };
    let heap = crate::Heap::unmetered();
    let j = crate::json::parse(&heap, &json, crate::Labels::NONE)
        .map_err(|_| "the task's input".to_owned())?;
    match crate::json::decode(p, &heap, &j, ty) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(violations)) => Err(format!(
            "the entry's input does not fit: {}",
            violations.join("; ")
        )),
        Err(_) => Err("the entry's input is too large".to_owned()),
    }
}

/// The seed of a suite run: SHA-256 of `"ratio-suite"`, the suite's name, a zero byte, the
/// task's id and the run's index as four little-endian bytes. It seeds the run's random
/// generators (`ScriptedHost::with_seed`), so a host that seeds its own the same way draws the
/// same numbers a scripted run does.
#[must_use]
pub fn run_seed(suite: &str, task: &str, run: u32) -> [u8; 32] {
    let mut s = b"ratio-suite".to_vec();
    s.extend_from_slice(suite.as_bytes());
    s.push(0);
    s.extend_from_slice(task.as_bytes());
    s.extend_from_slice(&run.to_le_bytes());
    ratio_check::sha256(&s)
}

/// The seed of a task's scorer: [`run_seed`] with the suite name `"score"` and run index 0, so
/// every run of a task is scored from one seed, whatever the suite is called.
#[must_use]
pub fn scorer_seed(task: &str) -> [u8; 32] {
    run_seed("score", task, 0)
}
