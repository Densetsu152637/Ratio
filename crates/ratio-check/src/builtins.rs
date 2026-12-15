//! The built-in names the checker knows: the primitive types, the shared types of chapter 06
//! (declared in Ratio, `std/prelude.ratio`), and a declarative table of built-in function
//! signatures, one Ratio source per standard module.
//!
//! The table is written in Ratio itself: each module is a list of `fn` declarations with empty
//! bodies, `@pure` on those whose Needs column is `pure`. A function without `@pure` counts as
//! making effects, so a signature added without the attribute fails closed (it is refused in
//! constants, and counts as an effect of an unknown kind). Two type-parameter names are bounds,
//! as in chapter 06: `S` stands for any text (`Str` or `Untrusted<Str>`) and `Num` for `Int`,
//! `Float`, `Duration` or `Money`; a third, `Countable`, for text, a `Prompt` or a
//! `Conversation` (`model.count_tokens`, chapter 06's `Countable`); a fourth, `P`, for a `Prompt`
//! or a `TrustedPrompt`, which the result keeps (`model.prioritize`). Default values are written for the reader only; the checker
//! uses only whether a parameter has one.
//!
//! Further attributes say what stage 5 needs to know ([`Traits`]): `@audited(kind)` marks the
//! three trust conversions, `@effect(kind)` and `@tool(name)` what a built-in does (for the
//! guarded-effect lint and `harnesses.check`'s summary), `@secrecy_sink` the built-ins no
//! statically secret value may reach, `@schema(T)` type parameters that must be schema-able,
//! `@user` built-ins whose result is the person's answer, `@secret_answers` `session.ask`,
//! `@loads` `meta.harness`, `@setting_key` `meta.setting`, `@one_of(a, b)` optional parameters of which a call must give at least one (`model.cascade`), `@state` the `state` built-ins (whose type parameter is the package's
//! declared `state` type, never inferred or given), and `@local` effectful built-ins that keep
//! their arguments on the machine (not secrecy sinks; every `@local` entry is reviewed against
//! the rule on `Traits::local`). A name that is a keyword in Ratio (`harness`, `loop`,
//! `prompt`) is written with a trailing `_` (`harness_`), which the checker drops, since a
//! declaration cannot be called by a keyword. A parameter so written can be passed only by
//! position, as chapter 06 says.
//!
//! An optional callback is `fn(A) -> B = none` (chapter 06's convention): it may be passed or
//! left out, not passed as `none`.
//!
//! A type parameter that only parameters left to their defaults mention (`log.info("done")`'s
//! `data: T?`) is `()` at that call: no value comes from it and none goes to it.
//!
//! The table holds, from stage 7, every `text` and `re` built-in and, from stage C, every
//! built-in of `agents`, `context`, `control` (with `log`, `trace` and `state`), `eval`,
//! `memory`, `meta`, `model`, `session`, `think`, `tools`, `rand` and `time` (stage 10's frames
//! block below adds `question` and `meta`'s frame readers), and, from stage 8, every built-in of
//! `json`, `list` and `map`. Stage 9 completes `math` to `codec`; `conformance/builtins.txt`
//! (generated from chapter 06) is the list, and `tests/signatures.rs` checks the table against
//! it.

use crate::analysis::Effects;
use crate::types::{Bound, Handle, TypeId};

/// The shared types, in scope in every file behind the file's own names.
pub(crate) const PRELUDE: &str = include_str!("std/prelude.ratio");

mod modules;

pub(crate) use modules::MODULES;

/// The conversions chapter 03 audits ("Conversion"): each call is a trust site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum TrustKind {
    /// `trust(x, because:)`: untrusted to trusted.
    Trust,
    /// `as_task(x, because:)`: untrusted text to a `Brief`.
    AsTask,
    /// `declassify(x, because:)`: removes a secrecy label.
    Declassify,
}

impl TrustKind {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            TrustKind::Trust => "trust",
            TrustKind::AsTask => "as_task",
            TrustKind::Declassify => "declassify",
        }
    }
}

