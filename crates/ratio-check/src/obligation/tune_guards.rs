//! Refusals for tune-dependent authority and control paths.

use std::collections::{HashMap, HashSet};

use ratio_names::ModuleId;
use ratio_syntax::ast::ItemKind;

use crate::analysis::Results;
use crate::check::{Checker, item_name};
use crate::{Code, ItemRef, Origin, Res};

impl Checker<'_> {
    pub(super) fn tune_dependencies(&self, modules: &[ModuleId]) -> HashSet<ItemRef> {
        let mut tuned = HashSet::new();
        for &module in modules {
            for (index, item) in self.module(module).ast.items.iter().enumerate() {
                if matches!(&item.kind, ItemKind::Const(decl)
                    if decl.tune.as_ref().is_some_and(|tune| tune.evolvable))
                {
                    tuned.insert(ItemRef {
                        origin: Origin::Module(module),
                        index,
                    });
                }
            }
        }
        if tuned.is_empty() {
            return tuned;
        }
        let mut reverse: HashMap<_, Vec<_>> = HashMap::new();
        for ((module, index), refs) in self.package_refs(modules) {
            let reader = ItemRef {
                origin: Origin::Module(module),
                index,
            };
            for (target, index) in refs {
                reverse
                    .entry(ItemRef {
                        origin: Origin::Module(target),
                        index,
                    })
                    .or_default()
                    .push(reader);
            }
        }
        let mut pending: Vec<_> = tuned.iter().copied().collect();
        while let Some(item) = pending.pop() {
            if let Some(readers) = reverse.get(&item) {
                pending.extend(
                    readers
                        .iter()
                        .copied()
                        .filter(|reader| tuned.insert(*reader)),
                );
            }
        }
        tuned
    }

    pub(super) fn check_tune_guards(
        &mut self,
        results: &Results,
        modules: &[ModuleId],
        deps: &HashSet<ItemRef>,
    ) {
        for &module in modules {
            let origin = Origin::Module(module);
            let deciders = self.deciders(module);
            let refusals = self.refusal_references(module);
            for (index, item) in self.module(module).ast.items.iter().enumerate() {
                if !deps.contains(&ItemRef { origin, index }) {
                    continue;
                }
                let audited = results
                    .summaries
                    .get(&(module, index))
                    .is_some_and(|summary| !summary.trust_sites.is_empty());
                let refusal = refusals
                    .iter()
                    .any(|at| item.span.start <= *at && *at < item.span.end);
                if audited || refusal || super::decl::has_attr(item, "invariant") {
                    self.report(
                        origin,
                        Code::Tune,
                        item.span,
                        "an evolvable tune reaches a protected trust, invariant or refusal path"
                            .to_owned(),
                    );
                }
                let guard = self.guard_lint(results, module, item, &[], &deciders, deps);
                for span in guard.tune_failures {
                    self.report(
                        origin,
                        Code::Tune,
                        span,
                        "an evolvable tune reaches a deciding guard, loop bound or configuration"
                            .to_owned(),
                    );
                }
            }
        }
    }

    fn refusal_references(&self, module: ModuleId) -> Vec<usize> {
        self.table_of(module)
            .res
            .iter()
            .filter_map(|(key, res)| {
                let Res::Item(
                    item @ ItemRef {
                        origin: Origin::Std(std),
                        ..
                    },
                ) = res
                else {
                    return None;
                };
                let refuses = self.std[*std].name == "tools"
                    && item_name(&self.item(*item).kind).is_some_and(|name| name.name == "refuse");
                refuses.then_some(key.start)
            })
            .collect()
    }
}
