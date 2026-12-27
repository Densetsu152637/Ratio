//! Source-level dispatch and selector validation for locked structured generation.

use std::collections::HashSet;

use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, FieldInit, RecordLit};

use crate::body::Body;
use crate::check::{Checker, ModRef, item_name};
use crate::diag::Code;
use crate::tables::Origin;
use crate::types::TypeId;

use super::literal_text;
use super::sig::CallSite;

/// The lock interpretation of a selected record field.
#[derive(Clone, Copy)]
pub(super) enum RefineKind {
    Decision,
    Path,
    Identifier,
}

/// The model builtin reserved for compiler-generated refined calls.
pub(super) const HIDDEN_REFINEMENT: &str = "generate_refined";

// Match the private begin/commit wire limits without a dependency on the evaluator.
const MAX_SELECTED_FIELDS: usize = 32;
const MAX_LABEL_BYTES: usize = 128;

impl Checker<'_> {
    /// Select the hidden builtin only for a direct call of the resolved standard declaration.
    pub(super) fn dispatch_refinement(
        &mut self,
        b: &mut Body,
        site: &CallSite<'_>,
    ) -> Option<TypeId> {
        let r = site.r?;
        if !matches!(r.origin, Origin::Std(s) if self.std[s].name == "model")
            || item_name(&self.item(r).kind).is_none_or(|name| name.name != "generate_as")
        {
            return None;
        }
        let mut named = site
            .args
            .iter()
            .filter(|arg| arg.name.as_ref().is_some_and(|name| name.name == "refine"));
        let arg = named.next()?;
        if let Some(duplicate) = named.next() {
            return Some(self.refinement_error(
                b,
                duplicate.value.span,
                Code::Arguments,
                "the argument `refine` is given twice",
            ));
        }
        Some(self.call_refinement(b, site, &arg.value))
    }

    fn call_refinement(&mut self, b: &mut Body, site: &CallSite<'_>, arg: &Expr) -> TypeId {
        if site.type_args.len() != 1 {
            return self.refinement_error(
                b,
                site.span,
                Code::TypeArguments,
                "`model.generate_as` with `refine` requires one explicit type argument",
            );
        }
        let positional = site.args.iter().filter(|arg| arg.name.is_none()).count()
            + usize::from(site.receiver.is_some());
        if positional > 2 {
            return self.refinement_error(
                b,
                site.span,
                Code::Arguments,
                "`model.generate_as` takes only `p` and `opts` positionally; name `refine`",
            );
        }
        let fields = match self.refinement_fields(b, arg) {
            Ok(fields) => fields,
            Err((span, message)) => {
                return self.refinement_error(b, span, Code::Arguments, message);
            }
        };
        let Some((r, sig)) = self
            .member_item(self.std_module("model"), HIDDEN_REFINEMENT)
            .and_then(Result::ok)
            .and_then(|r| self.fn_sig(r).map(|sig| (r, sig)))
        else {
            return self.refinement_error(
                b,
                site.span,
                Code::NoSignature,
                "the checker has no signature for refined structured generation",
            );
        };
        let site = CallSite {
            r: Some(r),
            sig: &sig,
            ..*site
        };
        self.call_sig_with_refinement(b, &site, Some(&fields))
    }

    fn refinement_fields(
        &self,
        b: &Body,
        arg: &Expr,
    ) -> Result<Vec<(String, RefineKind)>, (Span, &'static str)> {
        let ExprKind::Record(record) = &arg.kind else {
            return Err((
                arg.span,
                "`refine` requires a literal record of field selectors",
            ));
        };
        if record.fields.is_empty() {
            return Err((arg.span, "`refine` must select at least one field"));
        }
        if record.fields.len() > MAX_SELECTED_FIELDS {
            return Err((arg.span, "`refine` can select at most 32 fields"));
        }
        let mut names = HashSet::new();
        let mut targets = HashSet::new();
        let mut selected = Vec::with_capacity(record.fields.len());
        for entry in &record.fields {
            let FieldInit::Field { name, value } = entry else {
                return Err((arg.span, "`refine` requires explicit named field selectors"));
            };
            if !wire_label(&name.name) {
                return Err((
                    name.span,
                    "a refinement field must be an ASCII identifier of at most 128 bytes",
                ));
            }
            if !names.insert(name.name.as_str()) {
                return Err((name.span, "a field can only appear once in `refine`"));
            }
            let (kind, target) = self.refinement_selector(b, value).ok_or((
                value.span,
                "use a literal `RefineTarget.Decision`, `RefineTarget.Path`, or \
                 `RefineTarget.Identifier` with a literal `KeyTarget.Key` and a nonempty string name",
            ))?;
            if !targets.insert(target) {
                return Err((value.span, "a key target can only appear once in `refine`"));
            }
            selected.push((name.name.clone(), kind));
        }
        Ok(selected)
    }

    fn refinement_selector(&self, b: &Body, expr: &Expr) -> Option<(RefineKind, String)> {
        let (variant, payload) = self.literal_prelude_variant(b, expr, "RefineTarget")?;
        let kind = match variant {
            "Decision" => RefineKind::Decision,
            "Path" => RefineKind::Path,
            "Identifier" => RefineKind::Identifier,
            _ => return None,
        };
        let target = only_field(payload, "target")?;
        let ("Key", payload) = self.literal_prelude_variant(b, target, "KeyTarget")? else {
            return None;
        };
        let key = literal_text(only_field(payload, "name")?)?;
        (!key.is_empty()).then_some((kind, key))
    }

    fn literal_prelude_variant<'e>(
        &self,
        b: &Body,
        expr: &'e Expr,
        enum_name: &str,
    ) -> Option<(&'e str, &'e RecordLit)> {
        let ExprKind::Variant { path, fields } = &expr.kind else {
            return None;
        };
        let [qualifier, variant] = path.as_slice() else {
            return None;
        };
        let prelude = self.member_item(ModRef::Std(0), enum_name)?.ok()?;
        if qualifier.name != enum_name
            || b.local(enum_name).is_some()
            || self
                .scope_item(b.origin(), enum_name)
                .is_some_and(|binding| binding != Ok(prelude))
        {
            return None;
        }
        Some((&variant.name, fields))
    }

    fn refinement_error(&mut self, b: &Body, span: Span, code: Code, message: &str) -> TypeId {
        self.report(b.origin(), code, span, message.to_owned());
        TypeId::ERROR
    }
}

pub(super) fn wire_label(label: &str) -> bool {
    let mut bytes = label.bytes();
    label.len() <= MAX_LABEL_BYTES
        && bytes
            .next()
            .is_some_and(|byte| byte.is_ascii_alphabetic() || byte == b'_')
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn only_field<'e>(payload: &'e RecordLit, field: &str) -> Option<&'e Expr> {
    match payload.fields.as_slice() {
        [FieldInit::Field { name, value }] if name.name == field => Some(value),
        _ => None,
    }
}
