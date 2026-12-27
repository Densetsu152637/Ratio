//! The authored rules (chapter 07, "Authored harnesses"; stage 21).
//!
//! A package is **authored** when the host's registry holds it in an authored area: its
//! [`ratio_names::Source`] is [`Source::Authored`]. The source comes from where the loader
//! found the package, never from its text, so a model writing a package cannot claim another
//! source (a `meta { name: "std:x" }` header changes nothing). Every module of such a package
//! is checked under these rules, on top of the checker's ordinary ones:
//!
//! - **No trust sites** (`C0042`): no `trust`, `as_task` or `declassify` in the package, nor in
//!   any module it imports (the `std` packages included), so nothing in its closure converts
//!   untrusted text to trusted text or removes a secrecy label. A site in an imported module is
//!   reported at the authored module's import that reaches it.
//! - **No `@turn`** (`C0043`): an authored package can never become a session's root harness.
//! - **Untrusted parameters** (`C0044`): every `pub` harness that is not an entry is reached by
//!   `run_harness`, so no parameter type may hold trusted text (`Str`, `UserText`, `Brief`,
//!   `TrustedPrompt`) anywhere ([`crate::Types::holds_trusted_text`], which fails closed); such a
//!   harness is "not runnable by models".
//!
//! The fourth rule, results forced untrusted at `meta.harness` (`C0045`), is checked at the
//! call (`call/`), since it applies to callers of every source.

use std::collections::BTreeSet;

use ratio_names::{ModuleId, QualifiedName, Source};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, ItemKind};

use crate::analysis::Results;
use crate::check::Checker;
use crate::diag::Code;
use crate::tables::{Key, Origin, Res};
use crate::types::Ty;

/// Whether `name`, the literal name of a `meta.harness` call, may load an authored package:
/// an `authored:` name, or one that does not parse (fail closed). A bare name resolves to
/// `std`, then `user`, never to an authored area.
#[must_use]
pub(crate) fn may_name_authored(name: &str) -> bool {
    match QualifiedName::parse(name) {
        Ok(q) => q
            .candidates(None)
            .iter()
            .any(|s| matches!(s, Source::Authored(_))),
        Err(_) => true,
    }
}

