//! The dialects of a file (chapter 02, "Dialects"; R-HL/S10A).
//!
//! A file's `meta` header may carry `dialect: lite` (or `dialect: full`, the default). The Lite
//! dialect is a **strict subset** of the language: it admits the built-ins of [`LITE_BUILTINS`]
//! and refuses every other built-in with `C0065`, and it changes nothing else at check time. A
//! Lite file checks and lowers as the same file without the field (the same IR and closure
//! hashes) and runs the same, except that the engine cuts every Lite frame's tools to the read
//! tools, so the dialect can only take capability away. It is for harnesses a small local model writes: a short, closed
//! reference ([`lite_reference`]) is generated from the checker's own tables, so it cannot
//! drift from them.
//!
//! The dialect is read from the file's own header and applies to the references written in that
//! file; an imported file is checked under its own header. A reference the checker itself
//! writes (a comprehension's `list.comprehend`, an interpolation) is not a reference the author
//! wrote and is not refused.

use ratio_names::ModuleId;
use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, FieldInit, ItemKind, Lit, RecordLit};

use crate::body::Body;
use crate::builtins;
use crate::check::{Checker, item_name};
use crate::diag::Code;
use crate::tables::{ItemRef, Key, Origin, Res};
use crate::types::TypeId;

/// The built-ins the Lite dialect admits, named as a program writes them: `module.name`, and a
/// bare name for the `control` built-ins in scope without a prefix. This is the only list: the
/// refusal, the reference and the tests read it.
///
/// `context.current` and `context.append_user` are the harness's own conversation, which
/// `model.loop` runs on. What it leaves out, by family: everything that reaches another agent,
/// another or the main conversation, a session or memory (`agents`, the rest of `context`,
/// `session`, `memory`); loading or writing harnesses (`meta`);
/// every write, command, network or browser tool and the MCP and plugin tools (`tools` admits
/// only the read tools and `tools.narrow`); the trust sites (`trust`, `as_task`, `declassify`);
/// concurrency, retries and caching (`par`, `race`, `retry`, `cached`); state, randomness and
/// time; and every model and thinking built-in beyond the few a small harness needs.
pub const LITE_BUILTINS: &[&str] = &[
    "model.loop",
    "model.generate",
    "model.generate_as",
    "model.choose",
    "context.current",
    "context.append_user",
    "tools.read_file",
    "tools.list_dir",
    "tools.glob",
    "tools.grep",
    "tools.narrow",
    "text.len",
    "text.is_empty",
    "text.trim",
    "text.lower",
    "text.contains",
    "text.split",
    "text.lines",
    "text.join",
    "text.replace",
    "list.len",
    "list.get",
    "list.first",
    "list.push",
    "list.concat",
    "list.map",
    "list.filter",
    "list.fold",
    "list.find",
    "list.any",
    "list.all",
    "list.sort",
    "think.steps",
    "think.self_consistency",
    "eval.expect",
    "eval.metric",
    "assert",
    "assert_eq",
    "ensure",
    "fail",
];

/// The tools a Lite file may name in a `ToolName` or `ToolSet` position: the read tools,
/// exactly (no pattern, no other engine, MCP or Ratio tool).
pub const LITE_TOOLS: &[&str] = &["read_file", "list_dir", "glob", "grep"];

/// The code a refused built-in or a bad `dialect` value is reported under.
pub const DIALECT_CODE: &str = "C0065";

/// The dialect a file's header names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dialect {
    Full,
    Lite,
}

/// What a file's header says about its dialect: the dialect and the span of the value, or the
/// span of a value that names none.
pub(crate) fn dialect_of(module: &ratio_syntax::ast::Module) -> Result<(Dialect, Span), Span> {
    let Some(meta) = &module.meta else {
        return Ok((Dialect::Full, module.span));
    };
    let mut found = None;
    for field in &meta.fields {
        let (span, dialect) = match field {
            FieldInit::Field { name, value } if name.name == "dialect" => match &value.kind {
                ExprKind::Name(n) if n.name == "lite" => (value.span, Dialect::Lite),
                ExprKind::Name(n) if n.name == "full" => (value.span, Dialect::Full),
                _ => return Err(value.span),
            },
            FieldInit::Shorthand(name) if name.name == "dialect" => return Err(name.span),
            _ => continue,
        };
        // A second `dialect` field is refused: which one wins must not depend on order.
        if found.is_some() {
            return Err(span);
        }
        found = Some((dialect, span));
    }
    Ok(found.unwrap_or((Dialect::Full, meta.span)))
}