/// What a built-in's attributes in the table say about it, beyond its signature. User
/// declarations have the default (nothing).
#[derive(Clone, Debug, Default)]
#[allow(clippy::struct_excessive_bools, reason = "independent attributes")]
pub(crate) struct Traits {
    /// `@audited(kind)`: a trust site.
    pub(crate) audited: Option<TrustKind>,
    /// `@user`: its result is the person's answer, not model or tool output (for the
    /// guarded-effect lint).
    pub(crate) user: bool,
    /// `@effect(kind)`: the kinds of effect it makes; a built-in without `@pure` or
    /// `@effect` makes effects of an unknown kind ([`Effects::OTHER`]).
    pub(crate) effects: Effects,
    /// `@tool(name)`: the tools it runs.
    pub(crate) tools: Vec<String>,
    /// `@secrecy_sink`: no argument may hold a statically secret value (chapter 03's secrecy
    /// sinks), whatever its parameter's type.
    pub(crate) secrecy_sink: bool,
    /// `@schema(T)`: these type parameters must be schema-able.
    pub(crate) schema: Vec<String>,
    /// `@secret_answers`: `session.ask`, whose answers are `Secret` unless every question is
    /// written out without `secret: true`.
    pub(crate) secret_answers: bool,
    /// `@loads`: `meta.harness`, which loads a harness by name.
    pub(crate) loads: bool,
    /// `@local`: its effects keep its arguments on the machine, so it is no secrecy sink.
    ///
    /// Review every use of `@local` in the table against this: a `@local` built-in must not
    /// hand any argument (or anything computed from one) to a model, the network, a command,
    /// another agent, or persisted or published state (files, memory, events, the journal
    /// beyond a digest). Marking such a built-in `@local` would let a statically secret value
    /// reach it through a generic function unrefused.
    pub(crate) local: bool,
    /// `@state`: `state.get`, `set`, `update` and `reset`, whose type parameter is the package's
    /// declared `state` type, fixed at each call (chapter 03, "Persistent state").
    pub(crate) state: bool,
    /// `@setting_key`: `meta.setting`, whose first argument, when written as a literal, must be
    /// a setting key ([`is_setting_key`]); any other key is refused when the call runs.
    pub(crate) setting_key: bool,
    /// `@one_of(a, b)`: at least one of these optional parameters must be given at the call
    /// (`model.cascade`'s `accept` and `min_confidence`); a call that leaves out every one is
    /// refused (`C0012`).
    pub(crate) one_of: Vec<String>,
}

/// The longest setting key, in characters (chapter 06, `meta.setting`).
pub const SETTING_KEY_MAX: usize = 64;

/// The longest setting value the engine accepts from a host, in bytes (4 KiB): a longer answer
/// raises `Invalid`.
pub const SETTING_VALUE_MAX: usize = 4096;

/// Whether `key` is a setting key: an identifier of ASCII letters, digits and `_`, one to
/// [`SETTING_KEY_MAX`] characters.
#[must_use]
pub fn is_setting_key(key: &str) -> bool {
    (1..=SETTING_KEY_MAX).contains(&key.len())
        && key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Traits {
    /// The traits the attributes of a built-in declaration give; an attribute the table does
    /// not define (a bug in the table) is pushed to `internal`.
    pub(crate) fn of(attrs: &[ratio_syntax::ast::Attribute], internal: &mut Vec<String>) -> Self {
        let mut t = Traits::default();
        let mut pure = false;
        for a in attrs {
            let words: Vec<String> = a
                .args
                .iter()
                .flatten()
                .filter_map(|arg| word(&arg.value))
                .collect();
            match (a.name.name.as_str(), words.as_slice()) {
                ("pure", []) => pure = true,
                ("user", []) => t.user = true,
                ("secrecy_sink", []) => t.secrecy_sink = true,
                ("secret_answers", []) => t.secret_answers = true,
                ("loads", []) => t.loads = true,
                ("local", []) => t.local = true,
                ("state", []) => t.state = true,
                ("setting_key", []) => t.setting_key = true,
                ("audited", [kind]) => {
                    t.audited = match kind.as_str() {
                        "trust" => Some(TrustKind::Trust),
                        "as_task" => Some(TrustKind::AsTask),
                        "declassify" => Some(TrustKind::Declassify),
                        _ => {
                            internal.push(format!("unknown audited kind `{kind}`"));
                            None
                        }
                    };
                }
                ("effect", [kind]) => match Effects::named(kind) {
                    Some(e) => t.effects = t.effects.union(e),
                    None => internal.push(format!("unknown effect kind `{kind}`")),
                },
                ("tool", [name]) => t.tools.push(name.clone()),
                ("schema", names) if !names.is_empty() => t.schema.extend(names.iter().cloned()),
                ("one_of", names) if names.len() >= 2 => t.one_of.extend(names.iter().cloned()),
                (other, _) => internal.push(format!("unknown built-in attribute `@{other}`")),
            }
        }
        if !pure && t.effects.is_empty() {
            t.effects = Effects::OTHER;
        }
        if t.secrecy_sink || (!pure && !t.local) {
            t.effects = t.effects.union(Effects::SINK);
        }
        t
    }

    /// Why the built-in may not be used as a function value, if it may not: every rule its
    /// attributes impose must also hold for a value, and these are enforced only where it is
    /// called (the call's arguments, its literal name, its written questions, its type
    /// arguments at a generic secrecy sink). `None` when every rule also holds for a value:
    /// effects, tools and purity count where a value is named, `@user` only relaxes the lint,
    /// a secrecy sink without type parameters refuses secrets by its parameter types, and
    /// `@schema(T)` is checked where the value is named.
    pub(crate) fn value_refusal(&self, generic: bool) -> Option<&'static str> {
        if self.audited.is_some() {
            Some("each call is an audited trust site at one known type")
        } else if self.loads {
            Some("each load must be listed by the name it is called with")
        } else if self.setting_key {
            Some("a literal key is checked at each call")
        } else if self.state {
            Some("its type is the package's declared `state` type, fixed at each call")
        } else if self.secret_answers {
            Some("its answers are labelled from the questions written at the call")
        } else if self.secrecy_sink && generic {
            Some("it is a secrecy sink with type parameters, checked at each call")
        } else {
            None
        }
    }
}