impl Checker<'_> {
    /// Whether module `m` belongs to an authored package.
    pub(crate) fn is_authored(&self, m: ModuleId) -> bool {
        self.loaded
            .modules
            .get(m.0)
            .is_some_and(|module| matches!(module.package.source, Source::Authored(_)))
    }

    /// Checks the authored rules on every module of an authored package in the load.
    pub(crate) fn authored_rules(&mut self, results: &Results) {
        let authored: Vec<ModuleId> = (0..self.loaded.modules.len())
            .map(ModuleId)
            .filter(|&m| self.is_authored(m) && self.checked[m.0])
            .collect();
        if authored.is_empty() {
            return;
        }
        self.authored_sites(&authored, results);
        for &m in &authored {
            self.authored_items(m);
        }
        self.authored_main_calls();
    }

    /// `C0042`: every trust site an authored module holds or imports.
    fn authored_sites(&mut self, authored: &[ModuleId], results: &Results) {
        // Each import of an authored module, with every module it reaches.
        let mut imports: Vec<(ModuleId, Span, BTreeSet<usize>)> = Vec::new();
        for &m in authored {
            let module = &self.module(m);
            for (&index, &target) in &module.imports {
                let span = module
                    .ast
                    .items
                    .get(index)
                    .map_or(module.ast.span, |i| i.span);
                imports.push((m, span, self.reach(target)));
            }
        }
        let mut reported: BTreeSet<(usize, usize)> = BTreeSet::new();
        for site in &results.trust_sites {
            let kind = site.kind.name();
            if self.is_authored(site.module) {
                self.report(
                    Origin::Module(site.module),
                    Code::AuthoredTrustSite,
                    site.span,
                    format!(
                        "an authored package may contain no `trust`, `as_task` or `declassify` \
                         site (chapter 07): this `{kind}` would convert model-influenced text"
                    ),
                );
                continue;
            }
            let Some((m, span, _)) = imports
                .iter()
                .find(|(_, _, reach)| reach.contains(&site.module.0))
            else {
                continue;
            };
            // One report per import and imported module, whatever the number of sites.
            if !reported.insert((span.start, site.module.0)) {
                continue;
            }
            let (m, span) = (*m, *span);
            let target = self.module(site.module).describe();
            self.report(
                Origin::Module(m),
                Code::AuthoredTrustSite,
                span,
                format!(
                    "this import reaches a `{kind}` site in `{target}` (line {}): an authored \
                     package's closure may contain no trust site (chapter 07)",
                    site.span.line
                ),
            );
        }
    }

    /// `C0043`: `context.main()` in an authored package, anywhere but the body of a `@task`
    /// entry (a closure written there included): the main conversation is the task's own.
    fn authored_main_calls(&mut self) {
        let loaded = self.loaded;
        let calls = std::mem::take(&mut self.records.main_calls);
        for &(m, span) in &calls {
            if !self.is_authored(m) {
                continue;
            }
            let module = &loaded.modules[m.0];
            let in_task = module.ast.items.iter().any(|item| {
                item.span.start <= span.start
                    && span.end <= item.span.end
                    && matches!(item.kind, ItemKind::Harness(_))
                    && item.attrs.iter().any(|a| a.name.name == "task")
            });
            if !in_task {
                self.report(
                    Origin::Module(m),
                    Code::AuthoredTurn,
                    span,
                    "an authored package reaches the main conversation (`context.main()`) only \
                     in a `@task` entry's own body (chapter 07)"
                        .to_owned(),
                );
            }
        }
        self.records.main_calls = calls;
    }

    /// The modules reachable from `start` through imports, `start` included.
    pub(crate) fn reach(&self, start: ModuleId) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let mut work = vec![start.0];
        while let Some(m) = work.pop() {
            if !seen.insert(m) {
                continue;
            }
            if let Some(module) = self.loaded.modules.get(m) {
                work.extend(module.imports.values().map(|t| t.0));
            }
        }
        seen
    }

    /// `C0043`: a harness of an authored package that is not a `@task` entry may not take the
    /// main conversation, so its declared `context` must be written as `fresh`, `fork` or
    /// `none` (a spread is `C0047` for every source). The interpreter refuses
    /// `context: main` for such frames by every route, call overrides included.
    fn authored_context(&mut self, m: ModuleId, harness: &str, config: &ast::RecordLit) {
        for field in &config.fields {
            let (span, ok) = match field {
                ast::FieldInit::Field { name, value } if name.name == "context" => (
                    value.span,
                    match &value.kind {
                        ast::ExprKind::Name(_) => {
                            self.resolves_to_context(m, value.span, &["fresh", "fork"])
                        }
                        ast::ExprKind::Lit(ast::Lit::None) => true,
                        _ => false,
                    },
                ),
                ast::FieldInit::Shorthand(name) if name.name == "context" => (name.span, false),
                _ => continue,
            };
            if !ok {
                self.report(
                    Origin::Module(m),
                    Code::AuthoredTurn,
                    span,
                    format!(
                        "`{harness}` is an authored harness that is not a `@task` entry, so it may \
                         not use the main conversation (chapter 07): write `context` as `fresh`, \
                         `fork` or `none`"
                    ),
                );
            }
        }
    }

    /// Whether the name at `span` in module `m` resolved to one of the `ContextMode` variants
    /// `names`: the resolution decides, never the spelling, so a constant or local that shares a
    /// variant's name does not pass.
    fn resolves_to_context(&mut self, m: ModuleId, span: Span, names: &[&str]) -> bool {
        let Some(&Res::Variant(e, i)) = self.table_of(m).res.get(&Key::from(span)) else {
            return false;
        };
        let want = self.known_type("ContextMode");
        let want = self.types.resolve(want);
        self.types.as_enum(want) == Some(e)
            && names
                .iter()
                .any(|n| self.types.enum_def(e).variant(n) == Some(i))
    }

    /// `C0043` and `C0044` on the harnesses of authored module `m`.
    fn authored_items(&mut self, m: ModuleId) {
        let loaded = self.loaded;
        let module = &loaded.modules[m.0];
        for (index, item) in module.ast.items.iter().enumerate() {
            let ItemKind::Harness(decl) = &item.kind else {
                continue;
            };
            let mut entry = false;
            let task = item.attrs.iter().any(|a| a.name.name == "task");
            if !task && let Some(config) = &decl.config {
                self.authored_context(m, &decl.name.name, config);
            }
            for attr in &item.attrs {
                match attr.name.name.as_str() {
                    "turn" => {
                        entry = true;
                        self.report(
                            Origin::Module(m),
                            Code::AuthoredTurn,
                            attr.span,
                            format!(
                                "an authored package may not declare `@turn` (chapter 07): \
                                 `{}` could never be a session's harness",
                                decl.name.name
                            ),
                        );
                    }
                    "task" => entry = true,
                    _ => {}
                }
            }
            if !item.public || entry {
                continue;
            }
            let Some(ty) = self
                .tables
                .get(m.0)
                .and_then(|t| t.items.get(index).copied().flatten())
            else {
                continue;
            };
            let Ty::Harness(params, _) = self.types.get(ty).clone() else {
                continue;
            };
            for (p, t) in decl.params.iter().zip(params.iter()) {
                if self.types.holds_locked(*t) {
                    self.report(
                        Origin::Module(m),
                        Code::NotRunnableByModels,
                        p.span,
                        format!(
                            "`{}` is not runnable by models: its parameter `{}` holds a `Locked`, which only commitment-checked refinement returns",
                            decl.name.name, p.name.name
                        ),
                    );
                } else if self.types.holds_trusted_text(*t) {
                    let shown = self.types.display(*t);
                    self.report(
                        Origin::Module(m),
                        Code::NotRunnableByModels,
                        p.span,
                        format!(
                            "`{}` is not runnable by models: its parameter `{}` holds trusted \
                             text (`{shown}`), but `run_harness` gives every argument untrusted \
                             (chapter 07); take it as `Untrusted<…>`",
                            decl.name.name, p.name.name
                        ),
                    );
                }
            }
        }
    }
}
