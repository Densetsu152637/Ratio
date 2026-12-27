//! The registry: every lint rule's code, name, default level and documentation, and the
//! checker warnings that carry a lint name.

use std::fmt;

/// How a finding is treated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Off.
    Allow,
    /// Printed, never counted.
    Info,
    /// Printed and counted toward `--max-warnings`.
    Warn,
    /// Printed as an error; makes the exit status 1.
    Deny,
}

impl Level {
    /// The level as written in configuration and on the command line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Level::Allow => "allow",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Deny => "deny",
        }
    }

    /// The level spelled `text`.
    #[must_use]
    pub fn parse(text: &str) -> Option<Level> {
        match text {
            "allow" => Some(Level::Allow),
            "info" => Some(Level::Info),
            "warn" => Some(Level::Warn),
            "deny" => Some(Level::Deny),
            _ => None,
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether a rule offers a fix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FixKind {
    None,
    Safe,
    Suggested,
}

impl FixKind {
    /// The kind as written in output and configuration.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            FixKind::None => "none",
            FixKind::Safe => "safe",
            FixKind::Suggested => "suggested",
        }
    }
}

/// The deepest information a rule uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Needs {
    Syntax,
    Names,
    Types,
    Effects,
    Derived,
}

impl Needs {
    /// The analysis as written in output and configuration.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Needs::Syntax => "syntax",
            Needs::Names => "names",
            Needs::Types => "types",
            Needs::Effects => "effects",
            Needs::Derived => "derived",
        }
    }
}

/// One lint rule.
#[derive(Debug)]
pub struct Rule {
    /// `W0004`.
    pub code: &'static str,
    /// The `snake_case` name used in configuration and `@allow`.
    pub name: &'static str,
    pub level: Level,
    pub needs: Needs,
    pub fix: FixKind,
    /// The checker code nearest this rule, if the pairing table lists one.
    pub nearest_c: Option<&'static str>,
    /// How the rule's findings relate to that checker code (`none`, `equal`, `contained`).
    pub relation: &'static str,
    /// One line.
    pub summary: &'static str,
    /// A paragraph for `--explain`.
    pub docs: &'static str,
    /// A short example that fires the rule.
    pub example: &'static str,
}

/// A checker warning that carries a lint name, configurable in `ratio lint`.
#[derive(Debug)]
pub struct CheckerLint {
    pub code: &'static str,
    pub name: &'static str,
    pub summary: &'static str,
}

/// The checker warnings configurable as lints.
pub const CHECKER_LINTS: &[CheckerLint] = &[
    CheckerLint {
        code: "C0031",
        name: "shadowed_binding",
        summary: "a `let` that shadows an earlier binding",
    },
    CheckerLint {
        code: "C0039",
        name: "model_guard",
        summary: "a condition derived from model or tool output is the only guard on an effect",
    },
    CheckerLint {
        code: "C0053",
        name: "model_guard",
        summary: "a trust site guarded only by conditions derived from model or tool output",
    },
    CheckerLint {
        code: "C0063",
        name: "obligation_guard",
        summary: "in a package with an obligation, a gate decided by a constant, a closure                   capturing one, or a model call",
    },
];

/// The lint rule `name_or_code` names (a lint name, or a `W` code).
#[must_use]
pub fn rule(name_or_code: &str) -> Option<&'static Rule> {
    RULES
        .iter()
        .find(|r| r.name == name_or_code || r.code == name_or_code)
}

/// The checker lint `name_or_code` names, if any (a name matches its first code).
#[must_use]
pub fn checker_lint(name_or_code: &str) -> Option<&'static CheckerLint> {
    CHECKER_LINTS
        .iter()
        .find(|c| c.name == name_or_code || c.code == name_or_code)
}

/// Whether `name` is a lint name of either kind.
#[must_use]
pub fn is_lint_name(name: &str) -> bool {
    RULES.iter().any(|r| r.name == name) || CHECKER_LINTS.iter().any(|c| c.name == name)
}

