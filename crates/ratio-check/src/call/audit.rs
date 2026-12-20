//! Audited calls, bounds and overrides, and the test operator.

use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, RecordLit};

use crate::body::Body;
use crate::builtins::TrustKind;
use crate::check::Checker;
use crate::diag::Code;
use crate::tables::{ArgSource, Res};
use crate::types::{Bound, Erase, ParamId, Ty, TypeId};

use super::literal_text;
use super::sig::CallSite;

impl Checker<'_> {
    /// A call of `trust`, `as_task` or `declassify`: the type it converts to, which must be
    /// monomorphic (`C0036`), recorded as a trust site. `trust`'s `T`, unless given, is the
    /// argument's type with its trust labels removed (`Untrusted<Verdict>` gives `Verdict`),
    /// never what generic inference would bind (the argument's own, untrusted, type).
    pub(super) fn audited(
        &mut self,
        b: &Body,
        site: &CallSite<'_>,
        kind: TrustKind,
        targs: &mut [TypeId],
        slots: &[Option<ArgSource>],
    ) -> TypeId {
        let (span, args) = (site.span, site.args);
        let explicit = !site.type_args.is_empty();
        let to = match kind {
            TrustKind::Trust => {
                let t = targs.first().copied().unwrap_or(TypeId::ERROR);
                let t = if explicit {
                    t
                } else {
                    self.types.erase(t, Erase::Trust)
                };
                if let Some(slot) = targs.first_mut() {
                    *slot = t;
                }
                t
            }
            TrustKind::Declassify => targs.first().copied().unwrap_or(TypeId::ERROR),
            TrustKind::AsTask => TypeId::BRIEF,
        };
        let reason = match slots.get(1) {
            Some(Some(ArgSource::Arg(k))) => literal_text(&args[*k].value),
            _ => None,
        };
        self.records
            .trust_sites
            .push((b.module, span, kind, to, reason));
        if self.types.has_params(to) || self.types.has_vars(to) {
            let shown = self.types.display(to);
            self.report(
                b.origin(),
                Code::NotMonomorphic,
                span,
                format!(
                    "`{}` converts only at a monomorphic type, and `{shown}` is or holds a type \
                     parameter: a generic helper cannot become a general-purpose launderer",
                    kind.name()
                ),
            );
            return TypeId::ERROR;
        }
        to
    }

    /// Checks an explicit type argument against its parameter's bound.
    /// Whether `t` is chapter 06's `Countable`: text (trusted or not), a prompt, or a
    /// conversation. A secret is none of them.
    pub(super) fn countable(&mut self, t: TypeId) -> bool {
        matches!(
            self.types.get(t),
            Ty::Error | Ty::Never | Ty::Handle(crate::types::Handle::Conversation)
        ) || self.types.subtype(&mut self.memo, t, TypeId::UNTRUSTED_STR)
            || self.types.subtype(&mut self.memo, t, TypeId::PROMPT)
    }

    pub(super) fn explicit_bound(
        &mut self,
        b: &Body,
        p: ParamId,
        t: TypeId,
        callee: &str,
        span: Span,
    ) -> TypeId {
        let ok = match self.types.param_def(p).bound {
            Bound::None => true,
            Bound::Text => matches!(self.types.get(t), Ty::Str | Ty::UntrustedStr | Ty::Error),
            Bound::Num => matches!(
                self.types.get(t),
                Ty::Int | Ty::Float | Ty::Duration | Ty::Money | Ty::Error
            ),
            Bound::Countable => self.countable(t),
            Bound::Prompt => matches!(
                self.types.get(t),
                Ty::Prompt | Ty::TrustedPrompt | Ty::Error
            ),
            Bound::Operands => self.operands_misfit(t).is_none(),
        };
        if ok {
            return t;
        }
        let pname = self.types.param_def(p).name.clone();
        let shown = self.types.display(t);
        self.report(
            b.origin(),
            Code::TypeArguments,
            span,
            format!("`{shown}` does not fit `{callee}`'s type parameter `{pname}`"),
        );
        TypeId::ERROR
    }

    pub(crate) fn with_override(
        &mut self,
        b: &mut Body,
        call: &Expr,
        config: &RecordLit,
        expected: Option<TypeId>,
    ) -> TypeId {
        let t = self.expr(b, call, expected);
        let harness = match &call.kind {
            ExprKind::Call { callee, .. } => self
                .table_of(b.module)
                .type_at(callee.span)
                .map(|c| self.types.resolve(c))
                .is_some_and(|c| matches!(self.types.get(c), Ty::Harness(..) | Ty::Error)),
            _ => false,
        };
        if !harness {
            self.report(
                b.origin(),
                Code::OverrideNotHarness,
                config.span,
                "`with { … }` overrides apply only to a call of a harness".to_owned(),
            );
        }
        let want = self.known_type("HarnessConfig");
        let got = self.record_lit(b, config, Some(want), Code::RecordFields);
        self.mismatch(b, config.span, got, want);
        self.config_rules(b, config, false);
        t
    }

    /// `x is Variant`.
    pub(crate) fn is_test(&mut self, b: &mut Body, left: TypeId, rhs: &Expr) {
        let origin = b.origin();
        let left = self.types.resolve(left);
        if left == TypeId::ERROR {
            return;
        }
        let Some(enum_id) = self.types.as_enum(left) else {
            let shown = self.types.display(left);
            self.report(
                origin,
                Code::Operator,
                rhs.span,
                format!("`is` tests the variant of an enum value, not of `{shown}`"),
            );
            return;
        };
        let (named_enum, name) = match &rhs.kind {
            ExprKind::Name(id) => (Some(enum_id), id),
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => (self.type_path(b, object), name),
            _ => {
                self.report(
                    origin,
                    Code::UnknownVariant,
                    rhs.span,
                    "`is` takes a variant name".to_owned(),
                );
                return;
            }
        };
        let def = self.types.enum_def(enum_id);
        match def.variant(&name.name) {
            Some(index) if named_enum == Some(enum_id) => {
                self.res(b, rhs.span, Res::Variant(enum_id, index));
            }
            _ => {
                let shown = def.name.clone();
                self.report(
                    origin,
                    Code::UnknownVariant,
                    rhs.span,
                    format!("`{shown}` has no variant `{}` here", name.name),
                );
            }
        }
    }
}
