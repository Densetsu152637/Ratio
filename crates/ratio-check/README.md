# ratio-check

Ratio's type checker, with schemas and taint: stages 4 and 5 of the
[implementation plan](../../spec/10-implementation.md).
Hosts do not depend on this crate; they use the [`ratio` facade](../ratio/README.md), which
re-exports it as `ratio::checker` and its entry point as `ratio::check`.

## What it does

`check(&loaded)` takes a package loaded by [`ratio-names`](../ratio-names/README.md) (stage 3)
and checks every module that parsed cleanly. It returns `Checked`: the diagnostics (the `C`
codes below) and, per module, the side tables later stages read. For stage 6's lowering it also names
each enum's declaration (`Checked::enum_items`, by `EnumId`) and each built-in reference
(`Checked::builtin_name`: `list.push`, or a bare `fail`).

```rust
let loaded = ratio::Loader::new(&registry, &builtin).load(&name);
let checked = ratio::check(&loaded);
if checked.is_clean() { /* stage 5 and 6 read checked.tables */ }
```

The rules are chapter 03's ("Types", "Evaluation", "Control flow") and chapter 02's
(disambiguation rules 3, 6 and 10, "Constants"):

- **Types.** Scalars, the text types, `Json`, `Image`, prompts, handles, `T?` (`T??` is `T?`),
  lists, tuples of at most 8, records (structural, fields in name order, `b?: B` reads as `B?`),
  maps (keys `Str`, `Untrusted<Str>`, `Int`, `Bool` or a unit-only enum), nominal enums whose
  payloads are records, function and harness types. Functions and type aliases may be
  generic (`Scored<T>`); harnesses are not, and neither are enums a program declares
  (`C0033`): only built-in enums (`Result<T>`, `Fold<A>`) may be generic. An enum's type
  arguments relate by the variance its payloads give each parameter (computed as a fixpoint;
  `Result<T>` is covariant, and so is `Fold<A>` once its stage adds it to the prelude), never
  covariantly by default.
- **Subtyping** is chapter 03's list: `T <: T?`, `Never <: T`, `T <: Untrusted<T>`,
  `UserText <: Str <: Brief <: Untrusted<Str>`, `TrustedPrompt <: Prompt`, a harness is a
  function, covariant lists, options, tuples, records, map values and tasks, enum arguments by
  their variance, contravariant function parameters. No width subtyping: a record value has exactly its
  declared fields (a required field may stand where an optional one is declared), and a spread
  against a declared type builds the narrower record (`let n: { x: Int } = { ..point }`).
- **Bidirectional local inference.** Each expression is checked with the type expected where
  it stands, when there is one: literals, `none`, closures, records, lists, contextual
  variants and generic calls use it. A generic call binds its type parameters from the
  turbofish, else from the arguments that are not closures, then from the expected type, then
  from the closures, whose parameter types come from what is known by then. A parameter still
  open is an error (`C0014`), never a guess. Once the type arguments are final, every argument
  is checked again against its parameter's final type, so an argument that widened a type
  argument cannot launder an earlier one (`apply(id, web)` with `id: fn(Str) -> Str` and
  `web: Untrusted<Str>` is refused), and binding a variable to a type that contains it fails
  (occurs check). `let` and `var` without an annotation take their
  value's type. There is no global unification.
- **Names.** Locals (block scopes, shadowing warned as `shadowed_binding`), then the module's
  items and imports, then the prelude: the standard modules, `control`'s functions, the
  primitive types and the shared types of chapter 06. `x.f(a)` calls `f` from the module of
  `x`'s type (`text`, `list`, `map`, `json`, `math`), else a function `f` in scope whose first
  parameter accepts `x`; `x |> f(a)` is `f(x, a)`.
- **Contextual variants and tools** (rule 10): where the expected type is an enum, a bare name
  that is not a local and names one of its unit variants is that variant; where it is a
  `ToolName` or `ToolSet`, a bare name is a tool. A string literal where a `ModelRef` is
  expected builds `Named { id }`, and where a `ToolName` is expected names a tool pattern.
  `ContextMode`'s variant `none` is a keyword, so the prelude cannot declare it: the checker
  adds it. Where a `ContextMode` is expected, including the optional field
  `context?: ContextMode` (`with { context: none }`), `none` is that variant; where a
  `ContextMode?` is expected (`let c: ContextMode? = none`), it is the absent value, and a
  pattern names the variant as `ContextMode.none`.
- **Variant literals** (rule 3): `Name { … }` resolves to the expected enum's variant, else to
  the one enum in scope (the module's, then the prelude's) that has it; several is `C0008`.
- **Patterns.** In `match`, `catch`, `if let` and `while let` arms a bare name that is a variant
  of the matched enum is a variant pattern (rule 6). A pattern other than a binding, `_` or
  `none` matched against `T?` matches a present value. `if let p = e` with `e: T?` matches `p`
  against `T`. `let`, `for` and closure parameters need irrefutable patterns (`C0010`).
- **Exhaustiveness** of `match` (guards do not count): Maranget's usefulness algorithm with
  witnesses, so the error names a missing case (`Denied { by: rule, .. }`, `none`, `[_]`).
  It is exponential in the worst case, so it is bounded: every row it builds costs fuel from
  both a budget of 200,000 units per match and the check's own budget, its recursion depth is
  bounded, and a match over the bound is refused (`C0023`) rather than accepted unchecked;
  after one refusal the remaining matches are not checked (the package is refused already). Rows are grouped by their first
  constructor, so a match of thousands of arms over an enum of thousands of variants stays
  linear.