/// The name of a built-in as [`LITE_BUILTINS`] spells it.
fn qualified(module: &str, name: &str) -> String {
    if module == "control" {
        name.to_owned()
    } else {
        format!("{module}.{name}")
    }
}

/// Whether a parsed module's header says `dialect: lite` (what lowering records for the engine,
/// which clamps a Lite file's frames to the read tools: [`LITE_TOOLS`]).
#[must_use]
pub fn is_lite_module(module: &ratio_syntax::ast::Module) -> bool {
    matches!(dialect_of(module), Ok((Dialect::Lite, _)))
}

impl Checker<'_> {
    /// The dialect of module `m` (the full language for a module that is not in the load).
    fn dialect_at(&self, m: ModuleId) -> Dialect {
        self.loaded
            .modules
            .get(m.0)
            .and_then(|module| dialect_of(&module.ast).ok())
            .map_or(Dialect::Full, |(dialect, _)| dialect)
    }

    /// Whether `origin` is a module written in the Lite dialect.
    fn is_lite(&self, origin: Origin) -> bool {
        matches!(origin, Origin::Module(m) if self.dialect_at(m) == Dialect::Lite)
    }

    /// `C0065` where a Lite file names a tool in a `ToolName` or `ToolSet` position other than
    /// the four read tools (a pattern, a write, command, network or MCP tool, and the file's own
    /// `tool` items included): `tool` is the name as written or as a model would call it.
    pub(crate) fn dialect_tool(&mut self, origin: Origin, tool: &str, span: Span) {
        if !self.is_lite(origin) || LITE_TOOLS.contains(&tool) {
            return;
        }
        self.report(
            origin,
            Code::Dialect,
            span,
            format!(
                "`{tool}` is not a tool the Lite dialect may name: it names only {} (chapter 02, \
                 \"Dialects\")",
                LITE_TOOLS.join(", ")
            ),
        );
    }

    /// `C0065` where a Lite file reaches a tool set it did not write: a `model.loop` or
    /// `model.chat` call with no `tools` argument (the frame's inherited set), and a call or a
    /// name of a non-Lite module's item whose type holds a `ToolName` or `ToolSet` (`lib.ALL`,
    /// `lib.tools()`). A Lite file's effective tools are then only what the file itself writes,
    /// and `dialect_tool` limits that to the read tools.
    pub(crate) fn dialect_call(
        &mut self,
        origin: Origin,
        callee: Option<ItemRef>,
        std_name: Option<(&str, &str)>,
        params_given: &[(&str, bool)],
        result: TypeId,
        span: Span,
    ) {
        if !self.is_lite(origin) {
            return;
        }
        if matches!(std_name, Some(("model", "generate_refined"))) {
            self.report(
                origin,
                Code::Dialect,
                span,
                "the Lite dialect does not allow `model.generate_as` with `refine:`: it may write commitments"
                    .to_owned(),
            );
        }
        if matches!(std_name, Some(("model", "loop")))
            && !params_given
                .iter()
                .any(|(p, given)| *p == "tools" && *given)
        {
            self.report(
                origin,
                Code::Dialect,
                span,
                "a Lite file writes the `tools` of `model.loop`: left out, it would inherit the \
                 caller's tools (chapter 02, \"Dialects\")"
                    .to_owned(),
            );
        }
        if let Some(r) = callee {
            self.dialect_import(origin, r, result, span);
        }
    }

    /// `C0065` where a Lite file uses an item of a non-Lite module whose type `ty` holds a tool
    /// name or set: the module is not bound by the Lite table, so its tool set is not either.
    pub(crate) fn dialect_import(&mut self, origin: Origin, r: ItemRef, ty: TypeId, span: Span) {
        let (true, Origin::Module(other)) = (self.is_lite(origin), r.origin) else {
            return;
        };
        if Origin::Module(other) == origin || self.dialect_at(other) == Dialect::Lite {
            return;
        }
        if self.types.holds_tool_names(ty) {
            self.report(
                origin,
                Code::Dialect,
                span,
                "a Lite file takes no tool set from a module written in the full dialect: write \
                 the tools in this file (chapter 02, \"Dialects\")"
                    .to_owned(),
            );
        }
    }

    /// `C0065` on what a Lite file's configuration literal widens: a `context` other than
    /// `fresh` or `none` (`main`, `fork`, anything not resolved) and a `sees` that is not empty.
    pub(crate) fn dialect_config(&mut self, b: &Body, config: &RecordLit) {
        let origin = b.origin();
        if !self.is_lite(origin) {
            return;
        }
        for f in &config.fields {
            let (name, value) = match f {
                FieldInit::Field { name, value } => (name, Some(value)),
                FieldInit::Shorthand(name) => (name, None),
                FieldInit::Spread(_) => continue,
            };
            let refused = match (name.name.as_str(), value) {
                ("context", Some(v)) => !self.is_lite_context(b, v),
                ("sees", Some(v)) => {
                    !matches!(&v.kind, ExprKind::Lit(Lit::None))
                        && !matches!(&v.kind, ExprKind::Record(r) if r.fields.is_empty())
                }
                ("context" | "sees", None) => true,
                _ => false,
            };
            if refused {
                self.report(
                    origin,
                    Code::Dialect,
                    name.span,
                    format!(
                        "the Lite dialect writes `context` as `fresh` or `none` and `sees` empty: \
                         this `{}` would reach the session or the main conversation (chapter 02, \
                         \"Dialects\")",
                        name.name
                    ),
                );
            }
        }
    }

    /// Whether `v` is `fresh`, `none` or the literal `none`: a context a Lite file may declare.
    fn is_lite_context(&mut self, b: &Body, v: &Expr) -> bool {
        if matches!(&v.kind, ExprKind::Lit(Lit::None)) {
            return true;
        }
        let want = self.known_type("ContextMode");
        let want = self.types.resolve(want);
        let Some(&Res::Variant(e, i)) = self.tables[b.module.0].res.get(&Key::from(v.span)) else {
            return false;
        };
        self.types.as_enum(want) == Some(e)
            && matches!(
                self.types.enum_def(e).variants[i].name.as_str(),
                "fresh" | "none"
            )
    }

    /// `C0065` on a `dialect` value that names no dialect, once per module.
    pub(crate) fn dialect_rules(&mut self) {
        let loaded = self.loaded;
        for (m, module) in loaded.modules.iter().enumerate() {
            if !self.checked.get(m).copied().unwrap_or(false) {
                continue;
            }
            // A Lite file declares no `tool` of its own: a model-callable tool is authority the
            // dialect leaves to the full language.
            if dialect_of(&module.ast).is_ok_and(|(d, _)| d == Dialect::Lite) {
                for item in &module.ast.items {
                    if let ItemKind::Harness(decl) = &item.kind
                        && decl.tool
                    {
                        self.report(
                            Origin::Module(ModuleId(m)),
                            Code::Dialect,
                            decl.name.span,
                            format!(
                                "the Lite dialect declares no `tool` (`{}`): a tool a model calls \
                                 is written in the full dialect (chapter 02, \"Dialects\")",
                                decl.name.name
                            ),
                        );
                    }
                }
            }
            if let Err(span) = dialect_of(&module.ast) {
                self.report(
                    Origin::Module(ModuleId(m)),
                    Code::Dialect,
                    span,
                    "`dialect` is written once and names `lite` or `full` as a bare name \
                     (chapter 02, \"Dialects\")"
                        .to_owned(),
                );
            }
        }
    }

    /// `C0065` where a Lite file names a built-in the dialect leaves out. Called at each place a
    /// program writes the name of a declaration, with the declaration `r` it resolved to.
    pub(crate) fn dialect_use(&mut self, origin: Origin, r: ItemRef, span: Span) {
        let (Origin::Module(m), Origin::Std(s)) = (origin, r.origin) else {
            return;
        };
        if self.dialect_at(m) != Dialect::Lite {
            return;
        }
        let module = self.std[s].name;
        let Some(id) = item_name(&self.item(r).kind) else {
            return;
        };
        if module == "prelude" {
            return;
        }
        let name = qualified(module, builtins::builtin_name(&id.name));
        if LITE_BUILTINS.contains(&name.as_str()) {
            return;
        }
        self.report(
            origin,
            Code::Dialect,
            span,
            format!(
                "`{name}` is not in the Lite dialect (`meta {{ dialect: lite }}`): it admits only \
                 the {} built-ins `ratio doc --dialect lite` lists (chapter 02, \"Dialects\")",
                LITE_BUILTINS.len()
            ),
        );
    }
}

