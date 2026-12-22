//! The walk of one item: its prompt sections, parameters and bindings.

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ItemKind};

use crate::analysis::Results;
use crate::check::Checker;
use crate::diag::Code;
use crate::stated::{Dep, Flow};
use crate::tables::{Key, LocalId, Origin, PatRes};
use crate::types::{Ty, TypeId};

use super::{St, literal_text};

impl Checker<'_> {
    /// A prompt's text `data` and `include` sections, with their bits from the last walk.
    pub(super) fn sections(
        &self,
        st: &St<'_>,
        body: &ast::PromptBody,
        out: &mut Vec<(Option<String>, Dep)>,
    ) {
        use ast::SectionKind as S;
        let flow = |e: &Expr| {
            st.seen
                .get(&Key::from(e.span))
                .copied()
                .map_or(Dep::STATED, Flow::choice)
        };
        for section in &body.sections {
            // A `priority n` is an include of `model.prioritize(prompt { … }, n)`: its bits join
            // the section's.
            let level = section
                .priority
                .as_ref()
                .map_or(Dep::NONE, |p| flow(&p.value));
            match &section.kind {
                S::Data { value, label } => {
                    if self.text_at(st, value.span) {
                        out.push((label.as_ref().and_then(literal_text), flow(value) | level));
                    }
                }
                S::Include(e) => out.push((None, flow(e) | level)),
                // `include model.examples(…)`: the result of a model effect is stated.
                S::Examples { .. } => out.push((None, Dep::STATED)),
                S::If { then, else_, .. } => {
                    self.sections(st, then, out);
                    if let Some(e) = else_ {
                        self.sections(st, e, out);
                    }
                }
                S::For { body, .. } => self.sections(st, body, out),
                _ => {}
            }
        }
    }

    /// Whether the value at `span` may be text (a text `data` section's body).
    fn text_at(&self, st: &St<'_>, span: Span) -> bool {
        self.table_of(st.module)
            .types
            .get(&Key::from(span))
            .is_none_or(|t| {
                matches!(
                    self.types.get(*t),
                    Ty::Str
                        | Ty::UntrustedStr
                        | Ty::UserText
                        | Ty::Brief
                        | Ty::Param(_)
                        | Ty::Var(_)
                        | Ty::Error
                )
            })
    }

    /// `C0054` where a generic declaration that may restore a value of its type parameters is
    /// instantiated at a type holding a `Quote`: by a call (`quotes`), or named as a value.
    pub(super) fn quote_instances(
        &mut self,
        results: &Results,
        mut quotes: Vec<(ModuleId, Span, Vec<TypeId>, u8)>,
    ) {
        for (module, span, r, targs) in &results.value_uses {
            let Origin::Module(m) = r.origin else {
                continue;
            };
            let kinds = results
                .summaries
                .get(&(m, r.index))
                .map_or(0, |s| s.quote_generic);
            if kinds != 0 {
                quotes.push((*module, *span, targs.clone(), kinds));
            }
        }
        quotes.sort_by_key(|(m, s, _, k)| (*m, s.start, s.end, *k));
        quotes.dedup_by_key(|(m, s, _, k)| (*m, s.start, s.end, *k));
        for (module, span, targs, kinds) in quotes {
            if kinds & crate::analysis::VERIFIED_UNCHECKED != 0
                && let Some(t) = targs.iter().find(|t| self.types.holds_verified(**t))
            {
                let shown = self.types.display(*t);
                self.report(
                    Origin::Module(module),
                    Code::VerifiedUnminted,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to `cached`, `memo` or `once` cannot be instantiated at `{shown}`, which holds a `Verified`: nothing there can check one"
                    ),
                );
            }
            if kinds & crate::analysis::COMPUTED_UNCHECKED != 0
                && let Some(t) = targs.iter().find(|t| self.types.holds_computed(**t))
            {
                let shown = self.types.display(*t);
                self.report(
                    Origin::Module(module),
                    Code::ComputedUnminted,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to `json.decode`, a model's reply type, `cached`, `memo` or `once` cannot be instantiated at `{shown}`, which holds a `Computed`: nothing there can check one"
                    ),
                );
            }
            let Some(t) = targs.iter().find(|t| self.types.holds_quote(**t)) else {
                continue;
            };
            let shown = self.types.display(*t);
            for (bit, code, keepers) in [
                (
                    crate::analysis::QUOTE_UNCHECKED,
                    Code::QuoteUnchecked,
                    "`cached`, `memo`, `once` or `json.decode`",
                ),
                (
                    crate::analysis::QUOTE_NO_EVIDENCE,
                    Code::QuoteNoEvidence,
                    "`model.chat_as` or `think.steps`",
                ),
            ] {
                if kinds & bit == 0 {
                    continue;
                }
                self.report(
                    Origin::Module(module),
                    code,
                    span,
                    format!(
                        "a generic function that may pass a value of its type parameter to {keepers}                          cannot be instantiated at `{shown}`, which holds a `Quote`: nothing there                          can check one"
                    ),
                );
            }
        }
    }

    pub(super) fn lint_item(&self, st: &mut St<'_>, item: &ast::Item) {
        match &item.kind {
            ItemKind::Fn(decl) => {
                self.stated_params(st, item, &decl.params);
                for p in &decl.params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                st.returned.push(Flow::CLEAN);
                let body = self.lint_body(st, &decl.body, decl.where_.as_ref());
                let ret = st.returned.pop().unwrap_or(Flow::ALL);
                st.result = body | ret;
            }
            ItemKind::Harness(decl) => {
                self.stated_params(st, item, &decl.params);
                if let Some(config) = &decl.config {
                    self.fields(st, &config.fields);
                }
                for p in &decl.params {
                    if let Some(d) = &p.default {
                        self.ex(st, d);
                    }
                }
                st.returned.push(Flow::CLEAN);
                let body = self.lint_body(st, &decl.body, decl.where_.as_ref());
                let ret = st.returned.pop().unwrap_or(Flow::ALL);
                st.result = body | ret;
            }
            ItemKind::Const(decl) => {
                self.ex(st, &decl.value);
            }
            ItemKind::State(decl) => {
                self.ex(st, &decl.value);
            }
            ItemKind::Prompt(decl) => {
                self.stated_params(st, item, &decl.params);
                st.result = self.prompt(st, &decl.body);
            }
            ItemKind::Test(decl) => {
                self.lint_block(st, &decl.body);
            }
            ItemKind::Import(_)
            | ItemKind::Type(_)
            | ItemKind::Enum(_)
            | ItemKind::Protocol(_)
            | ItemKind::Slot(_)
            | ItemKind::Obligation(_) => {}
        }
    }

    /// The stated bits of a declaration's parameters: its own parameter bits, so its calls
    /// decide; or, where no call can be seen, stated (a `pub` harness, which another package or
    /// a model through `run_harness` may call, and a `@task` entry, whose brief another agent
    /// wrote); a `@turn` entry's `Turn` is the person's message and data, not stated; a suite
    /// scorer's `run` is stated except `spent` and `error`, the engine's measurements, and its
    /// `task` is the suite's own.
    fn stated_params(&self, st: &mut St<'_>, item: &ast::Item, params: &[ast::Param]) {
        let attr = |n: &str| item.attrs.iter().any(|a| a.name.name == n);
        let task = attr("task");
        let turn = attr("turn");
        let public_harness = item.public && matches!(item.kind, ItemKind::Harness(_));
        let named = |p: &ast::Param, name: &str| {
            matches!(&p.ty.kind, ast::TypeKind::Named { path, args }
                if args.is_empty() && path.len() == 1 && path[0].name == name)
        };
        let scorer = item.public
            && matches!(item.kind, ItemKind::Fn(_))
            && params.len() == 2
            && named(&params[0], "EvalTask")
            && named(&params[1], "RunRecord");
        for (i, p) in params.iter().enumerate() {
            let Some(PatRes::Bind(l)) = self
                .table_of(st.module)
                .patterns
                .get(&Key::from(p.name.span))
                .copied()
            else {
                continue;
            };
            let (s, q) = if task || public_harness {
                (Dep::STATED, Dep::STATED)
            } else if turn || (scorer && i == 0) {
                (Dep::NONE, Dep::NONE)
            } else if scorer {
                st.clean_fields.insert(l, &["spent", "error"]);
                (Dep::STATED, Dep::STATED)
            } else {
                (Dep::value_of(i), Dep::quote_of(i))
            };
            st.add_local(l, s, q);
        }
    }

    /// Marks every binding inside `span` with `f`: derived when it is, and its stated bits.
    pub(super) fn bind(st: &mut St<'_>, span: Span, f: Flow) {
        let from = st.binds.partition_point(|(s, _, _)| *s < span.start);
        let binds = st.binds;
        for (start, end, l) in &binds[from..] {
            if *start > span.end {
                break;
            }
            if *end <= span.end {
                if f.d && st.derived.insert(*l) {
                    st.changed = true;
                }
                st.add_local(*l, f.s, f.q);
            }
        }
    }

    /// The local a simple pattern (a bare name) binds.
    pub(super) fn pattern_local(&self, st: &St<'_>, span: Span) -> Option<LocalId> {
        match self.table_of(st.module).patterns.get(&Key::from(span)) {
            Some(PatRes::Bind(l)) => Some(*l),
            _ => None,
        }
    }

    /// Whether the expression at `span` has a type that may hold untrusted text (function
    /// types aside: a function is not data).
    pub(super) fn tainted_at(&self, st: &St<'_>, span: Span) -> bool {
        self.table_of(st.module)
            .types
            .get(&Key::from(span))
            .is_some_and(|t| {
                !matches!(self.types.get(*t), Ty::Fn(..) | Ty::Harness(..))
                    && self.types.tainted(*t)
            })
    }
}
