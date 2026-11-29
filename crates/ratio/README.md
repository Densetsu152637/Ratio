# ratio (package `ratio-lang`)

The public facade of Ratio, the programming language for agent harnesses. A host such as
Imperium depends on this crate alone and reaches the language through the `ratio` library; the
crates behind it are implementation details.

Today it re-exports the token reader (stage 1) and the parser (stage 2) of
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
`ratio::Limits`). Stage 7 adds the `text` and `re` built-ins and the offload pool
(`ratio::interp::Pool`, `Evaluation::offload_to`). It also names the specification draft
(`SPEC_DRAFT`), the stage reached (`STAGE`) and its own version (`VERSION`, which `ratio
--version` prints). The rest of the standard library joins it in later stages; chapter 10 of the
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
(the canonical form gained the built-in prompt texts' digests). `STAGE` is 12.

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