/// The declaration of built-in `name` of `module` as the checker's tables write it, without its
/// attributes and body: `fn len<T>(xs: [T]) -> Int`.
fn declaration(tables: &[(&str, &str)], module: &str, name: &str) -> Option<String> {
    let keyword = format!("fn {name}");
    // A name that is a keyword is written with a trailing `_` in the tables.
    let keyword_ = format!("fn {name}_");
    for (table, source) in tables {
        if *table != module {
            continue;
        }
        for line in source.lines() {
            let line = line.trim();
            let Some(at) = [&keyword_, &keyword]
                .iter()
                .find_map(|k| line.find(k.as_str()).map(|i| (i, k.len())))
            else {
                continue;
            };
            if !line[at.0 + at.1..].starts_with(['(', '<']) {
                continue;
            }
            let text = line[at.0..].trim_end();
            let text = text.strip_suffix("{}").unwrap_or(text).trim_end();
            // The shown name is the one a program writes.
            return Some(format!("fn {name}{}", &text[at.1..]));
        }
    }
    None
}

/// The Lite reference for `list`, read from `tables`: every admitted built-in with its
/// signature, grouped by module in the order of `list`. A name no table declares is shown as
/// `fn name  // no declaration`, which the test of the shipped table refuses.
#[must_use]
pub fn reference_of(list: &[&str], tables: &[(&str, &str)]) -> String {
    let mut out = format!(
        "Ratio Lite (meta {{ dialect: lite }}): {} built-ins; any other is {DIALECT_CODE}\n",
        list.len()
    );
    let mut current = "";
    for entry in list {
        let (module, name) = entry.split_once('.').unwrap_or(("control", entry));
        if module != current {
            out.push_str(module);
            out.push_str(":\n");
            current = module;
        }
        out.push_str("  ");
        let shown = declaration(tables, module, name)
            .unwrap_or_else(|| format!("fn {name}  // no declaration"));
        out.push_str(&shown);
        out.push('\n');
    }
    out
}

/// The tables the shipped checker declares built-ins in: the signature tables and the frame
/// block's.
fn shipped_tables() -> Vec<(&'static str, &'static str)> {
    builtins::MODULES
        .iter()
        .chain(builtins::FRAME_MODULES.iter())
        .copied()
        .collect()
}

/// The Lite reference generated from the checker's own tables (`ratio doc --dialect lite`).
#[must_use]
pub fn lite_reference() -> String {
    reference_of(LITE_BUILTINS, &shipped_tables())
}

/// Whether the shipped tables declare the built-in `entry` (`module.name`, or a bare `control`
/// name): what the subset test asks of every [`LITE_BUILTINS`] entry.
#[must_use]
pub fn is_declared_builtin(entry: &str) -> bool {
    let (module, name) = entry.split_once('.').unwrap_or(("control", entry));
    declaration(&shipped_tables(), module, name).is_some()
}
