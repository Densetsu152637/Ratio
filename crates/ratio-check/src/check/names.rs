//! Names in scope: items, modules, package state and members.

use ratio_names::{Binding, ModuleId, prelude};
use ratio_syntax::ast::ItemKind;

use crate::tables::{ItemRef, Origin};
use crate::types::TypeId;

use super::{Checker, ModRef};

impl Checker<'_> {
    /// What `name` is bound to at the top level of `origin`: an item reference, `Err(())` for
    /// a binding whose import failed (already reported), or `None` (not bound there; the
    /// prelude may still have it). Modules are not items: see [`Checker::module_of`].
    pub(crate) fn scope_item(&self, origin: Origin, name: &str) -> Option<Result<ItemRef, ()>> {
        match origin {
            Origin::Std(s) => self.std[s].scope.get(name).map(|&index| {
                Ok(ItemRef {
                    origin: Origin::Std(s),
                    index,
                })
            }),
            Origin::Module(m) => match self.module(m).scope.get(name)? {
                Binding::Item(index) => Some(Ok(ItemRef { origin, index })),
                Binding::Imported {
                    module: Some(other),
                    item: Some(index),
                    ..
                } if self.checked[other.0] => Some(Ok(ItemRef {
                    origin: Origin::Module(other),
                    index,
                })),
                Binding::Imported { .. } => Some(Err(())),
                Binding::Module { .. } => None,
            },
        }
    }

    /// The module `name` names in `origin`: an import's module, or a standard module.
    pub(crate) fn module_of(&self, origin: Origin, name: &str) -> Option<ModRef> {
        if let Origin::Module(m) = origin {
            match self.module(m).scope.get(name) {
                Some(Binding::Module { module, .. }) => {
                    return Some(match module {
                        Some(other) if self.checked[other.0] => ModRef::User(other),
                        _ => ModRef::Broken,
                    });
                }
                Some(_) => return None,
                None => {}
            }
        }
        #[cfg(feature = "r6-token-pilot")]
        if name == "r6_token" {
            return Some(self.std_module("r6_token"));
        }
        match prelude::lookup(name)? {
            prelude::PreludeName::Module(module) => Some(self.std_module(module)),
            prelude::PreludeName::Function(_) => None,
        }
    }

    /// The type of the `state` declaration `r`, lowered on first use.
    pub(crate) fn state_type(&mut self, r: ItemRef) -> TypeId {
        if let Some(t) = self.state_types.get(&r) {
            return *t;
        }
        let ItemKind::State(decl) = &self.item(r).kind else {
            return TypeId::ERROR;
        };
        let ty = self.lower_type(r.origin, &[], &decl.ty);
        self.state_types.insert(r, ty);
        ty
    }

    /// The declared `state` type of the package `module` belongs to (chapter 03, "Persistent
    /// state": a package declares at most one), if it declares one in a checked module.
    pub(crate) fn package_state(&mut self, module: ModuleId) -> Option<TypeId> {
        let found = self.package_state_item(module)?;
        Some(self.state_type(found))
    }

    /// The first `state` declaration of the package `module` belongs to, in module order.
    pub(crate) fn package_state_item(&self, module: ModuleId) -> Option<ItemRef> {
        let package = &self.module(module).package;
        self.loaded.modules.iter().enumerate().find_map(|(m, lm)| {
            if lm.package != *package || !self.checked[m] {
                return None;
            }
            let index = lm
                .ast
                .items
                .iter()
                .position(|i| matches!(i.kind, ItemKind::State(_)))?;
            Some(ItemRef {
                origin: Origin::Module(ModuleId(m)),
                index,
            })
        })
    }

    /// A standard module by name: its built-in source, or `Missing` without one.
    pub(crate) fn std_module(&self, name: &'static str) -> ModRef {
        match self.std.iter().position(|m| m.name == name) {
            Some(s) => ModRef::Std(s),
            None => ModRef::Missing(name),
        }
    }

    /// The member `name` of a module: `Ok` for a visible item, `Err` for a private one.
    pub(crate) fn member_item(
        &self,
        module: ModRef,
        name: &str,
    ) -> Option<Result<ItemRef, ItemRef>> {
        match module {
            ModRef::User(m) => match self.module(m).scope.get(name)? {
                Binding::Item(index) => {
                    let r = ItemRef {
                        origin: Origin::Module(m),
                        index,
                    };
                    Some(if self.item(r).public { Ok(r) } else { Err(r) })
                }
                _ => None,
            },
            ModRef::Std(s) => self.std[s].scope.get(name).map(|&index| {
                Ok(ItemRef {
                    origin: Origin::Std(s),
                    index,
                })
            }),
            ModRef::Missing(_) | ModRef::Broken => None,
        }
    }
}