macro_rules! rules {
    ($(($code:literal, $name:literal, $level:ident, $needs:ident, $fix:ident, $nearest:expr, $relation:literal, $summary:literal, $docs:literal, $example:literal),)*) => {
        /// Every registered rule, in code order.
        pub const RULES: &[Rule] = &[
            $(Rule {
                code: $code,
                name: $name,
                level: Level::$level,
                needs: Needs::$needs,
                fix: FixKind::$fix,
                nearest_c: $nearest,
                relation: $relation,
                summary: $summary,
                docs: $docs,
                example: $example,
            },)*
        ];
    };
}

rules! {
    ("W0001", "naming_case", Info, Syntax, None, None, "none",
     "an identifier that does not follow the naming convention",
     "Types and enums are UpperCamel. Functions, harnesses, prompts, parameters and local bindings are snake_case. A variant with a payload starts with a capital letter. Never fixed: a name may be a JSON key or a tool's schema.",
     "fn FetchPage() { }"),
    ("W0002", "missing_doc", Info, Syntax, None, None, "none",
     "a `pub` item with no documentation comment",
     "A `pub` harness, function, type, enum or prompt should have a `///` comment. For a `pub` harness it becomes the description a model sees.",
     "pub fn area() { }"),
    ("W0003", "needless_return", Warn, Syntax, Safe, None, "none",
     "`return e` as the last statement of a function or harness body",
     "The last expression of a body is its value, so a closing `return` says nothing.",
     "fn one() -> Int { return 1 }"),
    ("W0004", "bool_literal_compare", Warn, Syntax, Safe, None, "none",
     "a comparison of a `Bool` with `true` or `false`",
     "`x == true` is `x`, and `x == false` is `not x`. Only a value of type `Bool` is reported: an optional `Bool` compared with `true` means something else.",
     "if ok == true { }"),
    ("W0005", "deep_nesting", Info, Syntax, None, None, "none",
     "blocks nested more than the configured depth",
     "A block nested deeper than the option `max_depth` (default 6) inside one item is reported once, where it first goes too deep.",
     "if a { if b { if c { } } }"),
    ("W0006", "redundant_else", Info, Syntax, None, None, "none",
     "an `else` after a branch that always leaves",
     "When the `then` branch ends in `return`, `break`, `continue` or `raise`, the code in the `else` can follow the `if` instead. Reported only for an `if` whose value is not used.",
     "if bad { return 1 } else { work() }"),
    ("W0010", "unused_import", Warn, Names, Safe, None, "none",
     "an import whose name is never used",
     "An import (or a name in its list) that nothing in the module mentions. A method call `x.f()` or a stage `|> .f()` counts as mentioning `f`. Removing it changes the package's IR hash.",
     "import std:debate"),
    ("W0011", "unused_binding", Warn, Names, None, None, "none",
     "a binding that is never read",
     "A `let`, `var` or pattern variable that nothing reads. A name starting with `_` is exempt. A `var` that is only assigned is never read.",
     "let spare = compute()"),
    ("W0012", "unused_param", Info, Names, None, None, "none",
     "a parameter of a private function that is never read",
     "Never reported for a harness or a `pub` function: their parameter names are the interface.",
     "fn f(x: Int, spare: Int) -> Int { x }"),
    ("W0013", "unused_item", Warn, Names, None, None, "none",
     "a private item that nothing names",
     "A private function, constant, type, enum or prompt no other code mentions. A method call `x.f()` or a stage `|> .f()` counts as mentioning `f`. Anything `pub`, a harness, a `test`, a `state` declaration, any item with an attribute other than `@allow` and a name starting with `_` is exempt.",
     "fn helper() { }"),
    ("W0014", "var_never_assigned", Info, Names, None, None, "none",
     "a `var` that is never assigned after its declaration",
     "A `var` that nothing assigns can be a `let`.",
     "var x = 1"),
    ("W0101", "unreachable_code", Warn, Syntax, None, Some("C0021"), "none",
     "a statement after `return`, `break`, `continue` or `raise`",
     "The statement can never run.",
     "return 1\nlog(\"never\")"),
    ("W0102", "constant_condition", Warn, Syntax, None, None, "none",
     "an `if` or `while` whose condition is a constant, or a `match` on a literal",
     "`if true`, `if false`, `while false`, and a `match` whose scrutinee is a literal.",
     "if true { work() }"),
    ("W0103", "identical_branches", Warn, Syntax, None, None, "none",
     "both branches of an `if` are the same, or a name is compared with itself",
     "The two blocks of an `if` have the same text, or `a == a`, `a != a`, `a and a`, `a or a` with a plain name. On a `Float` or `Float?`, `a != a` and `a == a` are the test for `NaN` and are not reported.",
     "if c { work() } else { work() }"),
    ("W0105", "empty_catch", Warn, Syntax, None, None, "none",
     "a `catch` whose handler does nothing",
     "The handler is an empty block `{}`, so errors are silently dropped.",
     "try { work() } catch e { }"),
    ("W0107", "unbounded_loop", Warn, Syntax, None, None, "none",
     "a `loop` with no way out",
     "No `break`, `return`, `raise` or `?` appears in the loop: it runs until a step limit stops it.",
     "loop { poll() }"),
    ("W0109", "respawn_unfinished", Warn, Syntax, None, None, "none",
     "an agent started again on the brief of a task that stopped unfinished",
     "A report's `unfinished` says the agent stopped at its step cap with work left. Its conversation is kept, so `agents.resume(report.task, text)` continues it; a second spawn or delegation of the same brief starts from nothing and leaves two agents on one task. Reported where a condition on `unfinished` leads to a start of the same brief, followed by name within one item.",
     "if r.unfinished ?? false { agents.spawn(brief) }"),
    ("W0110", "turn_not_appended", Warn, Types, None, None, "none",
     "an entry on the main conversation that never appends its turn",
     "A `@turn` or `@task` entry with `context: main` calls `context.append_turn` or `context.append_task` once before its first model call. Without it the model has neither the manifest nor the message, and a section policy has nothing to assemble. The rule follows calls within the file; an entry that hands a conversation to another module is not reported.",
     "@turn pub harness turn(turn: Turn) -> Reply with { context: main } { }"),
    ("W0201", "model_stated_gate", Warn, Derived, None, None, "none",
     "a model-stated value decides an acceptance gate",
     "A model-stated value flows into an acceptance decision. Route the quantity through `think.formalise` or add `@allow(model_stated_gate)` and give the reason in a nearby `///` comment. The enclosing item's `@allow(model_guard)` also silences this lint.",
     "{ ok: think.confidence(question, answer).value > 0.5 }"),
    ("W0202", "trust_reason_trivial", Warn, Syntax, None, Some("C0042"), "none",
     "a `because:` that gives no reason",
     "`trust`, `as_task` and `declassify` take a reason that is logged and shown to the user. A literal reason shorter than 8 characters, or the same literal at another site in the file, is not one.",
     "trust(x, because: \"ok\")"),
    ("W0203", "unpinned_import", Info, Syntax, None, None, "none",
     "a `plugin:` or `user:` import with no version range",
     "Add a range such as `@\"^1\"`, so an update cannot change what the import means unnoticed.",
     "import plugin:acme/review"),
    ("W0901", "unused_suppression", Warn, Syntax, Safe, None, "none",
     "an `@allow` argument that silenced nothing",
     "A lint name in `@allow(...)` on an item where that lint found nothing. Only lint rules of this tool are checked; a checker lint such as `model_guard` is not.",
     "@allow(needless_return)\nfn f() { }"),
    ("W0902", "too_many_findings", Info, Syntax, None, None, "none",
     "the per-file finding cap was reached",
     "At most 1000 findings are kept for a file; later ones are dropped.",
     ""),
    ("W0903", "budget_spent", Warn, Syntax, None, None, "none",
     "the per-file work budget ran out",
     "Some lint checks for the file were incomplete.",
     ""),
}
