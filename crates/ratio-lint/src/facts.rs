//! What the rules read from the checker's tables: how often each local is used.

use std::collections::{HashMap, HashSet};

use ratio_check::{Key, LocalId, ModuleTable, Res};

/// How many name uses of each local the checker recorded, leaving out the uses in
/// `write_only` (the target of a plain assignment `x = e`, which writes and does not read).
#[must_use]
pub(crate) fn use_counts(table: &ModuleTable, write_only: &HashSet<Key>) -> HashMap<LocalId, u32> {
    let mut counts: HashMap<LocalId, u32> = HashMap::new();
    for (key, res) in &table.res {
        if let Res::Local(id) = res
            && !write_only.contains(key)
        {
            *counts.entry(*id).or_insert(0) += 1;
        }
    }
    counts
}
