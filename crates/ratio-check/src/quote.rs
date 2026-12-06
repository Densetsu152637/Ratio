//! Where a `Quote` may not appear (`C0054`; chapter 03, `Quote`).
//!
//! A `Quote` is made only by checking a model's reply against the evidence it was shown, so no
//! place that keeps a value past the call that checked it, or reads it from outside, may hold
//! one: a package's `state`, an entry's parameters and result (`@turn` and `@task`). The call
//! sites that restore a value (`json.decode`, `cached`, `memo`, `once`) are checked at the call
//! (`call.rs`); a `run_harness` argument is refused at run time (`ratio::offerable`).

use ratio_names::ModuleId;
use ratio_syntax::ast::ItemKind;

use crate::check::Checker;
use crate::diag::Code;
use crate::tables::{ItemRef, Origin};
use crate::types::Ty;

impl Checker<'_> {
    /// `C0054` on the `state` declarations and the entries of every checked module.
    pub(crate) fn quote_rules(&mut self) {
        for m in 0..self.loaded.modules.len() {
            if !self.checked[m] {
                continue;
            }
            let module = ModuleId(m);
            let loaded = self.loaded;
            for (index, item) in loaded.modules[m].ast.items.iter().enumerate() {
                match &item.kind {
                    ItemKind::State(_) => {
                        let r = ItemRef {
                            origin: Origin::Module(module),
                            index,
                        };
                        let ty = self.state_type(r);
                        if ty != crate::types::TypeId::ERROR && self.types.holds_verified(ty) {
                            self.report(
                                Origin::Module(module),
                                Code::VerifiedUnminted,
                                item.span,
 "a package's `state` cannot hold a `Verified`: it is read back                                  from a store, which cannot check one"
                                    .to_owned(),
                            );
                        }
                        if ty != crate::types::TypeId::ERROR && self.types.holds_quote(ty) {
                            self.report(
                                Origin::Module(module),
                                Code::QuoteUnchecked,
                                item.span,
                                "a package's `state` cannot hold a `Quote`: it is read back from \
                                 a store, which cannot check one"
                                    .to_owned(),
                            );
                        }
                    }
                    ItemKind::Harness(decl) => {
                        let entry = item
                            .attrs
                            .iter()
                            .any(|a| matches!(a.name.name.as_str(), "turn" | "task"));
                        if !entry {
                            continue;
                        }
                        let Some(ty) = self
                            .tables
                            .get(m)
                            .and_then(|t| t.items.get(index).copied().flatten())
                        else {
                            continue;
                        };
                        let Ty::Harness(params, ret) = self.types.get(ty).clone() else {
                            continue;
                        };
                        let spans = decl.params.iter().map(|p| p.span);
                        let held: Vec<_> = params
                            .iter()
                            .copied()
                            .zip(spans)
                            .chain(std::iter::once((ret, decl.name.span)))
                            .collect();
                        for (t, span) in held {
                            if self.types.holds_verified(t) {
                                self.report(
                                    Origin::Module(module),
                                    Code::VerifiedUnminted,
                                    span,
                                    format!(
 "an entry's parameters and result cannot hold a                                          `Verified` (`{}`): they cross the session, which                                          cannot check one",
                                        decl.name.name
                                    ),
                                );
                            }
                            if self.types.holds_quote(t) {
                                self.report(
                                    Origin::Module(module),
                                    Code::QuoteUnchecked,
                                    span,
                                    format!(
                                        "an entry's parameters and result cannot hold a \
                                         `Quote` (`{}`): they cross the session, which cannot \
                                         check one",
                                        decl.name.name
                                    ),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    /// `C0057` on the `state` declarations and the entries of every checked module: nothing
    /// there can check that an evaluator made a `Computed`.
    pub(crate) fn computed_rules(&mut self) {
        for m in 0..self.loaded.modules.len() {
            if !self.checked[m] {
                continue;
            }
            let module = ModuleId(m);
            let loaded = self.loaded;
            for (index, item) in loaded.modules[m].ast.items.iter().enumerate() {
                let r = ItemRef {
                    origin: Origin::Module(module),
                    index,
                };
                match &item.kind {
                    ItemKind::State(_) => {
                        let ty = self.state_type(r);
                        if ty != crate::types::TypeId::ERROR && self.types.holds_computed(ty) {
                            self.report(
                                Origin::Module(module),
                                Code::ComputedUnminted,
                                item.span,
                                "a package's `state` cannot hold a `Computed`: it is read back from a store, which cannot check one"
                                    .to_owned(),
                            );
                        }
                    }
                    ItemKind::Harness(decl) => {
                        let entry = item
                            .attrs
                            .iter()
                            .any(|a| matches!(a.name.name.as_str(), "turn" | "task"));
                        let ty = self
                            .tables
                            .get(m)
                            .and_then(|t| t.items.get(index).copied().flatten());
                        let (true, Some(ty)) = (entry, ty) else {
                            continue;
                        };
                        let Ty::Harness(params, ret) = self.types.get(ty).clone() else {
                            continue;
                        };
                        let spans = decl.params.iter().map(|p| p.span);
                        let held: Vec<_> = params
                            .iter()
                            .copied()
                            .zip(spans)
                            .chain(std::iter::once((ret, decl.name.span)))
                            .collect();
                        for (t, span) in held {
                            if self.types.holds_computed(t) {
                                self.report(
                                    Origin::Module(module),
                                    Code::ComputedUnminted,
                                    span,
                                    format!(
                                        "an entry's parameters and result cannot hold a `Computed` (`{}`): they cross the session, which cannot check one",
                                        decl.name.name
                                    ),
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}