/// The words of every `@name(…)` attribute among `attrs`.
pub(crate) fn attr_words(attrs: &[ratio_syntax::ast::Attribute], name: &str) -> Vec<String> {
    attrs
        .iter()
        .filter(|a| a.name.name == name)
        .flat_map(|a| a.args.iter().flatten().filter_map(|arg| word(&arg.value)))
        .collect()
}

/// An attribute argument as a word: a name, or a string literal without interpolations.
fn word(e: &ratio_syntax::ast::Expr) -> Option<String> {
    use ratio_syntax::ast::{ExprKind, Lit, StrPart};
    match &e.kind {
        ExprKind::Name(id) => Some(id.name.clone()),
        ExprKind::Lit(Lit::Str(s)) => {
            let mut out = String::new();
            for part in &s.parts {
                match part {
                    StrPart::Text(x) => out.push_str(x),
                    StrPart::Interp { .. } => return None,
                }
            }
            Some(out)
        }
        _ => None,
    }
}

/// A built-in's name as the table spells it, without the trailing `_` of a keyword.
pub(crate) fn builtin_name(name: &str) -> &str {
    name.strip_suffix('_').unwrap_or(name)
}

/// The module a method call on a value of a type looks in first (chapter 03, "Modules and
/// imports": `x.f(a)` resolves to the module of `x`'s type first).
pub(crate) fn method_module(types: &crate::types::Types, t: TypeId) -> Option<&'static str> {
    use crate::types::Ty;
    match types.get(t) {
        Ty::Str | Ty::UserText | Ty::Brief | Ty::UntrustedStr => Some("text"),
        Ty::List(_) => Some("list"),
        Ty::Map(..) => Some("map"),
        Ty::Json => Some("json"),
        Ty::Int | Ty::Float | Ty::Duration | Ty::Money => Some("math"),
        // `x.map(f)` on an option is `maybe.map`; `x?.map(f)` keeps its optional-chaining
        // meaning (its receiver is the present value).
        Ty::Option(_) => Some("maybe"),
        // A `Result<T>` (the prelude's generic enum; programs cannot declare one).
        Ty::Enum(id, args) if args.len() == 1 && types.enum_def(*id).name == "Result" => {
            Some("either")
        }
        _ => None,
    }
}

/// The bound a built-in's type parameter has by its name.
pub(crate) fn bound(name: &str) -> Bound {
    match name {
        "S" => Bound::Text,
        "Num" => Bound::Num,
        "Countable" => Bound::Countable,
        "P" => Bound::Prompt,
        "Operands" => Bound::Operands,
        _ => Bound::None,
    }
}

/// A primitive type name: what it is and how many type arguments it takes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Primitive {
    Plain(TypeId),
    Handle(Handle),
    /// `Map<K, V>`.
    Map,
    /// `Untrusted<T>`.
    Untrusted,
    /// `Secret<T>`.
    Secret,
    /// `Task<T>`, the handle (the shared record is `TaskInput`).
    Task,
    /// `Computed<T>`: a value an evaluator computed (chapter 03).
    Computed,
}

