//! Ratio's linter (stage L): the `W` diagnostic series.
//!
//! [`lint_package`] takes a loaded, checked package and reports advice about it: style, unused
//! names, suspicious patterns and trust hygiene. It is advisory. A package with any parse,
//! name or check error gets no findings ([`Blocked`]), because the checker's guarantees decide
//! what may load, and lint never changes what the checker accepts or prints.
//!
//! - [`registry`] has every rule (code, name, default level, documentation).
//! - [`Config`] reads `ratio-lint.json`; [`Options`] adds command-line overrides.
//! - A rule is silenced by `@allow(lint_name)` on the enclosing item; an `@allow` argument that
//!   silenced nothing is `W0901`. `@allow(model_guard)` also silences `model_stated_gate`.
//! - A finding may carry a [`Fix`]; [`fix::apply`] applies fixes to text in memory.
//!
//! The walk is linear in the tree, has a work budget (`W0903` when spent) and a cap of
//! [`MAX_FINDINGS`] per file (`W0902`), and runs on a thread with a large stack.

mod config;
mod facts;
pub mod fix;
mod json;
pub mod registry;
mod rules;
mod stack;
pub mod visit;

use std::collections::{BTreeMap, HashSet};

use ratio_check::Checked;
use ratio_names::{Loaded, LoadedModule, ModuleId};
use ratio_syntax::Span;
use ratio_syntax::ast::Item;

pub use config::{Config, ConfigError, MAX_CONFIG_BYTES, MAX_CONFIG_DEPTH, glob_match};
pub use fix::{Applicability, Applied, Edit, Fix, apply};
pub use registry::{CHECKER_LINTS, CheckerLint, FixKind, Level, Needs, RULES, Rule};

/// The most findings kept for one file; the rest are dropped and `W0902` says so.
pub const MAX_FINDINGS: usize = 1000;

/// What a run is told besides the package.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// The package's `ratio-lint.json`.
    pub config: Config,
    /// Command-line levels by lint name: they beat `@allow` and the configuration.
    pub overrides: BTreeMap<String, Level>,
}

impl Options {
    /// The level lint `name` has for the module at `path` (relative to the package root), and
    /// whether the command line set it.
    #[must_use]
    pub fn level(&self, name: &str, default: Level, path: &str) -> (Level, bool) {
        if let Some(level) = self.overrides.get(name) {
            return (*level, true);
        }
        (self.config.level(name, path).unwrap_or(default), false)
    }
}

/// One finding.
#[derive(Clone, Debug)]
pub struct Finding {
    pub rule: &'static Rule,
    /// The level it fired at; never [`Level::Allow`].
    pub level: Level,
    pub span: Span,
    pub message: String,
    pub fix: Option<Fix>,
}

/// The findings of one module.
#[derive(Clone, Debug)]
pub struct FileReport {
    pub module: ModuleId,
    /// The module's path in its package.
    pub path: String,
    pub findings: Vec<Finding>,
    /// Findings left out because their lint was `allow`ed or silenced by `@allow`.
    pub silenced: usize,
}

/// The findings of a package.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub files: Vec<FileReport>,
}

/// Why no rule ran.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Blocked {
    /// The package has a parse, name or check error, or no entry.
    Errors,
}

/// Lints every module of the entry's package (the packages it imports are not linted).
///
/// # Errors
///
/// [`Blocked::Errors`] when the package has a parse, name or check error: lint adds nothing to
/// what `check` printed.
pub fn lint_package(
    loaded: &Loaded,
    checked: &Checked,
    options: &Options,
) -> Result<Report, Blocked> {
    if !loaded.is_clean() || !checked.is_clean() {
        return Err(Blocked::Errors);
    }
    let Some(entry) = loaded.entry else {
        return Err(Blocked::Errors);
    };
    let Some(package) = loaded.modules.get(entry.0).map(|m| m.package.clone()) else {
        return Err(Blocked::Errors);
    };
    let done = stack::run(|| {
        let mut files = Vec::new();
        for (index, module) in loaded.modules.iter().enumerate() {
            if module.package == package {
                files.push(lint_module(checked, ModuleId(index), module, options));
            }
        }
        Report { files }
    });
    done.ok_or(Blocked::Errors)
}

