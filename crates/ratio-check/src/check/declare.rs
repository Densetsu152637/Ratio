//! Passes 1 to 3: enums, type parameters and signatures.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ratio_syntax::ast::{self, Ident, ItemKind};

use crate::builtins::{self, Traits};
use crate::diag::Code;
use crate::tables::{ItemRef, Origin};
use crate::types::{Bound, EnumDef, ParamId, TypeId, VariantDef};

use super::{Checker, FnKind, FnSig, ItemSig, Lazy, ParamSig, declared_name};

impl Checker<'_> {
    pub(crate) fn declare_enums(&mut self) {
        for origin in self.origins() {
            for (index, item) in self.items(origin).iter().enumerate() {
                let ItemKind::Enum(decl) = &item.kind else {
                    continue;
                };
                if let (Origin::Module(_), Some(first)) = (origin, decl.params.first()) {
                    self.report(
                        origin,
                        Code::GenericEnum,
                        first.span,
                        format!(
                            "the enum `{}` cannot take type parameters: only functions and type \
                             aliases are generic",
                            decl.name.name
                        ),
                    );
                }
                let params = self.declare_params(origin, &decl.params, false);
                let mut variants: Vec<VariantDef> = Vec::new();
                let mut seen: HashSet<&str> = HashSet::new();
                for v in &decl.variants {
                    if !seen.insert(&v.name.name) {
                        self.report(
                            origin,
                            Code::Duplicate,
                            v.name.span,
                            format!("the variant `{}` is declared twice", v.name.name),
                        );
                        continue;
                    }
                    variants.push(VariantDef {
                        name: declared_name(origin, &v.name.name).to_owned(),
                        payload: None,
                        has_payload: v.fields.is_some(),
                    });
                }
                let id = self.types.add_enum(EnumDef::new(
                    decl.name.name.clone(),
                    params.iter().map(|(_, p)| *p).collect(),
                    variants,
                ));
                let r = ItemRef { origin, index };
                debug_assert_eq!(self.enum_items.len(), id.0 as usize);
                self.enum_items.push(r);
                self.set_sig(r, ItemSig::Enum(id));
                // `ContextMode`'s `none` (chapter 04), `Structured`'s (slice D) and `Literals`' are a
                // keyword, so their source cannot declare it; the prelude adds it here.
                if origin == Origin::Std(0)
                    && matches!(
                        decl.name.name.as_str(),
                        "ContextMode" | "Structured" | "Literals"
                    )
                {
                    self.types.enum_def_mut(id).add_unit_variant("none");
                }
                let ty = {
                    let args = params.iter().map(|(_, p)| self.types.param(*p)).collect();
                    self.types.enum_type(id, args)
                };
                if let Origin::Module(m) = origin {
                    self.tables[m.0].items[index] = Some(ty);
                }
            }
        }
        for origin in self.origins() {
            for (index, item) in self.items(origin).iter().enumerate() {
                match &item.kind {
                    ItemKind::Type(decl) => {
                        let params = self.declare_params(origin, &decl.params, false);
                        let params = params.into_iter().map(|(_, p)| p).collect();
                        self.set_sig(
                            ItemRef { origin, index },
                            ItemSig::Alias {
                                params,
                                body: Lazy::Todo,
                            },
                        );
                    }
                    ItemKind::Const(_) => {
                        self.set_sig(ItemRef { origin, index }, ItemSig::Const(Lazy::Todo));
                    }
                    _ => {}
                }
            }
        }
    }

    /// Type parameters, each a fresh [`ParamId`]; a repeated name is reported.
    pub(crate) fn declare_params(
        &mut self,
        origin: Origin,
        params: &[Ident],
        builtin: bool,
    ) -> Vec<(String, ParamId)> {
        let mut out: Vec<(String, ParamId)> = Vec::new();
        let mut seen: HashSet<&str> = HashSet::new();
        for p in params {
            if !seen.insert(&p.name) {
                self.report(
                    origin,
                    Code::Duplicate,
                    p.span,
                    format!("the type parameter `{}` is declared twice", p.name),
                );
                continue;
            }
            let bound = if builtin {
                builtins::bound(&p.name)
            } else {
                Bound::None
            };
            out.push((p.name.clone(), self.types.add_param(&p.name, bound)));
        }
        out
    }

    pub(crate) fn lower_payloads(&mut self) {
        for origin in self.origins() {
            for (index, item) in self.items(origin).iter().enumerate() {
                let ItemKind::Enum(decl) = &item.kind else {
                    continue;
                };
                let ItemSig::Enum(id) = *self.sig(ItemRef { origin, index }) else {
                    continue;
                };
                let params: Vec<(String, ParamId)> = decl
                    .params
                    .iter()
                    .map(|p| p.name.clone())
                    .zip(self.types.enum_def(id).params.iter().copied())
                    .collect();
                for v in &decl.variants {
                    let Some(fields) = &v.fields else {
                        continue;
                    };
                    let payload = self.lower_record(origin, &params, fields, v.span);
                    let def = self.types.enum_def_mut(id);
                    let name = declared_name(origin, &v.name.name);
                    if let Some(slot) = def.variants.iter_mut().find(|w| w.name == name) {
                        slot.payload.get_or_insert(payload);
                    }
                }
            }
        }
    }

    pub(crate) fn signatures(&mut self) {
        for origin in self.origins() {
            let builtin = matches!(origin, Origin::Std(_));
            for (index, item) in self.items(origin).iter().enumerate() {
                let r = ItemRef { origin, index };
                let mut sig = match &item.kind {
                    ItemKind::Fn(decl) => {
                        let tparams = self.declare_params(origin, &decl.type_params, builtin);
                        let params = self.param_sigs(origin, &tparams, &decl.params);
                        let ret = match &decl.ret {
                            Some(t) => self.lower_type(origin, &tparams, t),
                            None => TypeId::UNIT,
                        };
                        let traits = if builtin {
                            Traits::of(&item.attrs, &mut self.internal)
                        } else {
                            Traits::default()
                        };
                        let kind = if builtin {
                            FnKind::Builtin {
                                pure: item.attrs.iter().any(|a| a.name.name == "pure"),
                            }
                        } else {
                            FnKind::Fn
                        };
                        FnSig {
                            type_params: tparams.into_iter().map(|(_, p)| p).collect(),
                            params,
                            ret,
                            kind,
                            by_name: HashMap::new(),
                            traits,
                        }
                    }
                    ItemKind::Harness(decl) => {
                        let params = self.param_sigs(origin, &[], &decl.params);
                        let ret = if let Some(t) = &decl.ret {
                            self.lower_type(origin, &[], t)
                        } else {
                            self.report(
                                origin,
                                Code::HarnessReturn,
                                decl.name.span,
                                format!(
                                    "the harness `{}` needs a return type: a harness \
                                     signature is a contract",
                                    decl.name.name
                                ),
                            );
                            TypeId::ERROR
                        };
                        FnSig {
                            type_params: Vec::new(),
                            params,
                            ret,
                            kind: FnKind::Harness,
                            by_name: HashMap::new(),
                            traits: Traits::default(),
                        }
                    }
                    ItemKind::Prompt(decl) => {
                        let params = self.param_sigs(origin, &[], &decl.params);
                        self.prompt_types.insert(r, Lazy::Todo);
                        FnSig {
                            type_params: Vec::new(),
                            params,
                            ret: TypeId::PROMPT,
                            kind: FnKind::Prompt,
                            by_name: HashMap::new(),
                            traits: Traits::default(),
                        }
                    }
                    _ => continue,
                };
                if let Origin::Module(m) = origin {
                    let params = sig.params.iter().map(|p| p.ty).collect();
                    let ty = if sig.kind == FnKind::Harness {
                        self.types.harness(params, sig.ret)
                    } else {
                        self.types.function(params, sig.ret)
                    };
                    self.tables[m.0].items[index] = Some(ty);
                }
                if builtin {
                    for p in &mut sig.params {
                        p.name = builtins::builtin_name(&p.name).to_owned();
                    }
                }
                sig.by_name = sig
                    .params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (p.name.clone(), i))
                    .collect();
                self.set_sig(r, ItemSig::Fn(Rc::new(sig)));
            }
        }
    }

    fn param_sigs(
        &mut self,
        origin: Origin,
        tparams: &[(String, ParamId)],
        params: &[ast::Param],
    ) -> Vec<ParamSig> {
        let mut out: Vec<ParamSig> = Vec::with_capacity(params.len());
        let mut seen: HashSet<&str> = HashSet::new();
        for p in params {
            let ty = self.lower_type(origin, tparams, &p.ty);
            if !seen.insert(&p.name.name) {
                self.report(
                    origin,
                    Code::Duplicate,
                    p.name.span,
                    format!("the parameter `{}` is declared twice", p.name.name),
                );
            }
            out.push(ParamSig {
                name: p.name.name.clone(),
                ty,
                has_default: p.default.is_some(),
            });
        }
        out
    }
}