- **Constants** (chapter 02, "Constants"; chapter 04, "Where configuration is evaluated"). A
  `const` initialiser, a `state` initialiser and a harness's declared configuration may call
  only pure functions and pure built-ins (`C0016`). A `fn` is pure unless it calls or names an
  effectful built-in, a harness or an impure function: purity spreads backwards over the call
  graph. Effects are counted where a function value is made or named (a closure's body is
  checked in place), so calling a function value adds nothing and `twice(|x| x * 2, 1)` is a
  constant expression. Constants that reach themselves through reads and calls are `C0017`
  (Tarjan's algorithm). An unannotated constant is typed on first use.
- **Prompts** are `TrustedPrompt` when no section is `data`, `image` or `context`, no section
  holds text that may be untrusted (untrusted text, a `Brief`, `Json`, a type parameter) and
  no included prompt is untrusted; else `Prompt`. A string literal interpolating such a value
  is `Untrusted<Str>`.
- **`Untrusted<T>`** is mapped by structure when the type is built (chapter 03's table: a
  record of untrusted fields, `Untrusted<Int>` is `Int`, a unit-only enum is itself), so field
  access and subtyping work through it.

## Stage 5: schemas and taint

Taint is part of the type relation, so most sinks are trusted positions the relation already
guards; stage 5 makes them explicit, adds the conversions and the analyses, and lives in this
crate rather than a second one because its rules change which programs type (the sections,
`trust`'s inference, interpolation, secrets) and report through the same diagnostics. Chapter 03
("Taint", "Secrecy", "Types are schemas"), chapter 05 (sections) and chapter 07:

- **Sinks.** The `system`, `instruct`, `note` and `example` sections and `steps` take trusted
  text only (`system` also a `TrustedPrompt`); a `task` section takes a `Brief` (and so `Str`
  and `UserText`). Every other sink is a parameter or field of trusted type: `model.complete`'s
  text, `session.request_approval`'s summary, `context.notice`'s text, the names given to
  `meta.harness` and `agents.spawn`, the `because` of the conversions, a harness's or call's
  `system: TrustedPrompt`. A value that would fit but for its trust labels is `C0035`, one that
  would fit but for a secrecy label `C0037`; any other misfit stays `C0004`. Classification
  never accepts anything the relation refuses.
- **`Brief` and `TrustedPrompt` inference.** A string literal is as trusted as the least
  trusted value it interpolates: untrusted text (or a type parameter, `Json`, an image) gives
  `Untrusted<Str>`, a `Brief` with only trusted text otherwise a `Brief`, else `Str`
  (concatenation already joins the same way). A prompt is a `TrustedPrompt` when it has no
  `data`, `image` or `context` section, no `Brief` task and no included untrusted prompt; a
  section expression is checked expecting `Str`, so a generic call in it is instantiated at the
  most trusted type.
- **Abstract generics.** A type parameter counts as possibly untrusted (stage 4's taint flag),
  so `"{x}"` and `text.show(x)` over a `T` are `Untrusted<Str>`; `Untrusted<T>` stays abstract.
- **Conversions.** `trust(x, because:)`, `as_task(x, because:)` and `declassify(x, because:)`
  are audited trust sites. `trust`'s `T` is the turbofish's, else `x`'s type with its trust
  labels removed (`Untrusted<Verdict>` gives `Verdict`), never what inference from the expected
  type would bind. Each converts only at a monomorphic type, and may only be called directly:
  a type parameter in `T`, or naming one as a value, is `C0036`.
- **Built-ins as values.** Every rule a built-in's attributes impose holds for a function value
  too. Those enforced only where it is called (`@audited`, `@loads`, `@secret_answers`, `@setting_key`, and
  `@secrecy_sink` on a generic built-in) make the built-in callable only: naming it as a value
  is `C0036` (so `let load: fn(Str) -> H = meta.harness` cannot load a harness no list names,
  and `session.ask` cannot lose `secret: true`). The others hold for values: effects, tools and
  purity count where a value is named, `@schema(T)` is checked at the type a value is named
  with, and a non-generic secrecy sink refuses secrets by its parameter types.
  `tests/taint.rs` enumerates the table and checks each annotated built-in is one or the other.
  A generic value whose expected type does not fit its instantiation is refused where it is
  named (`C0004`): stage 4 closed its open parameters to the error type first, which let
  `let d: fn(Json) -> Str = json.decode` through as a laundering of `Json` into `Str`. Every call is recorded
  (`Checked::trust_sites`: kind, position, enclosing item, type, literal reason).
- **Transitive trust sites and the summary.** The call graph has an edge from an item to every
  declaration its source names (as for purity, effects count where a function value is made or
  named; calling a harness *value* counts as every kind of effect). Over its strongly connected
  components, callees first, each item gets the trust sites and `meta.harness` loads it
  reaches and the kinds of effect (write, command, network, delegate, any tool of the frame,
  model, other) and tools it may use (`Checked::summary`). The site sets are bounded
  (`MAX_SITE_WORK` entries); past that every item lists every site, a superset, and
  `Checked::approximate` says so.
- **Static `Secret<T>`.** Only where the label is known: `session.ask`'s answers are
  `[Secret<UserText>]` unless the questions are a list written out whose every question is a
  record written out without `secret: true`; a declared `Secret<T>` parameter; `declassify`'s
  argument. A result computed from a statically secret argument is secret (interpolation and
  calls; not `()`, prompts, or `declassify`), and branching on a `Secret<Bool>` is allowed.
  `Secret<T>` relates only to `Secret<U>`, so a secret reaches no unlabelled position (`C0037`):
  the built-ins marked `@secrecy_sink` refuse one even for a generic parameter, and a generic
  function that **may reach a secrecy sink** cannot be instantiated at a type holding a secret,
  whether called, named at an expected function type, given by a turbofish or returned (its
  body cannot see the label). "May reach a secrecy sink" is a summary bit (`Effects::SINK`)
  propagated like the effects: set by `@secrecy_sink` built-ins and, failing closed, by every
  effectful built-in not marked `@local` (a model may be hosted; an effect of unknown kind may
  send its arguments anywhere) and by calling a harness value. Everything else is the run-time
  labels' job (stage 6).
- **Trust decided by a model** (`C0053`, a warning): the same analysis warns
  where a trust site (`trust`, `as_task`, `declassify`) has only model-only guards, such as
  `if (c.confidence ?? 0.0) > 0.9 { trust(c.value, because: "confident") }`; `@allow(model_guard)`
  silences it as it does `C0039`.
- **`@one_of(a, b)`**: a call that leaves out every one of these optional parameters is
  refused (`C0012`); `model.cascade` without `accept` and without `min_confidence` would accept
  its first tier always. The built-in refuses it again when it runs (`Invalid`), so a call
  through a function value is covered.
- **Guarded-effect lint** (`C0039`, a warning; [`src/lint/mod.rs`](src/lint/mod.rs) states the rules):
  an effect that writes, runs a command, delegates, reaches the network or runs a model-chosen
  tool, every one of whose guards in its item is derived from model or tool output only.
  Derivation over-approximates (values of untrusted type, effect results other than the
  user's answers, locals assigned under derived guards, closure parameters, caught errors); a
  trusted conjunct (`if v.pass and approved`) is a guard of its own. Each item is walked until
  its derived locals settle, at most `MAX_ROUNDS` times, then every local counts as derived.
  `@allow(model_guard)` on the item silences it (statements take no attributes). A call of a
  function value counts as what the value may do: a closure's calls, a declaration's summary or
  a built-in's effects, carried through `let` bindings (`let go = || tools.install_extension(…)`,
  `let f = meta.author`), and anything at all for a value of unknown origin (a parameter, a
  harness). So does every function value held by an argument whose parameter type may hold a
  function: `retry(go)`, but also `par([go])`, `race`, `fallback`, `think.debate`'s `sides`,
  `think.check`'s `Check.run`, `think.until`'s `Stop.until`, and a program's own
  `fs: [fn() -> ()]` or `{ run: fn() -> () }`, looking into lists, tuples and records written
  out and through locals bound to them (`let fs = [go]`), and into enum payloads
  (`Job.Run { f: go }`, recursive enums included). Once a callee may call into its
  arguments (a function value, or a declaration with a parameter that may hold a function),
  every argument counts by what it actually holds, a generic one (`each([go], invoke)`) and a
  pipe's left side (`go |> retry()`) included; a closure written at the call is linted in
  place. A call's result is derived when a callback it may call returns a derived value (a
  closure's result or a derived `return`, a local bound to one, an effectful declaration, a
  function value of unknown origin), for pure combinators and for `@local` ones of no other effect kind (`retry`, the scheduler's `par`, `race`, `par_map`, `timeout`) alike: `fallback([|| v.install])` and
  `result(|| v.install)` are as model-derived as `v.install`, `timeout(5s, || p.len() > 3)` over
  trusted text is not. `declassify`
  is `@user` (the person approves it), so its result is as derived as its argument: the
  person approves removing the label, not where the value came from.
- **Schemas and digests** ([`src/schema/mod.rs`](src/schema/mod.rs) documents the canonical forms).
  `schema(t)` is the JSON Schema (draft 2020-12) of chapter 03's table, with the labels dropped
  and the record declarations' descriptions (`"…"` or `///`) and refinements (`@len`,
  `@range`, `@pattern`, `@example`, checked against their fields: `C0038`) added, written as
  canonical JSON (fixed key order, no whitespace); an enum that contains itself goes under
  `$defs`, by its name or the first `Name_2`, `Name_3`, … still free. A `@pattern` must be in
  the subset of regular-expression syntax both JSON Schema validators (ECMAScript) and `re`
  read (no look-around, back-references or named groups), else `C0038`; `@range` keeps the
  decimal literals as written. `digest(t)` is `sha256` (written out in [`src/sha256.rs`](src/sha256.rs), with the
  standard's vectors) over a canonical form that keeps the labels (`Str` and `Untrusted<Str>`
  differ) and leaves out descriptions and refinements: it keys the structure of values (state,
  caches), which a changed description or `@len` does not change. Records are structural, so equal
  records share the metadata of the first declaration lowered. A `state` type, a `format`
  type and the type arguments marked `@schema(T)` (`json.decode`, `json.encode`,
  `model.generate_as`) must be schema-able (`C0038`).
- **`harnesses.check`** ([`src/report.rs`](src/report.rs)). `Checked::harness_check(&loaded)`
  summarises a package: effects and tools ("any tool of the frame" when it runs tools a model
  chooses), every trust site with its position, the `meta.harness` names it loads, and per
  harness its parameter and result schemas and whether a model may run it (`pub`, not an
  entry, every parameter schema-able and free of trusted text; otherwise "not runnable by
  models" with the reason). `harnesses_check(&registry, &builtin, &name)` loads and checks
  through a registry and follows literal `meta.harness` names to list the sites of everything
  the package can load, at most `MAX_LOADED_PACKAGES` packages. A name is a package name, `.`
  and the harness, and package names hold dots, so it follows the run-time rule: the source
  first (the one written, or `std` then `user` for a bare name), then the longest prefix that
  names a registered package in it (`package_readings` lists the candidates in that order). A
  computed name, a name no reading resolves, or one that two readings in the chosen source
  resolve makes it `complete: false`. `test` blocks against a scripted host need the interpreter.

## Authored packages (stage 21)

[`src/authored.rs`](src/authored.rs) applies chapter 07's authored rules to every module of a
package the registry holds in an authored area (`Source::Authored`; the loader gives the source,
so a model's text cannot claim another one):

- `C0042`: no `trust`, `as_task` or `declassify` site in the package or in anything it imports
  (`std` packages included, reported once per import that reaches them), so nothing in its
  closure converts untrusted text or removes a label.
- `C0043`: no `@turn`, and a harness that is not a `@task` entry writes its declared
  `context` as `fresh`, `fork` or `none` (no `main`, no constant; a spread is `C0047`), and
  `context.main()` is called only in a `@task` entry's own body; the interpreter refuses both
  for such frames by every route.
- `C0044`: every `pub` harness that is not an entry takes untrusted parameters: no parameter type
  may hold trusted text anywhere (`Types::holds_trusted_text`, which fails closed on type
  parameters, unbound variables, errors, handles, tasks, functions, transcripts and tool names).
- `C0045` (in `call/`, for callers of every source): `meta.harness::<H>` whose result holds
  trusted text where the load may be authored (an `authored:` name or a computed one) or the
  caller is authored.

**Names an author chose are untrusted, for every source.** `HarnessInfo.name` and `version`,
`Signature`'s names and kinds, `PackageInfo.name`, `version` and `path`, `Site.file` and
`frame` (so an error's site too), and `FrameInfo.name`, `title` and `path` and `CallerInfo.name`
are `Untrusted<Str>`, since an authored package's are a model's. `meta.harness` and
`meta.has_harness` take an `Untrusted<Str>` name (a lookup, not a sink; chapter 06 since
draft 0.25), so a harness found with `meta.harnesses()` can be
loaded by its name, and `C0045` types such a load for an untrusted result.
`agents.spawn`'s and `agents.delegate`'s `package` stay trusted.

For packages of other sources the not-offerable rule stays data: `HarnessInfo::runnable_by_models`
says why a harness is "not runnable by models" (not `pub`, an entry, a parameter not
schema-able, a `Secret`, or holding trusted text; a `Prompt` counts as trusted text) (chapter 09's examples 5, 6 and 9 check cleanly).

**Open item: prompts drop the static label.** A statically secret value in a prompt section
(`prompt p(x: Secret<Str>) { data x }`, then `model.generate(p(t))`) checks clean: prompts keep
labels at run time instead (a stage 5 design point), and the refusal of a labelled prompt sent
to a hosted model is the host's sink guard, which refuses it at run time unless the request is
bound to a local model.

What stage 6 must carry at run time: the trust sites (kind, reason, site) to emit `ratio_trust`
events with the value's digest; secrecy labels on every value, since the checker's static
`Secret<T>` sees only what it can prove; the type digests for `state` and caches; and the
schemas for structured generation and decoding.

## Architecture: interned types and span-keyed side tables

- **Types are interned** in one table (`Types`): a type is a copyable `TypeId`, equal types
  have equal ids, and the constructors normalise. Each node records its depth and whether it
  holds inference variables, type parameters or possibly-untrusted text, so those questions
  cost nothing. Enum declarations and type parameters live in the same table.
- **The tree is not copied.** The parser's tree has no node ids, and every expression of a
  cleanly parsed module has its own span (a parent's span strictly contains its children's), so
  the checker leaves **side tables keyed by span** (`Key { start, end }`, per module):
  `types` (every expression; a shorthand field `{ x }` under its name's span), `res` (what a
  name, member, variant or `is` test resolved to), `calls` (callee, inferred type arguments,
  and which argument, receiver or default fills each parameter), `coercions`, `patterns`
  (bindings and variant tests) and `locals` (every binding, by `LocalId`, with its type and
  mutability), plus each item's type.
- **Why**: stage 5 needs every expression's type (with its untrusted structure) at the
  positions it checks, and stage 6 lowers the same tree to IR, needing resolutions, local slots,
  instantiations and argument order at each call site. Both walk the parser's tree and look
  nodes up, so neither depends on a second tree shape, and site ids in stage 6 can be derived
  from the same spans.

## Built-in signatures

The shared types (`Turn`, `ModelRef`, `GenOpts`, `Error`, `ErrorKind`, `Result<T>`,
`HarnessConfig`, …) are declared in Ratio in [`src/std/prelude.ratio`](src/std/prelude.ratio);
shapes the specification does not spell out (`Site`, `PermissionRequest`) are marked
provisional there. Built-in functions are a declarative table in
[`src/builtins/modules.rs`](src/builtins/modules.rs): one Ratio source per standard module, `fn` declarations
with empty bodies, `@pure` where chapter 06's Needs column is `pure`. A declaration without
`@pure` counts as effectful (of an unknown kind), so one added carelessly fails closed. Stage 5's
attributes say the rest: `@audited(trust | as_task | declassify)`, `@effect(write | command |
network | delegate | any_tool | model)`, `@tool(name)`, `@secrecy_sink`, `@schema(T)`, `@user`
(the result is the person's answer), `@secret_answers`, `@loads`, `@setting_key` (`meta.setting`:
a literal key must be an identifier, `C0012` otherwise; callable only), `@state` (the `state`
built-ins, below) and `@local` (its effects keep its arguments on the machine: not a secrecy
sink). A name that is a Ratio keyword is written with a trailing `_` (`meta.harness_`,
`model.loop_`, `session.start`'s `prompt_`), which the checker drops; such a parameter can be
passed only by position. Since draft 0.18 no field or variant of a shared type has a keyword's
name (`MemoryHit.kind`, `ScriptedReply.when`, `EvalTask.text`, `SessionInfo.package`,
`Hypothesis.check`, `AgentRole.harness_agent`, `SignatureParam.kind`), since a record literal could not write one; the
checker would read a trailing `_` off one too. The type-parameter names `S` (any text, normalised to `Str` or `Untrusted<Str>`) and
`Num` (`Int`, `Float`, `Duration`, `Money`) carry chapter 06's bounds.

**Stage C (checker-complete).** The table has every built-in of `agents`, `context`, `control`
(with `log`, `trace` and `state`), `eval`, `memory`, `meta`, `model`, `session`, `think` and
`tools`, and of `rand` and `time` (their run time is stage 11b), with the types they need in
the prelude (provisional where chapter 06 gives a record only in prose, chosen by chapter 03's
effect rule). `question` and `meta.frame`, `caller`, `depth`, `limits` and `permissions`
come from stage 10's frames block (below). How the attributes were decided:

- **Sinks.** Every built-in that sends its arguments off the machine, to another agent, to the
  person or into persisted or published state is `@secrecy_sink`: the network, browser, MCP and
  media tools, commands and scripts, writes, delegation, memory writes and searches (a search
  may use a hosted embedding model), `eval` records, `session.notify`, `stream`, `emit`,
  `checkpoint`, `branch` and `start`, extension installs and `meta.author`. Model calls are not
  static sinks (chapter 03 allows a local model; the run-time labels decide), nor are logs and
  traces (chapter 03 redacts them), but neither is `@local`, so a generic function reaching one
  cannot be instantiated at a secret (`C0037`).
- **`@local`** only where nothing a program gives reaches a model, the network, a command,
  another agent or persisted state: engine and frame reads (`session.info`, `meta.frame`,
  `context.messages`, `agents.status`), local reads (`tools.read_file`, `list_dir`, `glob`,
  `grep`, `context.load`, `tools.load_skill`), `rand` and the clock, `retry`'s
  waits and the user-facing conversions already reviewed (`trust`, `as_task`, `declassify`,
  `session.ask`, `request_approval`).
- **Effect kinds** feed the lint and `harnesses.check`: `tools.install_extension` is a write
  that reaches the network under its own tool name (Imperium asks for every install);
  `meta.author` a write under `write_harness`; `agents.merge`, memory writes, checkpoints and
  rewinds writes; `session.start` delegation; `model.loop`, `tools.dispatch` and `dispatch_all`
  any tool of the frame.
- **Trusted parameters** stay instruction positions: rubrics, outcomes, a choice's options,
  test commands, a new session's prompt, harness and package names, extension sources.
- **`state`.** `state.get`, `set`, `update` and `reset` work at the package's declared `state`
  type, found in its modules; never inferred or given (a turbofish is `C0015`, no declaration
  `C0001`), and they may only be called, since a function value's expected type would choose
  the type (`C0036`). A second `state` declaration in a package is `C0030`.
- **Generics.** No signature turns untrusted text into trusted text: results built from a model
  are `Untrusted<T>` (`model.extract`, `think.steps`), and `model.classify`'s label is
  `Classified<Untrusted<E>>`, the trusted scalar chapter 06 promises for a unit-only enum and
  untrusted text at any other type (stage 5's `Classified<E>` let `classify::<Str>` launder).
  A type parameter that only omitted, defaulted parameters mention is `()` at that call
  (`log.info("done")`'s `data: T?`), so nothing is guessed. Type parameters named `S` mean
  text, so `think.tree_search` and its kin use `N` for their states.
- **Generic sinks.** A generic built-in that sends a value of its type parameter to a model,
  a tool, a person or the network is `@secrecy_sink`, so a secret type argument is refused at
  the call: `model.rank` (its items, through `show`, to the ranking model) and
  `think.consensus` (its answers, through `show`, to a judge). The audit of every generic
  built-in found no other: the combinators (`retry`, `par_map`, `think.vote`, the searches,
  …) hand their values only to the program's own callbacks, whose bodies are checked where
  they are written; `cached` and `once` keep labels in the journal (chapter 03); `eval.timer`
  and `trace.span` record a name and a time; `log.*` and `trace.event` are redacted, not
  refused (chapter 03); `model.generate_as`, `chat_as`, `extract`, `classify` and
  `think.steps` take their type parameter only as an output schema; `rand.*`, `meta.signature`
  and the `data` built-ins compute on the machine. `model.count_tokens` takes chapter 06's
  `Countable` only (text, a `Prompt` or a `Conversation`), as the bound `Countable`.
- **Optional callbacks** (`model.stream`'s and `model.loop`'s `until`, `think.until`'s
  `score`) are `fn(..) -> B = none`, as chapter 06 writes them since draft 0.18 (`(fn(..) -> B)?`
  would be an option of a one-element tuple); a closure where an optional function is expected
  is shaped by it.

`tests/signatures.rs` checks every signature against
`conformance/builtins.txt` (every built-in present, with chapter 06's parameter names, order
and defaults). A standard name the table lacks is reported with its own code, `C0034` ("no
signature yet"), so it is never confused with a name that does not exist (`C0001`).

The frames block at the end of `src/builtins/signatures.rs` (`FRAME_PRELUDE`, `FRAME_MODULES`, stage 10)
adds `question` to `control`, `meta.frame`, `meta.caller`, `meta.depth`, `meta.limits` and
`meta.permissions`, and the provisional types they return (`FrameInfo`, `CallerInfo`,
`FrameLimits`, `PermissionView`, `Rule`); a module named in more than one table has its sources
joined in table order, so the block grows without touching the tables of other stages.
`FrameInfo` and `CallerInfo` name the harness `name`, since `harness` is a keyword. A
harness's parameter defaults are checked under the same rule as its declared configuration
(both run before its frame opens): no effects, and no calls of function values, since a
parameter's value may be the caller's closure (`C0016`). A built-in named twice across the
joined tables is an internal error, and a check with internal errors is never clean.

`list`, `map` and `json` are complete since stage 8 (47, 15 and 14 built-ins, with `repeat_` for `list.repeat`), and the
prelude gained `JsonType` (`json.type_of`) and `Violation` (`{ pointer, message }`, both
untrusted text; `json.validate`), which the chapter names without a shape.

## Bounds

The checker runs on model-written source, so no input makes it panic, overflow its stack or
work without bound:

| Bound | Value | When exceeded |
| --- | --- | --- |
| Type depth (also bounds generic instantiation depth) | 128 | `C0022` |
| Recursion through expressions, patterns and types | 512 (12 on the caller's stack) | `C0022` |
| Aliases, constants or prompts resolved on demand inside each other | 64 | `C0022` |
| Work on types (relations, substitutions, normalisations) per check | 20,000,000 units | `C0022` |
| Exhaustiveness work per `match` (or irrefutable pattern), also charged to the check's budget | 200,000 units | `C0023` |
| Trust-site and load set entries over the call graph | 4,000,000 | Every item lists every site (`approximate`) |
| Rounds of the guarded-effect lint per item | 8 | Every local of the item counts as derived |
| Schema or canonical form size, nesting; work per query | 1 MiB, 256 levels; 2,000,000 units | `SchemaError::TooLarge` (`C0038` where one is required) |
| Packages `harnesses_check` loads through `meta.harness` | 32 | `complete: false` |

Out of budget, relations fail closed (they do not hold), and the check reports `C0022` even
when the budget ran out after the last expression.

Relations between types without inference variables are memoised, substitution and the
`Untrusted` mapping are memoised per node, record fields are found by binary search, and enum
variants and parameters by name through maps, so the work is linear in the program, not in the
size its types would have written out (`tests/check.rs` checks types of 2^100 leaves, 2,500
fields, variants, arms and statements, and 300-long chains). The checker runs on a thread with
a 64 MiB stack, as the parser does; if none can be started it runs on the caller's stack and
refuses nesting beyond 12.

## Diagnostic codes

| Code | Diagnostic |
| --- | --- |
| `C0001` | A name that is no local, item, import or prelude name; a type or module used as a value |
| `C0002` | A type name that resolves to no type |
| `C0003` | Type arguments that do not fit a type (wrong number, or some on a type that takes none) |
| `C0004` | A value whose type is not a subtype of the type expected where it stands |
| `C0005` | No such field, module member or method |
| `C0006` | A record literal or pattern whose fields do not match the record type (missing, extra or repeated) |
| `C0007` | An unknown variant, or a variant literal whose fields do not match its payload |
| `C0008` | A bare variant name that several enums in scope define |
| `C0009` | A `match` that is not exhaustive (the message names a missing case) |
| `C0010` | A refutable pattern where an irrefutable one is needed (`let`, `for`, parameters) |
| `C0011` | A pattern that cannot match a value of its type |
| `C0012` | Arguments that do not fit the parameters (too many, too few, unknown or repeated names) |
| `C0013` | A call of something that is not a function or harness |
| `C0014` | A type parameter or closure parameter whose type cannot be inferred |
| `C0015` | Type arguments that do not fit a function's type parameters or their bounds |
| `C0016` | An effect in a constant expression (`const`, `state`, harness configuration) |
| `C0017` | A constant whose value depends on itself |
| `C0018` | A type alias that refers to itself |
| `C0019` | An assignment to something that is not a `var`, or to a `var` a closure captured |
| `C0020` | Branches or elements with no common supertype |
| `C0021` | `return`, `break` or `continue` outside a function or loop, or `break` with a value outside `loop` |
| `C0022` | A type deeper than the limit, nesting or on-demand chains over the limit, or the work budget spent |
| `C0023` | A `match` too large to check for exhaustiveness within the bound |
| `C0024` | A harness without a return type |
| `C0025` | A call override (`with { … }`) on a call whose callee is not a harness |
| `C0026` | An operator applied to operands it does not take |
| `C0027` | A map key type that is not `Str`, `Untrusted<Str>`, `Int`, `Bool` or a unit-only enum |
| `C0028` | A tuple with more than eight elements |
| `C0029` | A member of another module that is not `pub` |
| `C0030` | A name declared twice (variant, field, parameter, type parameter) or bound twice in a pattern |
| `C0031` | Warning: a `let` that shadows an earlier binding (lint `shadowed_binding`) |
| `C0032` | Warning: a local binding that shadows a standard module |
| `C0033` | Type parameters on an enum a program declares (only functions and type aliases are generic) |
| `C0034` | A member of a standard module the table has no signature for (every chapter 06 built-in has one since stage 9, so this is a name chapter 06 does not have) |
| `C0035` | Untrusted text, a `Brief` or an untrusted prompt where trusted text is required: an instruction position, a `task` section (a `Brief` only), any trusted type |
| `C0036` | `trust`, `as_task` or `declassify` at a type that is or holds a type parameter, or a built-in that may only be called used as a value |
| `C0037` | A statically secret value where an unlabelled one is required, at a secrecy sink, or reaching a generic function that may send it on |
| `C0038` | A type that must be schema-able and is not, or a schema attribute that does not fit its field |
| `C0039` | Warning: a model-derived condition is the only guard on a write, command, delegation, network effect or model-chosen tool (lint `model_guard`) |
| `C0040` | `state.set`, `state.update` or `state.reset` inside a concurrent branch or `par_fold`'s `step`, directly or through a function or harness called there (stage 11b; chapter 03, "Branch restrictions"; a proposed erratum adds it to chapter 10's table) |
| `C0041` | An effect in `model.stream`'s `until` (directly, or through a function or harness called there), or in its `on_text` other than `session.stream` and logging; or a callback whose effects cannot be checked (neither a closure written in place nor a named function, or calling a function value) (stage 12; chapter 06, `model`) |
| `C0042` | A `trust`, `as_task` or `declassify` site in an authored package or in a module it imports (stage 21) |
| `C0043` | `@turn` on a harness of an authored package, a `context` other than `fresh`, `fork` or `none` on one that is not a `@task` entry, or `context.main()` outside a `@task` entry's body (stage 21) |
| `C0044` | A `pub`, non-entry harness of an authored package with a parameter type that holds trusted text: not runnable by models (stage 21) |
| `C0045` | `meta.harness::<H>` with a trusted result where the load may be authored or the caller is authored (stage 21) |
| `C0046` | `system_append` outside a harness's declared configuration that sets `context: main` (written as the variant), or beside `system` there (stage 12 erratum; chapter 04, `context: main`; a proposed erratum adds it to chapter 10's table) |
| `C0047` | A `..` spread in a configuration record (declared `with`, call override, `with` block) or in a record literal built as a `ToolSet`: its fields would not reach the frame, so it is refused rather than dropped; the interpreter raises `Invalid` for either in IR that skipped the checker (stage 12 erratum; chapter 04, "The configuration record"; a proposed erratum adds it to chapter 10's table) |
| `C0048` | `e?` where `e` is not a `Result` (on an option: `x ?? d` or `x.ok_or(err)?`; chapter 03, "Errors") |
| `C0049` | A chain block's bind whose source is not a `Result` or an option, or not of the first bind's kind; a chain block without a final value |
| `C0050` | A value of a chain block's kind dropped in it, or a `Result` chain's final value that is itself a `Result` |
| `C0051` | Warning: `x<-y` (a comparison) in a block nested in a `do` block, where it cannot bind |
| `C0052` | `list.comprehend` named in source (what comprehensions lower to), `model.prioritize_inline` named in source (no built-in: the unmarked include a section's `priority` clause lowers to), or `maybe.unwrap_or` used other than called |
| `C0053` | Warning: a trust site (`trust`, `as_task`, `declassify`) whose only guards are model-derived conditions, such as a model's confidence (lint `model_guard`; slice R; a proposed erratum adds it to chapter 10's table) |
| `C0054` | A `Quote` where nothing can check one: in `json.decode`, a package's `state`, an entry's parameters or result, a `cached`, `memo` or `once` value, or spread with `..` (slice G1) |
| `C0056` | A `Verified` where nothing can check one: spread with `..`, a package's `state`, an entry's parameters or result, or a `cached`, `memo` or `once` value, also through a generic function (slice X) |
| `C0057` | A `Computed` where nothing can check one: in `json.decode`, a model reply's type, a package's `state`, an entry's parameters or result, a `cached`, `memo` or `once` value, or spread with `..`, also through a generic function (slice F) |
| `C0058` | A value a model or another agent stated (chapter 03, *Stated values*) as an input of a formal evaluation: an operand of `formal.eval` or `think.formalise`, the haystack of a `Quote` operand, an element of `consts`, the `object` of `formal.eval`, or `via`; a commitment key target (`commitments.propose`'s `target`, `commitments.read`'s `keys`), through `trust` too; an argument for a parameter that reaches one; a function with such a parameter named as a value |
| `C0059` | A `priority` clause on a section that is never trimmed, or an integer literal priority (or a negated one) outside 1 to 9 (slice S; the number is provisional until it merges) |
| `C0055` | A `Quote` in the result type of `model.chat_as`, or of a `think.steps` that writes `lower: single` or is named as a function value: no evidence to check it against (slice G1) |
| `C0060` | A `tool` declaration a model cannot be offered (chapter 06, `tools`, *Ratio tools*): not `pub`, an entry (`@turn`, `@task`), a parameter whose type holds trusted text, a `Secret` or a `Quote` or has no JSON form, a result with no JSON form or holding a `Secret`, a name (`ratio__<package>__<tool>`) over 64 bytes, a name another tool of the program has, a tool with an engine tool's name, a `tool` item named anywhere but an element of the list written as a `model.chat`'s or `model.loop`'s `tools`, or the bare name of a tool that a module of the import closure declares and that is not in scope |
| `C0061` | A malformed obligation or obligation attribute (chapter 07, *Obligations and invariants*): an unknown effect kind, a check that is no `Bool` `fn` or `harness` of the module, pinned arguments that are not positional names, field paths of one or literals, or whose count differs from the check's parameters, `dominates` naming no `@invariant` function, `pub` or attributes on the obligation, an `@invariant` that is not on a `fn` or `harness` or takes arguments, an `@exempt` that names no obligation's check |
| `C0062` | An effect site of an obligation's kinds that no gate of its check dominates (chapter 07), or a check written inside a `try` body |
| `C0063` | Warning, in a package with an obligation or an invariant: a gate (a `return`, `raise`, `break` or `continue`, a `tools.refuse`, a watched effect) decided by a constant, by a closure that captures one, or by a model call (lint `obligation_guard`) |
| `C0064` | A `canary` in a `meta` header that is not a plain, non-empty string (chapter 07); later also a package with an evolvable knob or a slot and no canary |
| `C0065` | A built-in outside the Lite table in a file with `dialect: lite`, or a `dialect` value that is neither `lite` nor `full` (R-HL/S10A, chapter 02, *Dialects*) |
| `C0066` | An effect class other than `model` (`effects: x`), or a `fn` or harness declared `effects: model` whose body makes an effect outside the class (chapter 03, *Effect classes*): directly, in a closure it writes, through a function, prompt or harness it uses, by calling a harness value, or by taking a parameter whose type holds a function or a harness |
| `C0067` | A duplicate tune name, an invalid tune range or default, or an evolvable tune in a protected dependency path |
| `C0068` | An invalid delegation slot or protocol contract |
| `C0069` | A `model.loop` whose `max_steps` is `none`, or may be, with neither a `guard` nor a `budget` of `tokens`, `cost`, `wall`, `model_calls` or `tool_calls` on a frame written around it (chapter 06, `model`) |
| `C0070` | A section policy (`context { … }`, the configuration field `sections`) that is not a `@turn` or `@task` entry's own with `context: main`, leaves out `manifest` or `turn`, names a section twice, caps the memories below 0, or takes an order that is not its own sections (chapter 04, *Section policies*) |
| `C0071` | The `nudge` of `model.generate_watched` that is not a string literal without interpolation or a `const`, or the built-in named as a value (chapter 05, *The loop watch*) |

## Tests

- `tests/conformance.rs` runs `conformance/types/`, `conformance/taint/` and, loaded as
  `authored:session/app`, `conformance/authored/` (whose folders may hold `std/<name>/` and
  `authored/<name>/` packages they import) (one refused
  program per sink, one accepted per allowed flow, trust sites, secrets, schemas, the lint): each `.ratio` file is a package of one
  file, each folder a package whose `main.ratio` imports the others by path. The entry's header
  says `check-ok`, or lists `check-error CODE at LINE:COL [in FILE]` and `check-warning …`
  lines, all of the checker's diagnostics in any order. Every code has a file.
- `tests/signatures.rs`: the table against `conformance/builtins.txt`, by module.
- `tests/attributes.rs`: `@pure` exactly where the Needs column says `pure` (or a callback
  combinator's `as f`), `@tool(...)` exactly its `tool:` names (`mcp__*` for the MCP rows),
  every parameter type as chapter 06 writes it but for a listed set of documented differences,
  and `@local`, `@secrecy_sink` and every built-in's kinds of effect (`EFFECTS`: what the lint
  and `harnesses.check` see) exactly the reviewed lists pinned in the test.
- `conformance/taint/ok-module-*.ratio` use each module of stage C as a harness would;
  `err-secret-stdlib-sinks`, `sink-stdlib-trusted-params` and `warn-model-guard-stdlib` refuse
  secrets at its sinks, untrusted text at its trusted parameters, and show its guarded effects;
  `conformance/types/err-state-*` and `err-launder-classify` close the laundering paths.
- `tests/taint.rs`: schema and digest snapshots (fixed bytes, so the same on every platform),
  types without schemas, a doubling type refused quickly, trust sites listed transitively,
  the package summary, `harnesses_check` following loads through a registry (and incomplete for
  a computed or missing name) and listing extension installs and authored harnesses, and the
  lint and analysis on hostile bodies.
- `tests/taint_property.rs`: a fixed-seed generator of well-typed programs mixing untrusted
  sources, joins, generics, closures, `var`s and the conversions, with ground truth computed by
  data provenance; accepted programs never put untrusted text in an instruction position, a
  `task` section or a `TrustedPrompt`, safe programs of the exactly typed fragment are
  accepted, and coverage is asserted.
- `tests/check.rs` covers the side tables (types, resolutions, call instantiations, coercions)
  and hostile input: deep expressions, doubling aliases, long alias, constant and
  instantiation chains, wide declarations and bodies, an exponential match, and the
  caller's-stack fallback on a 512 KiB thread.

Stages 4 and 5 are each larger than chapter 10's 800-line guideline: the checker is one cohesive pass
over the whole expression language, and taint is part of its relation and its diagnostics, so
splitting either would leave a stage that checks part of it.
