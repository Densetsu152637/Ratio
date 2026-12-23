# ratio (package `ratio-lang`)

The public facade of Ratio, the programming language for agent harnesses. A host such as
Imperium depends on this crate alone and reaches the language through the `ratio` library; the
crates behind it are implementation details.

It re-exports the token reader (stage 1) and the parser (stage 2) of
[`ratio-syntax`](../ratio-syntax/README.md), modules and names (stage 3) of
[`ratio-names`](../ratio-names/README.md) as `ratio::names`, and the type checker (stage 4) of
[`ratio-check`](../ratio-check/README.md) as `ratio::checker`. A host implements
`ratio::Registry` over its package sources, loads a package with `ratio::Loader`, and checks it
with `ratio::check(&loaded)`, which returns `ratio::Checked`: the `C` diagnostics and the side
tables (types, resolutions, call instantiations) the later stages read. Stage 5, schemas and
taint, is part of that check (its sinks, trust sites, static secrets and guarded-effect lint
report through the same diagnostics), and `ratio::harnesses_check(&registry, &builtin, &name)`
is chapter 08's `harnesses.check` as a library call: the package's summary (writes, commands,
network, delegation, tools), every trust site it can reach through imports and `meta.harness`
loads, and which harnesses a model may run. `Checked::schema` and `Checked::digest` give a
type's JSON Schema and type digest. Stage 6 adds the Core IR of
[`ratio-ir`](../ratio-ir/README.md) as `ratio::ir` (`ratio::lower`, the IR hash of each package,
`ratio::IR_VERSION`) and the core interpreter of [`ratio-eval`](../ratio-eval/README.md) as
`ratio::interp` (`ratio::prepare`, `ratio::evaluate`, `ratio::Value` with its secrecy `Labels`,
`ratio::Limits`; a host builds a `Json` value from JSON text with `ratio::Value::json_from_str(text,
labels)`, by `json.parse`'s limits, untrusted as every `Json` is, with the secrecy labels it gives).

## Harness change review

`ratio::behavioral_diff::behavioral_diff` compares checked versions using the Core IR and the
package check summaries. It returns six groups in display order, with changed system and
instruction sections first. Prompt and other candidate-controlled text carries an untrusted tag
for literal rendering. The report uses static fragments, so computed values are represented by
their expressions. Rules for accepting a patch remain the responsibility of the promotion caller.
`overlay_diff` accepts an S2 overlay loaded against the checked version's exact closure. It
reports overrides that differ from the declared defaults in `tuning`. Direct uses of those
values in lowered prompt expressions also appear in the prompts group.

Besides the groups, the report lists `uncovered`, the changed parts that no group shows, and
`lite_removed`, the modules whose change takes `dialect: lite` away. A diff is safe to judge from
its groups only when `uncovered` is empty. `ratio::suite`'s `Evidence::capability_gate` refuses a
candidate with uncovered changes, and one with `lite_removed` entries, which no acceptance lifts.

```rust
use ratio::behavioral_diff::{BehavioralDiff, Version, overlay_diff};
use ratio::overlay::Overlay;

fn review_overlay(base: Version<'_>, document: &str) -> Option<BehavioralDiff> {
    let overlay = Overlay::load(base.program, document).ok()?;
    overlay_diff(base, &overlay)
}
```

## Additional stages

Stage 7 adds the `text` and `re` built-ins and the offload pool
(`ratio::interp::Pool`, `Evaluation::offload_to`). It also names the specification draft
(`SPEC_DRAFT`), the stage reached (`STAGE`) and its own version (`VERSION`, which `ratio
--version` prints). Chapter 10 of the
[specification](../../spec/10-implementation.md#the-public-api) defines the API and its versions.

Stage 10, frames, adds `ratio::frame` and `ratio::evaluate_in`: a host passes its session's
scope (`frame::Session`) and every harness call, entry and `with` block is attenuated from it;
every effect carries its `frame::FrameCtx` (path, scope, ledger node); `frame::check_within` is
the pure check the host repeats against its own record of a parent frame, and
`frame::Ledgers` admits model and tool calls by reservation (see
[`ratio-eval`](../ratio-eval/README.md#frames)).

Stage 11a adds the host boundary: `ratio::Host` (the trait a host implements; its methods
return boxed `'static` futures, so `Arc<dyn Host>` works and no runtime is needed),
`ratio::HOST_API_VERSION` (assert it at compile time), `ratio::host` with the sink `Guard` the
interpreter wraps around every host, `ratio::evaluate_with` (an evaluation whose effects a host
answers, with concurrent branches), `ratio::ScriptedHost`, `ratio::tape` with `TapeHost` and
`ratio::TAPE_VERSION`, `ratio::rng` (per-branch random generators) and, behind the
`host-tests` feature, `ratio::host_tests`: the host contract suite a host runs against itself
with a fixture (see [`ratio-eval`](../ratio-eval/README.md#the-host-the-scheduler-and-the-tape-stage-11a)).

Stage 11b adds the run time of `control` (`par_fold`; single-flight `cached`, `memo` and
`once`; `retry`, `fallback`, `ensure`, `cancelled`, `budget_left` and `spent`), `rand`, `time`
and package `state`, and `ratio::control` with `ratio::SessionStore`: the session's sealed store
of `session`-scoped cache entries and package state, which a host keeps for the session, gives
each turn (`Evaluation::with_store`) and journals (see
[`ratio-eval`](../ratio-eval/README.md#control-rand-time-and-state-stage-11b)). `Host` gains
`wall_clock`, with a default, and `HOST_API_VERSION` and `TAPE_VERSION` are 2 (the tape has new
events). A host must call `SessionStore::take_journal` after every turn and journal what it
returns: the records wait in the store until it does.

Stage 12 adds `model` and `think` (see
[`ratio-eval`](../ratio-eval/README.md#model-and-think-stage-12)): `ratio::interp::prompt` renders
prompts by chapter 05's framing rules (the helpers the engine must match, and the shared vectors
in `conformance/framing/`); a model request reaches the host rendered, with its schema, attempt
and switches; `Host::stream` streams; an entry's `context: main` system prompt reaches the host
in `FrameCtx::main_system`, as `MainSystem::Replace` (from `system`) or `MainSystem::Append`
(from `system_append`, kept after the host's own prompt). `HOST_API_VERSION` and `TAPE_VERSION` are 3, and `IR_VERSION` is 2
(the canonical form gained the built-in prompt texts' digests).

Stage 21 (Ratio's part: authored and offered harnesses) adds:

- The authored rules in the checker (`C0042` to `C0045`, see
  [`ratio-check`](../ratio-check/README.md#authored-packages-stage-21)). A package is authored
  when the host's registry holds it in an authored area (`Source::Authored`); its text cannot
  claim another source.
- **Closure hashes**: `ir::Package::closure_hash` (`ratio::ir::closure`), and
  `interp::LoadedProgram::closures` / `Prepared::closure_hash(name)` on what a host loads. The
  hash covers the package, every package it imports transitively (with their versions), the
  framing digest and the IR and closure format versions; see
  [`ratio-ir`](../ratio-ir/README.md#closure-hashes).
- `ratio::authored`: `validate(name, source)` (`meta.author`'s `Invalid` cases: a bad name, more
  than 64 KiB), `qualified(area, name)`, and `check_authored(&registry, &builtin, area, &name)`,
  which loads, checks and lowers an authored package and gives its closure hash (only when it is
  loadable), its diagnostics and, per harness, whether a model may run it.
- `ratio::offerable(&prepared, entry)` (refusing private harnesses and entries, and parameter
  types that hold trusted text or have no JSON form: an `Image`, a prompt, a handle, a secret;
  it agrees with `HarnessInfo::runnable_by_models`) and `ratio::decode_arguments(&prepared, entry, json,
  labels, heap_limit)`: a model's `run_harness` arguments decoded through the parameter schemas
  for a harness of any source, refused when a parameter type holds trusted text.
- At run time, a frame entering an authored package's harness never holds secrets (asking is
  refused; inherited `sees` drops them), may hold the main conversation only as a declared
  `@task` entry, rewrites any error leaving it (no authored tag or site as trusted text), and
  keys caches and package state by its package. A repeated top-level key in a model's
  arguments is refused (`ArgumentsError::Repeated`).

`HOST_API_VERSION` stays 3 (the `Host` trait and the types crossing it are unchanged),
`TAPE_VERSION` 3 and `IR_VERSION` 2 (the canonical form is unchanged; the closure text has its
own `ratio-closure 1` line). `STAGE` is 21.

Stage 23 (Ratio's part) adds the built-in packages: `std/` at the root of the repository holds one
folder per package (`std/<name>/main.ratio`, layout and manifest in [`std/README.md`](../../std/README.md)),
and `build.rs` embeds every `.ratio` file with `include_str!`, so a change to any of them rebuilds
the library. `ratio::std_packages()` lists them (`StdPackage`: name, `StdFile` path and source,
`version()`), `ratio::StdRegistry::embedded()` is the `Registry` a `Loader` takes as its built-in
registry (it answers only for `Source::Std`), and `ratio::std_manifest_problems` is the manifest
rule `ratio check --std` applies. An empty `std/` gives an empty list. `tests/builtin.rs` tests
the mechanism on a fixture tree (`tests/fixtures/std/`, never shipped) and loads and checks every
embedded package; `tests/examples.rs` runs the `examples` conformance category
(`conformance/examples/`, one folder per example of chapters 08 and 09, each equal to its
specification block, checked as `std:<name>` or `user:<name>`).

A plain `model.chat` returns the `ModelReply` record its signature promises (it returned the
reply's text), and is taped as the host's reply facts (text, usage, finish) from which live and
replay both build it: `TAPE_VERSION` 8 (the `Host` trait and `HOST_API_VERSION` are unchanged).
`Finish` joins the runtime enums.

Host API 5 (R-HOST5) carries a model's tool calls: `ModelResponse::tool_calls` (`ToolCall`: id,
name, labelled JSON arguments, in the model's order) and `Finish::ToolCalls` reach the program as
`model.chat`'s `ModelReply.tool_calls`; `ChatRequest::tools` is the set a `model.chat` offers; a
host answers `tools.dispatch`, `tools.dispatch_all` and `tools.refuse` with typed `ToolResult`s
(`ok`, `failed`, `denied { by }`, `blocked { hook }`, `refused { reason }`), which the interpreter
pairs with the calls by id. `HOST_API_VERSION` 5 and `TAPE_VERSION` 9 (a version 8 tape still
replays); `Outcome` joins the runtime enums. Spec draft 0.47.

Host API 6 (R-TC) carries the hard thinking cap: `ModelRequest::thinking_cap` and
`ChatRequest::thinking_cap` (the resolved `thinking.budget_tokens`) and `Card::thinking_cap` (the
backend can enforce one); a backend that cannot gets a once-per-site `log.warn`. `HOST_API_VERSION`
6; `TAPE_VERSION` stays 10 (a version 10 tape is unchanged by the cap). Spec draft 0.49.

Host API 9 adds opt-in typed agent reports and ordered image attachments. A host advertises
`offers_typed_agent_reports` for report operations and `supports_images` for each model
that accepts images through the image-specific generation, stream, chat and exact count
methods. The facade exports `ratio::Image` for hosts working with the typed attachments.

Host API 8 (R-HL/S8) carries the `commitments` operations: `OpFamily::Commitments`, a frame's
commitment keys (`Scope::commitments`, checked by `check_within`), and requests carrying the keys
the interpreter derived; a host's store keeps chapter 06's rules (append-only, one owner per
decision key, compare and set), with `ratio_eval::commitments::store::Store` as the reference.

Host API 9 (R-HL/S9) adds dedicated host hooks for commitment refinement. `Host::operate_refinement`
is default-deny and is the only route for the private refinement operations; they never fall
through to generic `Host::operate`. The read-only `refinement_snapshot` and
`verify_refinement_commit` hooks are also default-deny. A supporting host binds evidence to its
own turn, frame and exact effect, revalidates the receipt and target keys, and journals an atomic
compare-and-set result before reporting success. `TAPE_VERSION` stays 10. No experiment or model
training is implied by this API.

Host API 7 (R-HL/S1) carries Ratio tools, harnesses declared with `tool` that a model calls as
tools: `ChatRequest::ratio_tools` (each a `RatioTool`: name `ratio__<package>__<tool>`,
description, parameter schema) is sent beside the engine's specs; `Host::offers_ratio_tools`
(default `false`) gates them, and `evaluate_with` refuses a program that declares a tool on a host
that does not offer them (`StartError::RatioTools`); a dispatch whose calls include routed ones
carries `answered` (`ToolInvocation::answered`), which the host appends unchanged and does not run.
New checker code `C0060`; the IR's additive `tool` kind changes no existing hash. `TAPE_VERSION`
stays 10. Spec draft 0.50.

Obligations and invariants (R-HL/R6, spec draft 0.51) let a package declare the checks its
effects need (`obligation before(write_file) requires refuse_injected(path, diff)`) and the
regions no change may touch (`@invariant`). This is an obligation check, not a verification: the
checker enforces dominance, pinned arguments and no handler (`C0061`, `C0062`), lints weakenable
gates (`C0063`) and the `canary` field (`C0064`), and exposes each package's hashed guarantees
(`Checked::guarantees`, compared with `ratio_check::weakenings`) and its verdict
(`Checked::verdicts`). No host or tape change.

The static effect class `model` (R-RT/EFFECT, spec draft 0.52) lets a `fn` or harness declare
`effects: model`: the checker then allows its body, and everything it uses, only model calls,
a few engine reads and pure computation (`C0066` for anything else, `session.stream`,
`memory.remember`, `state` writes, `think.clarify` and `agents.spawn` among it), and exposes the
class (`Checked::effect_class`) for gates that need a model-only thought. Additive: no IR, tape or
host change.

Slice S adds the section sugar, the `priority n` clause and the `examples` section, with the
parse code `P0014` and the checker code `C0059` (both provisional), and the `include-inline`
section kind a `priority` clause lowers to. Only a package that uses the clause gets a new hash;
no `HOST_API_VERSION`, `TAPE_VERSION` or `IR_VERSION` change.

Slice X adds `model.example_pool`, `model.examples` and `model.examples_framed` (verified pools of
few-shot examples, chosen by similarity or tag) with the `Example`, `ExamplePool`, `ExampleSelect`
and `ExampleOrder` shared types, and bumps `TAPE_VERSION` to 7 for the `select` event (the `Host`
trait and `HOST_API_VERSION` are unchanged). Spec draft 0.40.

Slice G2 adds `think.answer_from` with the `Passage`, `PassageAnswer` and `InsufficientWhy` shared
types; no `HOST_API_VERSION`, `TAPE_VERSION` or `IR_VERSION` change. Spec draft 0.39.

Slice G1 adds the `Quote` type, `GenOpts.quote`, `text.locate`, `Rated.quotes` and the checker
codes `C0054` and `C0055`; no `HOST_API_VERSION`, `TAPE_VERSION` or `IR_VERSION` change. Spec
draft 0.38 (`ratio-eval`'s README has the details).

Slice R adds `model.generate_rated`, `model.cascade` and `C0053`, and
bumps `TAPE_VERSION` to 4 for the cascade's `cap` event (the `Host` trait and
`HOST_API_VERSION` are unchanged; `ratio-eval`'s README has the details). Spec draft 0.34.

Slice D bumps `HOST_API_VERSION` to 4 and
`TAPE_VERSION` to 5, in one bump each: the model card's decoding capabilities
(`Card::structured`, `Card::logprobs`), `GenOpts.decoding` with `ModelRequest::require_schema`,
the mechanism a host reports (`ModelResponse::constrained`), a typed `Host::count_tokens` (the
model, an `Option<EffectCtx>`, a `TokenCount` with its method) and `count` entries on the tape,
and no `Prompt` value crossing the trait (`ChatRequest::instructions`, `Operation::rendered`).
`ratio-eval`'s README has the details. Spec draft 0.36.

Slice C adds `model.prioritize` and `model.fit` and bumps `TAPE_VERSION` to 6 for the `fit`
event (the `Host` trait and `HOST_API_VERSION` are unchanged). Spec draft 0.37.

`tests/spec.rs` keeps the implementation and the specification beside it in step: `SPEC_DRAFT`
must match `spec/README.md`; every conformance directory must name, in
`conformance/spec-map.txt`, chapters and headings that exist; `conformance/builtins.txt` must
equal what it generates from chapter 06's built-in tables (name, signature, Needs, and the cost
class of each pure `data` built-in); and each implemented `text` and `re` built-in must have its
chapter 06 class (the `re` built-ins are charged `product`, a proposed erratum). After changing
chapter 06, regenerate the file with:

```sh
RATIO_BLESS=1 cargo test -p ratio-lang --test spec builtins
```
