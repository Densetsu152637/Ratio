//! The program's enum and type tables: interning the checker's types into the IR's.

use super::items::meta_text;
use super::{Lowerer, Res_, internal};
use crate::ir::{EnumDef, FieldType, Type, VariantDef};
use ratio_check::{EnumId, ItemRef, Origin, Ty, TypeId};
use ratio_syntax::Span;

impl Lowerer<'_> {
    pub(super) fn enum_index(&mut self, id: EnumId) -> Res_<u32> {
        if let Some(&i) = self.enums.get(&id) {
            return Ok(i);
        }
        let def = self.checked.types.enum_def(id).clone();
        let origin = match self.checked.enum_items.get(id.0 as usize) {
            Some(ItemRef {
                origin: Origin::Std(s),
                ..
            }) => self
                .checked
                .std_names()
                .get(*s)
                .copied()
                .unwrap_or("std")
                .to_owned(),
            Some(ItemRef {
                origin: Origin::Module(m),
                ..
            }) => match self.loaded.module(*m) {
                Some(m) => format!("{} {}", m.package, m.path),
                None => return internal("an enum of an unknown module"),
            },
            None => return internal("an enum with no declaration"),
        };
        let index = u32::try_from(self.prog.enums.len()).unwrap_or(u32::MAX);
        self.enums.insert(id, index);
        self.prog.enums.push(EnumDef {
            origin,
            name: def.name.clone(),
            params: def
                .params
                .iter()
                .map(|p| self.checked.types.param_def(*p).name.clone())
                .collect(),
            variants: def
                .variants
                .iter()
                .map(|v| VariantDef {
                    name: v.name.clone(),
                    payload: None,
                })
                .collect(),
        });
        for (vi, v) in def.variants.iter().enumerate() {
            if let Some(p) = v.payload {
                let t = self.type_index(p)?;
                self.prog.enums[index as usize].variants[vi].payload = Some(t);
            }
        }
        Ok(index)
    }

    pub(super) fn intern_type(&mut self, t: Type) -> u32 {
        if let Some(&i) = self.type_dedup.get(&t) {
            return i;
        }
        let i = u32::try_from(self.prog.types.len()).unwrap_or(u32::MAX);
        self.prog.types.push(t.clone());
        self.type_dedup.insert(t, i);
        i
    }

    pub(super) fn type_index(&mut self, id: TypeId) -> Res_<u32> {
        if let Some(&i) = self.type_ids.get(&id) {
            return Ok(i);
        }
        self.enter()?;
        let ty = self.checked.types.get(id).clone();
        let t = match ty {
            Ty::Error | Ty::Var(_) => Type::Error,
            Ty::Never => Type::Never,
            Ty::Unit => Type::Unit,
            Ty::Bool => Type::Bool,
            Ty::Int => Type::Int,
            Ty::Float => Type::Float,
            Ty::Duration => Type::Duration,
            Ty::Money => Type::Money,
            Ty::Str => Type::Str,
            Ty::UserText => Type::UserText,
            Ty::Brief => Type::Brief,
            Ty::UntrustedStr => Type::UntrustedStr,
            Ty::Json => Type::Json,
            Ty::Image => Type::Image,
            Ty::Quote => Type::Quote,
            Ty::Verified => Type::Verified,
            Ty::Prompt => Type::Prompt,
            Ty::TrustedPrompt => Type::TrustedPrompt,
            Ty::Transcript => Type::Transcript,
            Ty::Range => Type::Range,
            Ty::ToolName => Type::ToolName,
            Ty::ToolSet => Type::ToolSet,
            Ty::Handle(h) => Type::Handle(h.name().to_owned()),
            Ty::Task(t) => Type::Task(self.type_index(t)?),
            Ty::Computed(t) => Type::Computed(self.type_index(t)?),
            Ty::Option(t) => Type::Option(self.type_index(t)?),
            Ty::List(t) => Type::List(self.type_index(t)?),
            Ty::Map(k, v) => Type::Map(self.type_index(k)?, self.type_index(v)?),
            Ty::Tuple(ts) => Type::Tuple(self.type_list(&ts)?),
            Ty::Record(fields) => self.record_type(id, &fields)?,
            Ty::Enum(e, args) => Type::Enum(self.enum_index(e)?, self.type_list(&args)?),
            Ty::Untrusted(t) => Type::Untrusted(self.type_index(t)?),
            Ty::Secret(t) => Type::Secret(self.type_index(t)?),
            Ty::Fn(ps, r) => Type::Fn(self.type_list(&ps)?, self.type_index(r)?),
            Ty::Harness(ps, r) => Type::Harness(self.type_list(&ps)?, self.type_index(r)?),
            Ty::Param(p) => Type::Param(self.checked.types.param_def(p).name.clone()),
        };
        self.leave();
        let i = self.intern_type(t);
        self.type_ids.insert(id, i);
        Ok(i)
    }

    /// The record type `id` with the given fields, each with its schema refinements.
    fn record_type(&mut self, id: TypeId, fields: &[ratio_check::Field]) -> Res_<Type> {
        let metas = self.checked.types.field_meta(id).map(<[_]>::to_vec);
        fields
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let meta = metas
                    .as_ref()
                    .and_then(|m| m.get(i))
                    .map(meta_text)
                    .unwrap_or_default();
                Ok(FieldType {
                    name: f.name.to_string(),
                    ty: self.type_index(f.ty)?,
                    optional: f.optional,
                    meta,
                })
            })
            .collect::<Res_<Vec<_>>>()
            .map(Type::Record)
    }

    pub(super) fn type_list(&mut self, ts: &[TypeId]) -> Res_<Vec<u32>> {
        ts.iter().map(|t| self.type_index(*t)).collect()
    }

    pub(super) fn type_at(&self, span: Span) -> Option<TypeId> {
        self.table().type_at(span)
    }
}
