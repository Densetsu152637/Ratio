//! Flows of names, members and held values; makers, tags and exemptions.

use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind};

use crate::check::{Checker, ItemSig};
use crate::stated::{self, Flow};
use crate::tables::{ItemRef, Key, Origin, Res};
use crate::types::{EnumId, Ty, TypeId};

use super::{MAX_FN_DEPTH, Maker, St, TagKind, bare};

impl Checker<'_> {
    /// A name: a local's flow, or a declaration's (clean: constants are constant). A
    /// declaration of a checked module named as a value (not called) is noted.
    pub(super) fn name_flow(&self, st: &mut St<'_>, e: &Expr, as_value: bool) -> Flow {
        match self.table_of(st.module).res.get(&Key::from(e.span)) {
            Some(Res::Local(l)) => st.local(*l),
            Some(Res::Item(r)) => {
                if as_value
                    && matches!(r.origin, Origin::Module(_))
                    && matches!(self.sig(*r), ItemSig::Fn(_))
                {
                    st.fn_values.push((e.span, *r));
                }
                let evolvable = matches!(
                    &self.item(*r).kind,
                    ratio_syntax::ast::ItemKind::Const(decl)
                        if decl.tune.as_ref().is_some_and(|tune| tune.evolvable)
                );
                Flow::derived(evolvable)
            }
            _ => Flow::CLEAN,
        }
    }

    /// A field of a value with flow `obj`. A `Quote`'s `text` and `label` are as stated as its
    /// haystack (its quote bit), and a `Computed`'s `value` as its quote bit (stated only when
    /// a stated condition chose it); their other fields (`start`, `matches`, `object`, …) have
    /// the value's own bits too. A scorer's `run.spent` and `run.error` are not stated.
    pub(super) fn member_flow(&self, st: &St<'_>, obj: Flow, object: &Expr, field: &str) -> Flow {
        if field == "round" && self.is_gate_round(st, object) {
            return Flow::derived(obj.d);
        }
        if let ExprKind::Name(_) = &bare(object).kind
            && let Some(Res::Local(l)) = self.table_of(st.module).res.get(&Key::from(object.span))
            && st
                .clean_fields
                .get(l)
                .is_some_and(|clean| clean.contains(&field))
        {
            return Flow::derived(obj.d);
        }
        let ty = self
            .table_of(st.module)
            .types
            .get(&Key::from(object.span))
            .map(|t| self.types.get(*t));
        let (evidence, own) = match ty {
            Some(Ty::Quote) => (true, matches!(field, "text" | "label")),
            Some(Ty::Computed(_)) => (true, field == "value"),
            _ => (false, false),
        };
        if !evidence {
            return obj;
        }
        let q = if own { obj.q } else { obj.s | obj.q };
        Flow { d: obj.d, s: q, q }
    }

    /// Whether this reference names the engine's round record in a specialized gate.
    pub(super) fn is_gate_round(&self, st: &St<'_>, expr: &Expr) -> bool {
        !st.gate_round_records.is_empty()
            && matches!(
                self.table_of(st.module).res.get(&Key::from(bare(expr).span)),
                Some(Res::Local(local)) if st.gate_round_records.contains(local)
            )
    }

    /// Whether a value of type `t` holds a `Quote` (with `computed`, or a `Computed`). Function
    /// types hold no data; a type parameter may hold anything. Deeper than [`MAX_FN_DEPTH`], it
    /// may.
    pub(super) fn holds_evidence(
        &self,
        t: TypeId,
        computed: bool,
        depth: usize,
        seen: &mut Vec<EnumId>,
    ) -> bool {
        if depth > MAX_FN_DEPTH {
            return true;
        }
        let deeper = depth + 1;
        match self.types.get(t) {
            Ty::Quote | Ty::Param(_) => true,
            Ty::Computed(_) => computed,
            Ty::Option(a) | Ty::List(a) | Ty::Task(a) | Ty::Untrusted(a) | Ty::Secret(a) => {
                self.holds_evidence(*a, computed, deeper, seen)
            }
            Ty::Map(k, v) => {
                self.holds_evidence(*k, computed, deeper, seen)
                    || self.holds_evidence(*v, computed, deeper, seen)
            }
            Ty::Tuple(items) => items
                .iter()
                .any(|i| self.holds_evidence(*i, computed, deeper, seen)),
            Ty::Record(fields) => fields
                .iter()
                .any(|f| self.holds_evidence(f.ty, computed, deeper, seen)),
            Ty::Enum(id, args) => {
                if args
                    .iter()
                    .any(|a| self.holds_evidence(*a, computed, deeper, seen))
                {
                    return true;
                }
                if seen.contains(id) {
                    return false;
                }
                seen.push(*id);
                self.types
                    .enum_def(*id)
                    .variants
                    .iter()
                    .filter_map(|v| v.payload)
                    .any(|p| self.holds_evidence(p, computed, deeper, seen))
            }
            _ => false,
        }
    }

    /// Whether a built-in's declared result type `t` names `Quote` itself (not through a type
    /// parameter, which passes its arguments' values on): the built-in makes quotes.
    pub(super) fn declares_quote(&self, t: TypeId, depth: usize) -> bool {
        if depth > MAX_FN_DEPTH {
            return true;
        }
        let deeper = depth + 1;
        match self.types.get(t) {
            Ty::Quote => true,
            Ty::Option(a) | Ty::List(a) | Ty::Task(a) | Ty::Untrusted(a) | Ty::Secret(a) => {
                self.declares_quote(*a, deeper)
            }
            Ty::Map(k, v) => self.declares_quote(*k, deeper) || self.declares_quote(*v, deeper),
            Ty::Tuple(items) => items.iter().any(|i| self.declares_quote(*i, deeper)),
            Ty::Record(fields) => fields.iter().any(|f| self.declares_quote(f.ty, deeper)),
            Ty::Enum(_, args) => args.iter().any(|a| self.declares_quote(*a, deeper)),
            _ => false,
        }
    }

    /// Whether every part of a value of type `t` that carries a number is a `Quote` or a
    /// `Computed` (or a list or option of one), so that only its quote bit can be stated.
    pub(super) fn evidence_only(&self, t: TypeId) -> bool {
        match self.types.get(t) {
            Ty::Quote | Ty::Computed(_) => true,
            Ty::Option(a) | Ty::List(a) | Ty::Untrusted(a) => self.evidence_only(*a),
            _ => false,
        }
    }

    /// Which of the built-ins whose result's tag may be no stated choice the call `e` (a call
    /// or a pipe) calls: `think.formalise`, `think.answer_from`, or another built-in that makes
    /// quotes.
    pub(super) fn maker_call(&self, st: &St<'_>, e: &Expr) -> Option<Maker> {
        let e = bare(e);
        let r = self
            .table_of(st.module)
            .calls
            .get(&Key::from(e.span))
            .and_then(|i| i.callee)?;
        let (module, name) = self.builtin_names(r)?;
        match (module, name) {
            ("think", "formalise") => Some(Maker::Formalise),
            ("think", "answer_from") => Some(Maker::AnswerFrom),
            _ if stated::haystack(module, name).is_some() => Some(Maker::Quotes),
            _ => None,
        }
    }

    /// What made the scrutinee `e`, when it is such a call itself, or a local bound directly
    /// from one by `let` or by a `var` that is never reassigned.
    fn maker_of(&self, st: &St<'_>, e: &Expr) -> Option<Maker> {
        let e = bare(e);
        match &e.kind {
            ExprKind::Name(_) => match self.table_of(st.module).res.get(&Key::from(e.span)) {
                Some(Res::Local(l)) if !st.reassigned.contains(l) => st.exempt.get(l).copied(),
                _ => None,
            },
            _ => self.maker_call(st, e),
        }
    }

    /// The type of the expression at `span`, through `Untrusted`, when it is one whose tag may
    /// be no stated choice: the prelude's `Formalised` or `PassageAnswer`, or an optional
    /// `Quote`.
    fn tag_kind(&self, st: &St<'_>, span: Span) -> Option<TagKind> {
        let mut t = *self.table_of(st.module).types.get(&Key::from(span))?;
        while let Ty::Untrusted(a) = self.types.get(t) {
            t = *a;
        }
        match self.types.get(t) {
            Ty::Option(a) if matches!(self.types.get(*a), Ty::Quote) => {
                Some(TagKind::OptionalQuote)
            }
            Ty::Enum(id, _) => {
                let prelude = usize::try_from(id.0)
                    .ok()
                    .and_then(|i| self.enum_items.get(i))
                    .is_some_and(|r| r.origin == Origin::Std(0));
                match self.types.enum_def(*id).name.as_str() {
                    "Formalised" if prelude => Some(TagKind::Formalised),
                    "PassageAnswer" if prelude => Some(TagKind::PassageAnswer),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether a scrutinee's tag is no stated choice (FM-6's narrowing): its type is
    /// `Formalised<_>` and it is the `think.formalise` call itself or a local bound directly
    /// from one; or its type is `Quote?` and it is a quote-making call or such a local, or an
    /// optional `Quote` field of one. Any other scrutinee, whatever made it (a model's enum
    /// reply from `model.generate_as`, `generate_rated`, `cascade` or `extract`), is an
    /// ordinary choice.
    pub(super) fn exempt(&self, st: &St<'_>, e: &Expr) -> bool {
        let e = bare(e);
        match self.tag_kind(st, e.span) {
            Some(TagKind::Formalised) => self.maker_of(st, e) == Some(Maker::Formalise),
            Some(TagKind::OptionalQuote) => {
                let quotes =
                    |m: Option<Maker>| matches!(m, Some(Maker::Quotes | Maker::AnswerFrom));
                match &e.kind {
                    ExprKind::Member { object, .. } => quotes(self.maker_of(st, object)),
                    _ => quotes(self.maker_of(st, e)),
                }
            }
            Some(TagKind::PassageAnswer) | None => false,
        }
    }

    /// Whether the variables a pattern binds from scrutinee `e` keep the scrutinee's own bits,
    /// without its tag's choice: the tag of `think.answer_from`'s `PassageAnswer` (called
    /// directly, or a local bound directly from the call) says whether the model answered, and
    /// the `quotes` it binds are as stated as the passages, their haystack. Which arm's value
    /// the program uses stays a stated choice.
    pub(super) fn bind_exempt(&self, st: &St<'_>, e: &Expr) -> bool {
        let e = bare(e);
        self.tag_kind(st, e.span) == Some(TagKind::PassageAnswer)
            && self.maker_of(st, e) == Some(Maker::AnswerFrom)
    }

    /// A built-in's module and name (a trailing `_` dropped).
    pub(super) fn builtin_names(&self, r: ItemRef) -> Option<(&str, &str)> {
        let Origin::Std(s) = r.origin else {
            return None;
        };
        if !matches!(self.sig(r), ItemSig::Fn(_)) {
            return None;
        }
        let name = crate::check::item_name(&self.item(r).kind)?;
        Some((self.std[s].name, crate::builtins::builtin_name(&name.name)))
    }
}
