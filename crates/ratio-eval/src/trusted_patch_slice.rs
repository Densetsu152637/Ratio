//! Protect checked trust sites and the package items that can supply their inputs.

use std::collections::{BTreeMap, BTreeSet};

use ratio_check::{Checked, ItemRef, Origin, Res};
use ratio_names::{Loaded, ModuleId};

use super::{Refusal, item_source};

type Item = (ModuleId, usize);

pub(super) fn check(
    base: &Loaded,
    base_check: &Checked,
    candidate: &Loaded,
    candidate_check: &Checked,
) -> Result<(), Refusal> {
    let sites = |checked: &Checked| {
        checked
            .trust_sites
            .iter()
            .fold(BTreeMap::new(), |mut counts, site| {
                *counts.entry((site.module, site.item)).or_insert(0usize) += 1;
                counts
            })
    };
    if sites(base_check) != sites(candidate_check) {
        return Err(Refusal::TrustBoundary);
    }
    let entry = base.entry.ok_or(Refusal::Check)?;
    let before = base.module(entry).ok_or(Refusal::Check)?;
    let after = candidate.module(entry).ok_or(Refusal::Check)?;
    let changed = before
        .ast
        .items
        .iter()
        .zip(&after.ast.items)
        .enumerate()
        .filter(|(_, (old, new))| item_source(old) != item_source(new))
        .map(|(index, _)| (entry, index))
        .collect::<BTreeSet<_>>();
    if changed.is_empty() || base_check.trust_sites.is_empty() {
        return Ok(());
    }
    if reaches_edit(base, base_check, &changed)?
        || reaches_edit(candidate, candidate_check, &changed)?
    {
        return Err(Refusal::TrustBoundary);
    }
    Ok(())
}

fn reaches_edit(
    loaded: &Loaded,
    checked: &Checked,
    changed: &BTreeSet<Item>,
) -> Result<bool, Refusal> {
    let mut references = BTreeMap::<Item, Vec<Item>>::new();
    let mut pending = checked
        .trust_sites
        .iter()
        .map(|site| (site.module, site.item))
        .collect::<Vec<_>>();
    for (index, module) in loaded.modules.iter().enumerate() {
        let id = ModuleId(index);
        let table = checked.table(id).ok_or(Refusal::Check)?;
        for item in 0..module.ast.items.len() {
            if checked
                .summary(id, item)
                .is_some_and(|summary| !summary.trust_sites.is_empty())
            {
                pending.push((id, item));
            }
        }
        let item_at = |start, end| {
            let index = module
                .ast
                .items
                .partition_point(|item| item.span.start <= start);
            let index = index.checked_sub(1)?;
            (end <= module.ast.items[index].span.end).then_some(index)
        };
        let resolved = table.res.iter().filter_map(|(key, res)| match res {
            Res::Item(item) => Some((key, *item)),
            _ => None,
        });
        let calls = table
            .calls
            .iter()
            .filter_map(|(key, call)| call.callee.map(|item| (key, item)));
        for (key, reference) in resolved.chain(calls) {
            let ItemRef {
                origin: Origin::Module(target),
                index,
            } = reference
            else {
                continue;
            };
            if let Some(source) = item_at(key.start, key.end) {
                references
                    .entry((id, source))
                    .or_default()
                    .push((target, index));
            }
        }
    }
    let mut seen = BTreeSet::new();
    while let Some(item) = pending.pop() {
        if changed.contains(&item) {
            return Ok(true);
        }
        if seen.insert(item) {
            pending.extend(references.get(&item).into_iter().flatten().copied());
        }
    }
    Ok(false)
}
