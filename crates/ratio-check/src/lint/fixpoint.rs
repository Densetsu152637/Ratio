//! The stated summaries of the declarations, computed over the call graph with a worklist.

use std::collections::{HashMap, VecDeque};

use ratio_names::ModuleId;
use ratio_syntax::ast::ItemKind;

use crate::analysis::Results;
use crate::check::{Checker, ItemSig};
use crate::stated::{Dep, StatedSummary};
use crate::tables::{ItemRef, LocalId, Origin, Res};

use super::{Global, MAX_WALKS_PER_ITEM, St, WalkCx};

impl Checker<'_> {
    /// Every parameter bit of `r`, for a summary that fails closed (missing, unsettled, or past
    /// the budget); none when the program makes no formal evaluation (`formal`), as nothing
    /// can reach one then.
    pub(super) fn reach_all(&self, r: ItemRef, formal: bool) -> Dep {
        if !formal {
            return Dep::NONE;
        }
        let n = match self.sig(r) {
            ItemSig::Fn(sig) => sig.params.len(),
            _ => 0,
        };
        (0..n).fold(Dep::NONE, |reach, i| {
            reach | Dep::value_of(i) | Dep::quote_of(i)
        })
    }

    /// Whether any checked module calls or names `formal.eval` or `think.formalise`.
    fn uses_formal(&self) -> bool {
        let formal = |r: &ItemRef| {
            matches!(
                self.builtin_names(*r),
                Some(
                    ("formal", "eval")
                        | ("think", "formalise")
                        | ("commitments", "propose" | "read")
                )
            )
        };
        self.tables.iter().enumerate().any(|(m, table)| {
            self.checked[m]
                && (table
                    .res
                    .values()
                    .any(|r| matches!(r, Res::Item(r) if formal(r)))
                    || table
                        .calls
                        .values()
                        .any(|i| i.callee.as_ref().is_some_and(formal)))
        })
    }

    /// Each item's [`StatedSummary`] and each package's `state` bits, over the call graph: a
    /// worklist from every item, re-walking an item's callers when its summary grows. Past
    /// [`MAX_WALKS_PER_ITEM`] walks per item, every result and `state` counts as stated and
    /// every parameter as reaching an input.
    pub(super) fn stated_fixpoint(
        &self,
        results: &Results,
        binds: &[Vec<(usize, usize, LocalId)>],
        packages: &[usize],
    ) -> Global {
        let mut global = Global {
            packages: packages.to_vec(),
            formal: self.uses_formal(),
            ..Global::default()
        };
        let CallGraph { nodes, callers } = self.call_graph();
        for &node in &nodes {
            global.summaries.insert(node, StatedSummary::default());
        }
        let in_package: Vec<usize> = nodes.iter().map(|(m, _)| packages[m.0]).collect();
        let mut queued = vec![true; nodes.len()];
        let mut work: VecDeque<usize> = (0..nodes.len()).collect();
        let budget = self
            .stated_budget
            .unwrap_or_else(|| nodes.len().saturating_mul(MAX_WALKS_PER_ITEM) + 1024);
        let mut spent = 0usize;
        while let Some(i) = work.pop_front() {
            queued[i] = false;
            spent += 1;
            if spent > budget {
                self.give_up(&mut global, &nodes);
                return global;
            }
            let (module, index) = nodes[i];
            let (summary, writes) = {
                let cx = WalkCx {
                    results,
                    binds,
                    global: &global,
                    packages,
                };
                let st = self.walk(&cx, module, index, false);
                (self.summary_of(&st, module, index), st.state_writes)
            };
            let old = global.summaries.entry((module, index)).or_default();
            let grown = grow_summary(summary, old);
            if grown != *old {
                *old = grown;
                enqueue(callers[i].iter().copied(), &mut queued, &mut work);
            }
            let package = packages[module.0];
            let e = global.state.entry(package).or_default();
            let next = (e.0 | writes.0, e.1 | writes.1);
            if next != *e {
                *e = next;
                let same = (0..nodes.len()).filter(|&n| in_package[n] == package);
                enqueue(same, &mut queued, &mut work);
            }
        }
        global
    }

    /// The call graph of the checked modules: every item as a node, and for each node the nodes
    /// that name it (a use of an item belongs to the item whose span holds it).
    fn call_graph(&self) -> CallGraph {
        let mut nodes: Vec<(ModuleId, usize)> = Vec::new();
        let mut node_of: HashMap<(ModuleId, usize), usize> = HashMap::new();
        let mut starts: Vec<Vec<(usize, usize)>> = vec![Vec::new(); self.loaded.modules.len()];
        for (m, starts) in starts.iter_mut().enumerate() {
            if !self.checked[m] {
                continue;
            }
            for (index, item) in self.loaded.modules[m].ast.items.iter().enumerate() {
                node_of.insert((ModuleId(m), index), nodes.len());
                nodes.push((ModuleId(m), index));
                starts.push((item.span.start, index));
            }
            starts.sort_unstable();
        }
        let mut callers: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
        for (m, table) in self.tables.iter().enumerate() {
            if !self.checked[m] {
                continue;
            }
            for (key, r) in &table.res {
                let Res::Item(ItemRef {
                    origin: Origin::Module(to),
                    index,
                }) = r
                else {
                    continue;
                };
                let i = starts[m].partition_point(|(s, _)| *s <= key.start);
                let Some(&(_, from)) = i.checked_sub(1).and_then(|i| starts[m].get(i)) else {
                    continue;
                };
                if let (Some(&f), Some(&t)) = (
                    node_of.get(&(ModuleId(m), from)),
                    node_of.get(&(*to, *index)),
                ) {
                    callers[t].push(f);
                }
            }
        }
        for c in &mut callers {
            c.sort_unstable();
            c.dedup();
        }
        CallGraph { nodes, callers }
    }

    /// The analysis did not settle within its budget: everything counts as stated, every
    /// parameter reaches an input when the program makes a formal evaluation at all, and a named
    /// prompt's sections are unknown (its quotes are stated).
    fn give_up(&self, global: &mut Global, nodes: &[(ModuleId, usize)]) {
        global.gave_up = true;
        for (module, index) in nodes {
            let r = ItemRef {
                origin: Origin::Module(*module),
                index: *index,
            };
            let reach = self.reach_all(r, global.formal);
            global.summaries.insert(
                (*module, *index),
                StatedSummary {
                    result: (Dep::STATED, Dep::STATED),
                    reach,
                    sections: Vec::new(),
                },
            );
        }
        for v in global.state.values_mut() {
            *v = (Dep::STATED, Dep::STATED);
        }
        for p in self.packages() {
            global.state.insert(p, (Dep::STATED, Dep::STATED));
        }
    }

    /// What a walked item exports.
    fn summary_of(&self, st: &St<'_>, module: ModuleId, index: usize) -> StatedSummary {
        let item = &self.module(module).ast.items[index];
        let mut sections = Vec::new();
        if let ItemKind::Prompt(decl) = &item.kind {
            self.sections(st, &decl.body, &mut sections);
        }
        StatedSummary {
            result: st.result.bits(),
            reach: st.reach.params(),
            sections,
        }
    }
}

/// The items of the checked modules and, for each, the items that name it.
struct CallGraph {
    nodes: Vec<(ModuleId, usize)>,
    callers: Vec<Vec<usize>>,
}

/// `summary`, grown by what `old` already held: a summary only ever gains bits.
fn grow_summary(mut summary: StatedSummary, old: &StatedSummary) -> StatedSummary {
    summary.result = (
        summary.result.0 | old.result.0,
        summary.result.1 | old.result.1,
    );
    summary.reach |= old.reach;
    if summary.sections.len() == old.sections.len() {
        for (n, o) in summary.sections.iter_mut().zip(&old.sections) {
            n.1 |= o.1;
        }
    }
    summary
}

/// Queues each node of `nodes` that is not queued yet.
fn enqueue(nodes: impl Iterator<Item = usize>, queued: &mut [bool], work: &mut VecDeque<usize>) {
    for n in nodes {
        if !queued[n] {
            queued[n] = true;
            work.push_back(n);
        }
    }
}