fn lint_module(
    checked: &Checked,
    id: ModuleId,
    module: &LoadedModule,
    options: &Options,
) -> FileReport {
    let path = module.path.as_str().to_owned();
    let max_depth = options
        .config
        .option("deep_nesting", "max_depth")
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(6);
    let input = rules::Input {
        source: &module.source,
        module: &module.ast,
        table: checked.table(id),
        checked,
        max_depth,
    };
    let (raws, spent) = rules::run(&input);
    let items = &module.ast.items;
    let allows: Vec<Vec<(String, usize, usize, Span)>> = items.iter().map(rules::allows).collect();

    let mut findings = Vec::new();
    let mut silenced = 0;
    // `(item, lint name)` pairs an `@allow` matched a finding of.
    let mut used: HashSet<(usize, &'static str)> = HashSet::new();
    for raw in raws {
        let Some(rule) = registry::rule(raw.code) else {
            continue;
        };
        let allowed = raw
            .item
            .and_then(|i| allows.get(i))
            .is_some_and(|item_allows| {
                item_allows.iter().any(|(name, _, _, _)| {
                    name == rule.name || (rule.code == "W0201" && name == "model_guard")
                })
            });
        if allowed && let Some(i) = raw.item {
            used.insert((i, rule.name));
        }
        let (level, from_command_line) = options.level(rule.name, rule.level, &path);
        if level == Level::Allow || (allowed && !from_command_line) {
            silenced += 1;
            continue;
        }
        findings.push(Finding {
            rule,
            level,
            span: raw.span,
            message: raw.message,
            fix: raw.fix,
        });
    }
    // W0901 needs every finding of the file, so it is not reported when the budget ran out.
    if !spent {
        let (unused, quiet) =
            unused_suppressions(&module.source, items, &allows, &used, options, &path);
        findings.extend(unused);
        silenced += quiet;
    }
    findings.sort_by_key(|f| (f.span.start, f.span.end, f.rule.code));
    notes(&mut findings, spent, module.ast.span, options, &path);
    FileReport {
        module: id,
        path,
        findings,
        silenced,
    }
}

/// `W0901`: an `@allow` argument naming one of this tool's rules that silenced nothing. Returns
/// the findings and how many were silenced by the `allow` level.
fn unused_suppressions(
    source: &str,
    items: &[Item],
    allows: &[Vec<(String, usize, usize, Span)>],
    used: &HashSet<(usize, &'static str)>,
    options: &Options,
    path: &str,
) -> (Vec<Finding>, usize) {
    let mut findings = Vec::new();
    let mut silenced = 0;
    for (i, (item, item_allows)) in items.iter().zip(allows).enumerate() {
        for (name, attr, arg, span) in item_allows {
            let Some(rule) = registry::rule(name).filter(|r| r.name == name.as_str()) else {
                continue;
            };
            if matches!(rule.code, "W0901" | "W0902" | "W0903") || used.contains(&(i, rule.name)) {
                continue;
            }
            let (level, _) = options.level("unused_suppression", Level::Warn, path);
            if level == Level::Allow {
                silenced += 1;
                continue;
            }
            let fix = item
                .attrs
                .get(*attr)
                .and_then(|a| rules::remove_allow_arg(source, a, *arg));
            findings.push(Finding {
                rule: registry::rule("W0901").unwrap_or(rule),
                level,
                span: *span,
                message: format!("`@allow({name})` silenced nothing here"),
                fix,
            });
        }
    }
    (findings, silenced)
}

/// `W0902` (the cap) and `W0903` (the budget), applied after the findings are sorted.
fn notes(findings: &mut Vec<Finding>, spent: bool, span: Span, options: &Options, path: &str) {
    let mut notes = Vec::new();
    if findings.len() > MAX_FINDINGS {
        findings.truncate(MAX_FINDINGS);
        notes.push((
            "W0902",
            "more findings than the per-file cap: the rest were dropped",
        ));
    }
    if spent {
        notes.push((
            "W0903",
            "the work budget ran out: the rest of this file was not linted",
        ));
    }
    for (code, message) in notes {
        if let Some(rule) = registry::rule(code) {
            let (level, _) = options.level(rule.name, rule.level, path);
            if level != Level::Allow {
                findings.push(Finding {
                    rule,
                    level,
                    span,
                    message: message.to_owned(),
                    fix: None,
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rule_codes_and_names_are_unique_and_documented() {
        let mut codes = HashSet::new();
        let mut names = HashSet::new();
        for r in RULES {
            assert!(codes.insert(r.code), "{} twice", r.code);
            assert!(names.insert(r.name), "{} twice", r.name);
            assert!(r.code.starts_with('W') && r.code.len() == 5);
            assert!(!r.summary.is_empty() && !r.docs.is_empty(), "{}", r.code);
            assert!(r.name.chars().all(|c| c.is_ascii_lowercase() || c == '_'));
            if let Some(c) = r.nearest_c {
                assert!(ratio_check::Code::from_code(c).is_some(), "{c}");
            }
            if r.fix != FixKind::None {
                assert_eq!(r.relation, "none");
            }
        }
        for c in CHECKER_LINTS {
            assert!(!names.contains(c.name), "{} is a W lint name too", c.name);
            assert!(
                ratio_check::Code::from_code(c.code).is_some_and(ratio_check::Code::is_warning)
            );
        }
        assert!(RULES.windows(2).all(|w| w[0].code < w[1].code));
    }

    /// Lint names and tool names share the `@allow` namespace, so no lint may take the name of a
    /// built-in tool (the names the specification gives Imperium's tools) or look like an MCP tool.
    #[test]
    fn lint_names_are_not_tool_names() {
        const TOOLS: &[&str] = &[
            "read_file",
            "write_file",
            "edit_file",
            "list_dir",
            "glob",
            "grep",
            "bash",
            "web_search",
            "web_fetch",
            "run_harness",
            "write_harness",
        ];
        let names = RULES
            .iter()
            .map(|r| r.name)
            .chain(CHECKER_LINTS.iter().map(|c| c.name));
        for name in names {
            assert!(!TOOLS.contains(&name), "{name} is a built-in tool name");
            assert!(!name.starts_with("mcp__"), "{name} looks like an MCP tool");
        }
    }
}