impl Primitive {
    pub(crate) fn arity(self) -> usize {
        match self {
            Primitive::Plain(_) | Primitive::Handle(_) => 0,
            Primitive::Untrusted | Primitive::Secret | Primitive::Task | Primitive::Computed => 1,
            Primitive::Map => 2,
        }
    }
}

/// The primitive type called `name`.
pub(crate) fn primitive(name: &str) -> Option<Primitive> {
    let plain = match name {
        "Never" => TypeId::NEVER,
        "Bool" => TypeId::BOOL,
        "Int" => TypeId::INT,
        "Float" => TypeId::FLOAT,
        "Duration" => TypeId::DURATION,
        "Money" => TypeId::MONEY,
        "Str" => TypeId::STR,
        "UserText" => TypeId::USER_TEXT,
        "Brief" => TypeId::BRIEF,
        "Json" => TypeId::JSON,
        "Image" => TypeId::IMAGE,
        "Quote" => TypeId::QUOTE,
        "Verified" => TypeId::VERIFIED,
        "Prompt" => TypeId::PROMPT,
        "TrustedPrompt" => TypeId::TRUSTED_PROMPT,
        "Transcript" => TypeId::TRANSCRIPT,
        "ToolName" => TypeId::TOOL_NAME,
        "ToolSet" => TypeId::TOOL_SET,
        "Map" => return Some(Primitive::Map),
        "Untrusted" => return Some(Primitive::Untrusted),
        "Secret" => return Some(Primitive::Secret),
        "Task" => return Some(Primitive::Task),
        "Computed" => return Some(Primitive::Computed),
        _ => {
            return Handle::ALL
                .iter()
                .find(|h| h.name() == name)
                .map(|h| Primitive::Handle(*h));
        }
    };
    Some(Primitive::Plain(plain))
}

// ---- frames (stage 10) ----
//
// The frame built-ins and the shared types `meta` reports with. Entries here are merged into the
// module of the same name above (and these types into the prelude), so this block can grow
// without touching the tables other stages extend.

/// The shared types of the frame built-ins (chapter 06, `meta`). Their shapes are provisional:
/// chapter 06 names them without spelling out every field.
pub(crate) const FRAME_PRELUDE: &str = r"
type FrameInfo = {
  name: Untrusted<Str>, title: Untrusted<Str>, depth: Int, path: Untrusted<Str>, model: ModelRef, effort?: Effort,
  mode: PermissionMode, location: Location, attended: Bool, context: ContextMode, tools: Int,
}
type CallerInfo = { name: Untrusted<Str>, site: Site }
type FrameLimits = { budget: Budget, depth: Int, width: Int, heap: Int }
type PermissionView = { mode: PermissionMode, location: Location, paths?: [Str], extra_rules: [Rule], tools: [Str] }
type Rule = { action: RuleAction, rule: Str }
enum RuleAction { deny, ask }
";

/// The frame built-ins, by module. `meta`'s readers answer from the frame alone (`@local`: they
/// send nothing anywhere); they are not `@pure`, since what they return depends on the frame.
pub(crate) const FRAME_MODULES: &[(&str, &str)] = &[
    (
        "control",
        r"
@pure fn question(text: Untrusted<Str>, options: [Untrusted<Str>] = []) -> Error {}
",
    ),
    // The scheduler's constructs (stage 11a). They run their functions concurrently and send
    // nothing anywhere themselves (`@local`); the effects are their functions'. They are effects
    // the host's scheduler runs, so constants and configuration may not use them.
    (
        "control",
        r"
@local fn par<T>(fs: [fn() -> T], limit: Int? = none) -> [T] {}
@local fn race<T>(fs: [fn() -> T]) -> T {}
@local fn par_map<T, U>(xs: [T], f: fn(T) -> U, limit: Int = 4) -> [U] {}
@local fn par_map_settled<T, U>(xs: [T], f: fn(T) -> U, limit: Int = 4) -> [Result<U>] {}
@local fn timeout<T>(d: Duration, f: fn() -> T) -> T {}
",
    ),
    (
        "meta",
        r"
@local fn frame() -> FrameInfo {}
@local fn caller() -> CallerInfo? {}
@local fn depth() -> Int {}
@local fn limits() -> FrameLimits {}
@local fn permissions() -> PermissionView {}
",
    ),
];
