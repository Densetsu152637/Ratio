//! The checks of the built-in call forms: verified, computed, formal and quote calls.

use ratio_syntax::Span;

use crate::body::Body;
use crate::check::Checker;
use crate::diag::Code;
use crate::tables::ArgSource;
use crate::types::{Ty, TypeId};

use super::sig::CallSite;

impl Checker<'_> {
    /// `C0056`: a `Verified` in the type argument of a built-in that keeps a value past the call
    /// that made it (chapter 03, `Verified`).
    pub(super) fn verified_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        span: Span,
    ) {
        let param = match (module, fname) {
            ("control", "cached" | "once") => "T",
            ("control", "memo") => "R",
            _ => return,
        };
        let Some((_, t)) = named.iter().find(|(n, _)| n == param) else {
            return;
        };
        let t = self.types.resolve(*t);
        if t != TypeId::ERROR && self.types.has_params(t) {
            // A generic body: refused where the call site that instantiates it is known
            // (`quote_instances`).
            self.records
                .quote_params
                .push((b.module, span, crate::analysis::VERIFIED_UNCHECKED));
        }
        if t != TypeId::ERROR && !self.types.has_vars(t) && self.types.holds_verified(t) {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::VerifiedUnminted,
                span,
                format!(
 "`{module}.{fname}` cannot take `{shown}`, which holds a `Verified`: a kept                      value may be restored from a tape or a store, which cannot check one"
                ),
            );
        }
    }

    /// `C0057`: a `Computed` in the type argument of a built-in that restores a value from
    /// outside the program (`json.decode`, a model reply's type) or keeps one past the call
    /// that made it (`cached`, `memo`, `once`): nothing there can check that an evaluator made it
    /// (chapter 03, `Computed`).
    pub(super) fn computed_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        span: Span,
    ) {
        let (param, why) = match (module, fname) {
            ("json", "decode") => (
                "T",
                "a `Computed` is made only by an evaluator, never decoded from JSON",
            ),
            (
                "model",
                "generate_as" | "chat_as" | "generate_rated" | "generate_watched" | "cascade"
                | "extract",
            ) => (
                "T",
                "a `Computed` is made only by an evaluator, never written by a model",
            ),
            ("think", "steps") => (
                "A",
                "a `Computed` is made only by an evaluator, never written by a model",
            ),
            ("control", "cached" | "once") => (
                "T",
                "a cached value may be restored from a tape or a store, which cannot check a `Computed`",
            ),
            ("control", "memo") => (
                "R",
                "a memoised value may be restored from a tape, which cannot check a `Computed`",
            ),
            _ => return,
        };
        let Some((_, t)) = named.iter().find(|(n, _)| n == param) else {
            return;
        };
        let t = self.types.resolve(*t);
        if t != TypeId::ERROR && self.types.has_params(t) {
            // A generic body: refused where the call site that instantiates it is known
            // (`quote_instances`).
            self.records
                .quote_params
                .push((b.module, span, crate::analysis::COMPUTED_UNCHECKED));
        }
        if t != TypeId::ERROR && !self.types.has_vars(t) && self.types.holds_computed(t) {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::ComputedUnminted,
                span,
                format!(
                    "`{module}.{fname}` cannot take `{shown}`, which holds a `Computed`: {why}"
                ),
            );
        }
    }

    /// Applies the bound `Operands` to a call's inferred type: a type that is none is reported
    /// (`C0015`) and the parameter closes to the error type.
    pub(super) fn close_operands(
        &mut self,
        b: &Body,
        resolved: TypeId,
        var: crate::types::VarId,
        callee: &str,
        pname: &str,
        span: Span,
    ) {
        if let Some(why) = self.operands_misfit(resolved) {
            self.report(
                b.origin(),
                Code::TypeArguments,
                span,
                format!("`{callee}`'s `{pname}` must be {why}"),
            );
            self.types.bind_var(var, TypeId::ERROR);
        }
    }

    /// Why `t` is no `Operands` record (chapter 06, `formal`), or `None` when it fits: a record
    /// of at most 64 fields, each an `Int`, `Float`, `Bool`, `Quote`, a `Computed` of an `Int`,
    /// `Float` or `Bool`, a list of one of these, or text (which only a regex takes).
    pub(super) fn operands_misfit(&mut self, t: TypeId) -> Option<String> {
        let shown = self.types.display(t);
        match self.types.get(t).clone() {
            Ty::Error | Ty::Never => None,
            Ty::Record(fields) => {
                if fields.len() > 64 {
                    return Some(format!(
                        "a record of at most 64 fields, not `{shown}` ({} fields)",
                        fields.len()
                    ));
                }
                for f in &fields {
                    let ok = !f.optional && self.operand_field_fits(f.ty);
                    if !ok {
                        let fshown = self.types.display(f.ty);
                        return Some(format!(
                            "a record of numbers, booleans, `Quote`s, `Computed` numbers and \
                             booleans, or lists of them (text for a regex), but its field `{}` \
                             is `{fshown}`",
                            f.name
                        ));
                    }
                }
                None
            }
            _ => Some(format!(
                "a record of numbers, booleans, `Quote`s, `Computed` numbers and booleans, or \
                 lists of them, not `{shown}`"
            )),
        }
    }

    fn operand_field_fits(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::List(a) => self.operand_scalar_fits(*a),
            _ => self.operand_scalar_fits(t) || self.is_operand_text(t),
        }
    }

    fn operand_scalar_fits(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Quote | Ty::Error => true,
            Ty::Computed(a) => matches!(self.types.get(*a), Ty::Int | Ty::Float | Ty::Bool),
            _ => false,
        }
    }

    /// A text operand: only a `regex`'s subject.
    fn is_operand_text(&self, t: TypeId) -> bool {
        matches!(self.types.get(t), Ty::Str | Ty::UntrustedStr)
    }

    /// Whether a `Computed<T>` may hold a `T`: what an evaluator produces (`Int`, `Float`,
    /// `Bool`, `Sat`, `[Span]`); a type parameter or an unsolved variable is left to its
    /// instantiation.
    pub(crate) fn computed_result_fits(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::Int | Ty::Float | Ty::Bool | Ty::Error | Ty::Param(_) | Ty::Var(_) => true,
            Ty::Enum(id, _) => {
                self.types.enum_def(*id).name == "Sat" && self.prelude_enum("Sat") == Some(*id)
            }
            Ty::List(a) => match self.types.get(*a) {
                Ty::Record(fields) => {
                    fields.len() == 2
                        && fields.iter().all(|f| !f.optional && f.ty == TypeId::INT)
                        && fields[0].name.as_ref() == "end"
                        && fields[1].name.as_ref() == "start"
                }
                Ty::Param(_) | Ty::Var(_) | Ty::Error => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// `C0015`: what `think.formalise` and `formal.eval` can check when `kind` is written as a
    /// variant: the result type `T` the kind produces, and the operands it takes (chapter 06,
    /// `formal`).
    pub(super) fn formal_call_rules(
        &mut self,
        b: &Body,
        site: &CallSite<'_>,
        (module, fname): (&str, &str),
        named: &[(String, TypeId)],
        slots: &[Option<ArgSource>],
    ) {
        let (span, args) = (site.span, site.args);
        let index = match (module, fname) {
            ("think", "formalise") => 1,
            ("formal", "eval") => 0,
            _ => return,
        };
        let t = named
            .iter()
            .find(|(n, _)| n == "T")
            .map(|(_, t)| self.types.resolve(*t))
            .filter(|t| {
                *t != TypeId::ERROR && !self.types.has_vars(*t) && !self.types.has_params(*t)
            });
        // Whatever the kind, a `Computed` holds only what an evaluator produces.
        if let Some(t) = t
            && !self.computed_result_fits(t)
        {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::TypeArguments,
                span,
                format!("`{module}.{fname}`'s `T` is `{shown}`: an evaluator produces an `Int`, `Float`, `Bool`, `Sat` or `[Span]`"),
            );
            return;
        }
        let Some(Some(ArgSource::Arg(slot))) = slots.get(index) else {
            return;
        };
        let at = args[*slot].value.span;
        let Some(&crate::tables::Res::Variant(kinds, variant)) = self
            .table_of(b.module)
            .res
            .get(&crate::tables::Key::from(at))
        else {
            return;
        };
        if self.prelude_enum("FormalKind") != Some(kinds) {
            return;
        }
        let kind = self.types.enum_def(kinds).variants[variant].name.clone();
        if let Some(t) = t {
            self.formal_result_fits(b, span, (module, fname), &kind, t);
        }
        let operands = named
            .iter()
            .find(|(n, _)| n == "Operands")
            .map(|(_, t)| self.types.resolve(*t));
        if let Some(r) = operands {
            self.formal_operands_fit(b, span, &kind, r);
        }
    }

    /// `C0015`: the formal object of `kind` cannot produce `t`.
    fn formal_result_fits(
        &mut self,
        b: &Body,
        span: Span,
        (module, fname): (&str, &str),
        kind: &str,
        t: TypeId,
    ) {
        let list_of_span = matches!(self.types.get(t), Ty::List(_));
        let ok = match kind {
            "expr" => matches!(self.types.get(t), Ty::Int | Ty::Float | Ty::Bool),
            "regex" => matches!(self.types.get(t), Ty::Int | Ty::Bool) || list_of_span,
            "constraint" => {
                matches!(self.types.get(t), Ty::Bool | Ty::Enum(..))
            }
            _ => true,
        };
        if !ok {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                Code::TypeArguments,
                span,
                format!(
                    "a `{kind}` formal object cannot produce `{shown}` for `{module}.{fname}`'s `T`"
                ),
            );
        }
    }

    /// `C0015`: the operands record `r` is not what the formal object of `kind` takes (a
    /// `regex` takes exactly one text field, the subject; the others take no text).
    fn formal_operands_fit(&mut self, b: &Body, span: Span, kind: &str, r: TypeId) {
        let Ty::Record(fields) = self.types.get(r).clone() else {
            return;
        };
        let text = fields.iter().filter(|f| self.is_operand_text(f.ty)).count();
        let bad = match kind {
            "regex" => {
                (fields.len() != 1 || text != 1).then_some("exactly one text field, the subject")
            }
            _ => (text > 0).then_some("no text field (only a `regex` takes text)"),
        };
        if let Some(want) = bad {
            let shown = self.types.display(r);
            self.report(
                b.origin(),
                Code::TypeArguments,
                span,
                format!("a `{kind}` formal object takes {want}, not `{shown}`"),
            );
        }
    }

    /// Whether this call writes a `lower` other than the literal `two_call`: the only form of
    /// `think.steps` that cannot check a `Quote` (an omitted `lower` becomes `two_call` then).
    pub(super) fn writes_single_lowering(
        &self,
        b: &Body,
        site: &CallSite<'_>,
        slots: &[Option<ArgSource>],
    ) -> bool {
        let Some(Some(ArgSource::Arg(slot))) =
            site.sig.by_name.get("lower").and_then(|i| slots.get(*i))
        else {
            return false;
        };
        let Some(arg) = site.args.get(*slot) else {
            return false;
        };
        let Some(&crate::tables::Res::Variant(kinds, variant)) = self
            .table_of(b.module)
            .res
            .get(&crate::tables::Key::from(arg.value.span))
        else {
            return true;
        };
        self.prelude_enum("Lowering") != Some(kinds)
            || self.types.enum_def(kinds).variants[variant].name != "two_call"
    }

    /// `C0054` and `C0055`: a `Quote` in the type argument of a built-in that cannot check one
    /// (chapter 03, `Quote`; chapter 05, "Quoted fields"). `named` are the call's type
    /// arguments with the names the built-in's signature gives them.
    pub(super) fn quote_call_rules(
        &mut self,
        b: &Body,
        module: &str,
        fname: &str,
        named: &[(String, TypeId)],
        single: bool,
        span: Span,
    ) {
        let (param, code, why) = match (module, fname) {
            ("json", "decode") => (
                "T",
                Code::QuoteUnchecked,
                "a `Quote` is made only by checking a model's reply against its evidence, never decoded from JSON",
            ),
            ("control", "cached" | "once") => (
                "T",
                Code::QuoteUnchecked,
                "a cached value may be restored from a tape or a store, which cannot check a `Quote`",
            ),
            ("control", "memo") => (
                "R",
                Code::QuoteUnchecked,
                "a memoised value may be restored from a tape, which cannot check a `Quote`",
            ),
            ("agents", "spawn_as" | "join_as" | "delegate_as" | "delegate_report") => (
                "T",
                Code::QuoteNoEvidence,
                "a subagent report cannot supply the evidence needed to check a `Quote`",
            ),
            ("model", "chat_as") => (
                "T",
                Code::QuoteNoEvidence,
                "a conversation's messages are not evidence a `Quote` can be checked against",
            ),
            ("think", "steps") if single => (
                "A",
                Code::QuoteNoEvidence,
                "`lower: single` cannot check a `Quote`; write `lower: two_call` or omit `lower`",
            ),
            _ => return,
        };
        let Some((_, t)) = named.iter().find(|(n, _)| n == param) else {
            return;
        };
        let t = self.types.resolve(*t);
        if t != TypeId::ERROR && self.types.has_params(t) {
            // A generic body: what the type holds depends on the call site that instantiates
            // it, which `quote_instances` refuses once the summaries are known.
            let bit = if code == Code::QuoteUnchecked {
                crate::analysis::QUOTE_UNCHECKED
            } else {
                crate::analysis::QUOTE_NO_EVIDENCE
            };
            self.records.quote_params.push((b.module, span, bit));
        }
        if t != TypeId::ERROR && !self.types.has_vars(t) && self.types.holds_quote(t) {
            let shown = self.types.display(t);
            self.report(
                b.origin(),
                code,
                span,
                format!("`{module}.{fname}` cannot take `{shown}`, which holds a `Quote`: {why}"),
            );
        }
    }
}
