//! Diagnostics of the type checker: the `C` series (chapter 10, proposed).

use std::fmt;

use ratio_names::ModuleId;
use ratio_syntax::Span;

macro_rules! codes {
    ($($(#[$doc:meta])* $name:ident => $text:literal,)*) => {
        /// The diagnostic codes of the type checker (`C`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Code { $($(#[$doc])* $name,)* }

        impl Code {
            /// Every code, in numeric order.
            pub const ALL: &'static [Code] = &[$(Code::$name,)*];

            /// The code as written in diagnostics and conformance files (`C0001`).
            #[must_use]
            pub const fn as_str(self) -> &'static str {
                match self { $(Code::$name => $text,)* }
            }
        }
    };
}

codes! {
    /// A name that is no local, item, import or prelude name, or a type or module used as a
    /// value.
    UnknownName => "C0001",
    /// A type name that resolves to no type.
    UnknownType => "C0002",
    /// Type arguments that do not fit a type: the wrong number, or some on a type that takes
    /// none.
    TypeArity => "C0003",
    /// A value whose type is not a subtype of the type expected where it stands.
    Mismatch => "C0004",
    /// No such field, module member or method.
    NoMember => "C0005",
    /// A record literal or pattern whose fields do not match the record type (missing, extra or
    /// repeated fields).
    RecordFields => "C0006",
    /// An unknown variant, or a variant literal whose fields do not match its payload.
    UnknownVariant => "C0007",
    /// A bare variant name that several enums in scope define.
    AmbiguousVariant => "C0008",
    /// A `match` that is not exhaustive.
    NonExhaustive => "C0009",
    /// A refutable pattern where an irrefutable one is needed (`let`, `for`, parameters).
    Refutable => "C0010",
    /// A pattern that cannot match a value of the type it is matched against.
    PatternMismatch => "C0011",
    /// Arguments that do not fit the parameters: too many or too few, an unknown or repeated
    /// name.
    Arguments => "C0012",
    /// A call of something that is not a function or harness.
    NotCallable => "C0013",
    /// A type parameter or closure parameter whose type cannot be inferred.
    CannotInfer => "C0014",
    /// Type arguments (a turbofish) that do not fit the function's type parameters, or that do
    /// not satisfy a parameter's bound.
    TypeArguments => "C0015",
    /// A call that makes effects in a constant expression (`const`, `state`, harness
    /// configuration).
    EffectInConstant => "C0016",
    /// A constant whose value depends on itself.
    ConstantCycle => "C0017",
    /// A type alias that refers to itself.
    RecursiveAlias => "C0018",
    /// An assignment to something that is not a `var`, or to a `var` a closure captured.
    NotAssignable => "C0019",
    /// Branches or elements with no common supertype.
    NoCommonType => "C0020",
    /// `return`, `break` or `continue` outside a function or loop, or `break` with a value
    /// outside `loop`.
    MisplacedJump => "C0021",
    /// A type deeper than the limit, aliases or constants nested deeper than the limit, or a
    /// check that ran out of its work budget.
    TooComplex => "C0022",
    /// A `match` too large to check for exhaustiveness within the bound.
    MatchTooComplex => "C0023",
    /// A harness without a return type.
    HarnessReturn => "C0024",
    /// A call override (`f(x) with { … }`) on a call whose callee is not a harness.
    OverrideNotHarness => "C0025",
    /// An operator applied to operands it does not take.
    Operator => "C0026",
    /// A map whose key type is not `Str`, `Untrusted<Str>`, `Int`, `Bool` or a unit-only enum.
    MapKey => "C0027",
    /// A tuple with more than eight elements.
    TupleArity => "C0028",
    /// A member of another module that is not `pub`.
    Private => "C0029",
    /// A name declared twice: a variant, field, parameter or type parameter, or a name bound
    /// twice in one pattern.
    Duplicate => "C0030",
    /// A warning: a `let` that shadows an earlier binding (lint `shadowed_binding`).
    ShadowedBinding => "C0031",
    /// A warning: a local binding that shadows a standard-library module.
    ShadowsModule => "C0032",
    /// Type parameters on an enum: only functions and type aliases are generic (the built-in
    /// `Result<T>` is the exception).
    GenericEnum => "C0033",
    /// A built-in the checker has no signature for yet (stages 7 to 12 extend the table).
    NoSignature => "C0034",
    /// Untrusted text (or a value holding it, or an untrusted prompt) where trusted text is
    /// required: an instruction position, a `task` section (which takes a `Brief`), or any
    /// position whose type is trusted (chapter 03, "Sinks").
    Untrusted => "C0035",
    /// `trust`, `as_task` or `declassify` at a type that is or contains a type parameter, or a
    /// built-in that may only be called (`trust`, `as_task`, `declassify`, `session.ask`,
    /// `meta.harness`) used as a function value (chapter 03, "Conversion"; chapter 06,
    /// conventions).
    NotMonomorphic => "C0036",
    /// A value whose secrecy label is known statically (`Secret<T>`) where an unlabelled value
    /// is required, including the arguments of the secrecy sinks (chapter 03, "Secrecy").
    Secret => "C0037",
    /// A type that must be schema-able is not, or a schema attribute that does not fit its
    /// field (chapter 03, "Types are schemas").
    NotSchemaable => "C0038",
    /// A warning: a condition derived from an untrusted value is the only guard on an effect
    /// that writes, runs a command, delegates, reaches the network or runs a tool a model chose
    /// (lint `model_guard`, chapter 03, "What the guarantee covers").
    ModelGuard => "C0039",
    /// `state.set`, `state.update` or `state.reset` inside a concurrent branch (`par`, `race`,
    /// `par_map`, `par_map_settled`, `par_fold`) or `par_fold`'s `step`, directly or in a
    /// function or harness called there (chapter 03, "Branch restrictions").
    BranchStateWrite => "C0040",
    /// An effect in `model.stream`'s `until` (directly, or through a function or harness called
    /// there), or in its `on_text` other than `session.stream` and logging (chapter 06, `model`;
    /// stage 12).
    EffectfulCallback => "C0041",
    /// A `trust`, `as_task` or `declassify` site in an authored package, or in a module it
    /// imports (reported at the import), chapter 07's authored rules.
    AuthoredTrustSite => "C0042",
    /// `@turn` on a harness of an authored package, a declared `context` other than `fresh`,
    /// `fork` or `none` on one that is not a `@task` entry, or `context.main()` anywhere in an
    /// authored package but a `@task` entry's own body (chapter 07, authored rules: the main
    /// conversation is a `@turn`'s or a task's own).
    AuthoredTurn => "C0043",
    /// A `pub` harness of an authored package, not an entry, with a parameter type that holds
    /// trusted text (`Str`, `UserText`, `Brief`, `TrustedPrompt`) anywhere: not runnable by
    /// models (chapter 07, "Harnesses reached by models").
    NotRunnableByModels => "C0044",
    /// `meta.harness::<H>` whose result type holds trusted text where the harness loaded may
    /// be authored (an `authored:` name, or a computed one) or the caller is authored: an
    /// authored harness's result reaches its caller as deep-`Untrusted<R>` (chapter 07).
    AuthoredResult => "C0045",
    /// `system_append` outside a harness's declared configuration that sets `context: main`
    /// (the configuration of an entry's own frame), or beside `system` there (chapter 04,
    /// `context: main`; a proposed erratum).
    SystemAppend => "C0046",
    /// A spread (`..base`) in a configuration record (a harness's declared `with { … }`, a call
    /// override, a `with` block) or in a record literal built as a `ToolSet`: what it would
    /// bring in, a narrower `budget` or `sees` or the tools, is not part of the record built,
    /// so it is refused rather than dropped (chapter 04, "The configuration record").
    ConfigSpread => "C0047",
    /// `e?` where `e` is not a `Result` (on an option: `x ?? d` or `x.ok_or(err)?`).
    PropagateNotResult => "C0048",
    /// A bind of a chain block whose source is not a `Result` or an option, or not of the kind
    /// of the first bind, or a chain block without a final value.
    ChainKind => "C0049",
    /// A value of a chain block's kind dropped (a `Result` in a `Result` chain, an option in an
    /// option chain), or a `Result` chain's final value that is itself a `Result`.
    ChainValueDropped => "C0050",
    /// A warning: `x<-y` (a comparison) in a block nested in a `do` block, where it cannot bind.
    BindNotAtTop => "C0051",
    /// An internal built-in named in source: `list.comprehend` (what comprehensions lower to),
    /// `model.prioritize_inline` (no built-in: what a section's `priority` clause lowers to is
    /// an unmarked `include` of `model.prioritize`), or `maybe.unwrap_or` other than called (it
    /// is `x ?? d`).
    InternalBuiltin => "C0052",
    /// A warning: a trust site (`trust`, `as_task`, `declassify`) whose only guards are
    /// conditions derived from model or tool output, such as a model's confidence (lint
    /// `model_guard`).
    ModelTrust => "C0053",
    /// A `Quote` where nothing can check one: a type holding it decoded from JSON
    /// (`json.decode`), in a package's `state`, an entry's parameter or result, a `cached`,
    /// `memo` or `once` value, or built by a spread of a `Quote` (chapter 03, `Quote`).
    QuoteUnchecked => "C0054",
    /// A `Quote` in the result type of a call that has no evidence to check it against
    /// (`model.chat_as`, `think.steps`; chapter 05, "Quoted fields").
    QuoteNoEvidence => "C0055",
    /// A `Verified` where nothing can check one: spread with `..`, a package's `state`, an entry's
    /// parameter or result, or the value of `cached`, `memo` or `once` (chapter 03, `Verified`).
    VerifiedUnminted => "C0056",
    /// A `Computed` where nothing can check one: a type holding it in `json.decode`, a model's
    /// reply type, a package's `state`, an entry's parameter or result, or the value of
    /// `cached`, `memo` or `once`; spread with `..`; or a generic function that may reach one of
    /// these, instantiated at a type holding one (chapter 03, `Computed`).
    ComputedUnminted => "C0057",
    /// A value a model or another agent stated as an input of a formal evaluation: an operand,
    /// the haystack of a `Quote` operand, an element of `consts`, the `object` of `formal.eval`,
    /// or `via`; an argument for a parameter that reaches one; a function with such a parameter
    /// named as a value (chapter 03, *Stated values*).
    StatedInput => "C0058",
    /// A `priority` clause on a section that is never trimmed (`system`, `instruct`, `task`,
    /// `format`, `steps`, `note`), or whose value is a literal outside 1 to 9 (chapter 05,
    /// "Fitting a prompt"). The number is a placeholder that root assigns at merge.
    PriorityClause => "C0059",
    /// A `tool` declaration a model cannot be offered (R-HL/S1, chapter 06, *Ratio tools*): not
    /// `pub`, an entry (`@turn`, `@task`), a parameter whose type holds
    /// trusted text, a secret or a `Quote` or has no JSON form, a result with no JSON form or
    /// holding a secret, a name (`ratio__<package>__<tool>`) over 64 bytes, or a name another
    /// tool of the program has.
    ToolDecl => "C0060",
    /// A malformed obligation or obligation attribute (R-HL/R6, chapter 07, *Obligations and
    /// invariants*): an unknown effect kind, a check that is no `Bool` function or harness of
    /// the module, a pinned argument that is no name, field path or literal, an arity that does
    /// not match, `dominates` naming no `@invariant` function, `pub` or attributes on the
    /// obligation, a misplaced `@invariant`, or an `@exempt` naming no obligation's check.
    ObligationDecl => "C0061",
    /// An effect site of an obligation's kinds that no gate of its check dominates (deleted,
    /// reordered, other arguments, a result ignored, a name rebound before the effect), or a
    /// check written inside a `try` body (R-HL/R6).
    ObligationUnmet => "C0062",
    /// Warning, in a package with an obligation or an invariant: a gate (a skip, a `raise`, a
    /// `tools.refuse`, an effect) decided by a constant, a closure capturing one, or a model call
    /// (lint `obligation_guard`, R-HL/R6).
    ObligationGuard => "C0063",
    /// A `canary` that is not a plain, non-empty string, or a package with an evolvable knob or a
    /// slot and no canary (R-HL/R6).
    Canary => "C0064",
    /// A built-in a file written in the Lite dialect (`meta { dialect: lite }`) may not use, or
    /// a `dialect` value that is neither `lite` nor `full` (R-HL/S10A, chapter 02,
    /// "Dialects").
    Dialect => "C0065",
    /// An effect class other than `model` (`effects: x`), or a `fn` or harness declared
    /// `effects: model` whose body makes an effect outside the class: directly, through a
    /// function, prompt or harness it uses, by calling a harness value, or by taking a
    /// parameter that holds a function or a harness (chapter 03, "Effect classes";
    /// R-RT/EFFECT).
    EffectClass => "C0066",
    /// An invalid tunable range, default or declaration.
    Tune => "C0067",
    /// An invalid delegation slot or protocol contract (R-HL/R3).
    Slot => "C0068",
    /// A `model.loop` whose `max_steps` is or may be `none` (no step cap) with neither a `guard`
    /// nor a `budget` written on a frame that encloses it in the text (chapter 06, `model`).
    LoopBound => "C0069",
    /// A section policy (`context { … }`, the configuration field `sections`) that is not an
    /// entry's own with `context: main`, leaves out `manifest` or `turn`, names a section twice,
    /// caps the memories below 0, or takes an order that is not one of its own sections
    /// (chapter 04, "Section policies").
    ContextPolicy => "C0070",
    /// `model.generate_watched`'s `nudge` that is not a string literal without interpolation or a
    /// declared `const`, or the built-in named as a value, where no `nudge` can be read
    /// (chapter 05, "The loop watch").
    LoopNudge => "C0071",
    /// A scripting built-in of the testing host (`eval.script_model`, `eval.script_tool`,
    /// `eval.script_agent`, `eval.agent_calls`) named outside a `test` block (chapter 06,
    /// `eval`, "Scripting the host in tests").
    TestOnly => "C0072",
}

impl Code {
    /// Whether the code is a warning; every other code is an error.
    #[must_use]
    pub const fn is_warning(self) -> bool {
        matches!(
            self,
            Code::ShadowedBinding
                | Code::ShadowsModule
                | Code::ModelGuard
                | Code::BindNotAtTop
                | Code::ModelTrust
                | Code::ObligationGuard
        )
    }

    /// The code spelled `text`, if there is one.
    #[must_use]
    pub fn from_code(text: &str) -> Option<Code> {
        Code::ALL.iter().copied().find(|code| code.as_str() == text)
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A problem the checker found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: Code,
    pub message: String,
    /// The module and the span it was found at.
    pub module: ModuleId,
    pub span: Span,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let level = if self.code.is_warning() {
            "warning"
        } else {
            "error"
        };
        write!(
            f,
            "{}:{}: {level}[{}]: {}",
            self.span.line, self.span.col, self.code, self.message
        )
    }
}
