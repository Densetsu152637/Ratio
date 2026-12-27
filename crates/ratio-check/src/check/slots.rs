//! Delegation slots are callable harness signatures with untrusted results.

use std::rc::Rc;

use ratio_syntax::ast::{Ident, ItemKind};

use crate::builtins::Traits;
use crate::diag::Code;
use crate::tables::{ItemRef, Origin};
use crate::types::TypeId;

use super::{Checker, FnKind, FnSig, ItemSig};

impl Checker<'_> {
    pub(crate) fn slots(&mut self) {
        for origin in self.origins() {
            let Origin::Module(module) = origin else {
                continue;
            };
            for (index, item) in self.items(origin).iter().enumerate() {
                let ItemKind::Slot(slot) = &item.kind else {
                    continue;
                };
                if self.is_authored(module) {
                    self.invalid_slot(
                        origin,
                        &slot.name,
                        "only user or standard packages can declare slots",
                    );
                    continue;
                }
                let Some(protocol) = self
                    .scope_item(origin, &slot.protocol.name)
                    .and_then(Result::ok)
                else {
                    self.invalid_slot(origin, &slot.protocol, "unknown protocol");
                    continue;
                };
                let ItemKind::Protocol(decl) = &self.item(protocol).kind else {
                    self.invalid_slot(origin, &slot.protocol, "expected a protocol");
                    continue;
                };
                let params = self.param_sigs(protocol.origin, &[], &decl.params);
                let ret = self.lower_type(protocol.origin, &[], &decl.ret);
                let result = self.types.untrusted(ret);
                if result != TypeId::UNTRUSTED_STR || params.iter().any(|p| p.has_default) {
                    self.invalid_slot(
                        origin,
                        &slot.protocol,
                        "a slot needs a text result and parameters without defaults",
                    );
                    continue;
                }
                let Some(default) = self.slot_default(origin, &slot.default) else {
                    self.invalid_slot(origin, &slot.name, "unknown default harness");
                    continue;
                };
                let compatible =
                    matches!(self.item(default).kind, ItemKind::Harness(_))
                        && self.fn_sig(default).is_some_and(|sig| {
                            sig.ret == ret
                                && sig.params.len() == params.len()
                                && sig.params.iter().zip(&params).all(|(a, b)| {
                                    a.name == b.name && a.ty == b.ty && !a.has_default
                                })
                        });
                if !compatible {
                    self.invalid_slot(
                        origin,
                        &slot.name,
                        "the default harness does not implement the protocol",
                    );
                    continue;
                }
                let sig = FnSig {
                    type_params: Vec::new(),
                    by_name: params
                        .iter()
                        .enumerate()
                        .map(|(i, p)| (p.name.clone(), i))
                        .collect(),
                    params,
                    ret: result,
                    kind: FnKind::Harness,
                    traits: Traits::default(),
                };
                let ty = self
                    .types
                    .harness(sig.params.iter().map(|p| p.ty).collect(), result);
                self.set_sig(ItemRef { origin, index }, ItemSig::Fn(Rc::new(sig)));
                self.table(module).items[index] = Some(ty);
                self.table(module).slot_defaults.insert(index, default);
            }
        }
    }

    fn slot_default(&self, origin: Origin, path: &[Ident]) -> Option<ItemRef> {
        match path {
            [name] => self.scope_item(origin, &name.name)?.ok(),
            [module, member] => self
                .member_item(self.module_of(origin, &module.name)?, &member.name)?
                .ok(),
            _ => None,
        }
    }

    fn invalid_slot(&mut self, origin: Origin, ident: &Ident, message: &str) {
        self.report(origin, Code::Slot, ident.span, message.to_owned());
    }
}
