# Testing and scoring harnesses: `ratio test` and `ratio eval`

Slice T of the finer-control design (`docs/design/llm-control.md`, on its own branch until it merges; TS-1 to TS-5). This page
describes what the code does; the specification's own text is updated by the errata the slice
lists, in a later draft.

## `ratio test`

```sh
ratio test path/to/package/                 # a folder package: its main.ratio
ratio test harness.ratio                    # a one-file package
ratio test --std std/default                # a built-in package's folder, as `std:default`
ratio test --std default                    # the embedded copy, with its read-only data
ratio test --json --filter when --jobs 4 harness.ratio
```

The package is checked as `ratio check` checks it; with errors, no test runs (exit 1). Then
every `test "name" { … }` block runs, recorded and then replayed, against the **testing host**.
Exit status 0 when every selected test passed, 1 when one did not, 2 for a usage error or an
unreadable path. `--update-golden`, `--keep-tapes <dir>` (each tape as `test@<index>.jsonl`
with the build's hash in `build_hash`), `--strict-script` (an unused scripted reply or tool
result fails the test) and `--json` (`{ package, build_hash, tests: [{ name, outcome, kind?,
steps, model_calls, tool_calls, tokens, message?, site? }], passed, failed }`) are the other
options. The library function is `ratio::test::run` (and `ratio::test::run_std` for an
embedded package), which a host such as Imperium calls for `imperium harness test`.

### The test build

Lowering with tests (`ratio::lower_tests`) turns each block into a nullary function of its own
module, so a test sees that module's private items. The block's item slot holds it, marked
`test`; the canonical form leaves it out, and its nodes are numbered after every node of the
package. So the package's IR hash, its closure hash and every site id are those of the build
without tests: adding or editing a test never changes a hash. The overlay has its own digest
(`ir::Package::overlay_hash`); the **build hash** in the report is `sha256(IR hash ‖ overlay
digest)`. Tests are reported in module order (by path), then source order; a test of a module
other than the entry is named `<module path>::<name>`.

### What a test runs in

Each test is the entry of a session at the path `test@<index>`: the default limits, no budget
but what its `with` blocks set, unattended (`session.ask` raises `Question`), `sees` empty, and
the seed `sha256("ratio-test" ‖ build hash ‖ name)`. The testing host's wall clock starts at
2026-01-01T00:00:00Z for every test and for its replay, advancing a millisecond per reading;
timers fire at once. Every model is a hosted one (so a secret is never sent to one), priced at
zero unless the script says what a reply cost.

### Scripts

`eval.script_model([ScriptedReply])` queues model replies. A call takes the first reply whose
`when` is a substring of the request text (the system text, then each message's role and
text, joined with blank lines), else the first without `when`; `attempt` and `sample`, when
given, must match the request's attempt (`model.generate_n` numbers its samples so) and the
index of the innermost branch the call is made in (`think.self_consistency` samples in
branches). `usage`, `tokens` (they must concatenate to the text), `secret` (the reply carries
the test label), `finish` and `error` say what the reply is. A call no reply answers fails the
test, naming the request's `model.prompt_hash` and its first 200 characters.

`eval.script_tool(name, [ScriptedToolReply])` queues tool results: a call takes the first whose
`when` its arguments contain (each key present with an equal value). No tool ever runs; a tool
call with no scripted result fails the test.

In a concurrent branch (`par`, `race`, a built-in's samples) a script call raises `Invalid`,
and a model or tool call takes only a reply that names it (`when`, `attempt` or `sample`); none
or several different ones fail the test. So which branch gets which reply never depends on
timing.

**Who refuses the script built-ins.** They are engine effects (`operate` operations of family
`Eval`), and they are refused twice: the interpreter's guard raises `Invalid` before any host is
asked unless the evaluation carries the **test flag**, which only the test runner sets (no host
and no program can); and every host but the testing host answers them `Invalid` (the host
contract suite's `scripts` case). Being effects, they are refused in constants (`C0016`). They
are secrecy sinks too, so a labelled value cannot be scripted back as an unlabelled reply.
`eval.fixture` and `eval.golden` keep their behaviour outside tests.

### Fixtures and goldens

A folder package keeps them in `<dir>/fixtures/<name>.json` and `<dir>/golden/<name>.txt`; a
one-file package `<stem>.ratio`, in `<stem>.fixtures/` and `<stem>.golden/` beside it. A fixture
is at most 16 MiB and nested at most 128 deep; it comes back as `Json`. A golden compares with
line endings normalised to `\n`; a mismatch fails the test with a line diff (at most 200
lines), and `--update-golden` writes the file instead.

Confinement: a name is `[a-z0-9][a-z0-9_.-]{0,63}`, without `..` or a final `.`, and never a
Windows device name (`con`, `prn`, `aux`, `nul`, `com1` to `com9`, `lpt1` to `lpt9`), on every
platform. Every component from the package folder down is read with metadata that does not
follow links, and a symbolic link, a junction or any other reparse point is refused. A golden
is written to a new file created exclusively in the golden folder (never following a link),
then renamed over the target, so a link there is replaced, not written through. The built-in
packages' `fixtures/` and `golden/` are embedded read-only beside their sources; their goldens
are updated only from the source folder.

### Every test runs twice (TS-3)

The recorded tape is replayed against a fresh testing host under a permuted completion order;
the outcome, the step total and every recorded decision must agree, else the test fails as
`nondeterministic` with the divergence.

## `ratio eval`: scored suites (TS-4, TS-5)

```sh
ratio eval pkg/evals/smoke.json --json             # answers from each task's ratio_fixtures.model
ratio eval pkg/evals/smoke.json --keep-tapes tapes # keep each run's tape
ratio eval pkg/evals/smoke.json --replay tapes     # replay them strictly
ratio eval pkg/evals/smoke.json --baseline old.json
```

A suite file names the task file (JSON Lines: `id`, `text`, `ratio_fixtures`, `expected`), the
entry (`turn` or `task`), `runs` (1 to 20), the scorer (`"<path>#<function>"` of a separate
package, the path relative to the suite file, or `"self"` for the run's own `eval.score`s),
`pass_at`, and the `limits` and `budget` of every run. The scorer is a public
`fn(task: EvalTask, run: RunRecord) -> Float`, run in its own frame with no tools and `sees`
empty, pinned in the report by its closure hash; a score outside 0..1 makes the run an error.
The report gives, per run, the score, `pass`, tokens, cost, calls, steps and wall time (taken
from the run's tape, so a replay reports what the recording did), and per suite the pass rate
with its Wilson 95 % interval, the share of tasks passing every run, mean and median tokens
and cost per task, cost per passing run and p50 and p90 wall times; `--no-wall` leaves the
wall times out, and the same tapes then give the same report byte for byte.

`--baseline` compares only reports with the same task set, scorer, `runs`, `pass_at`, `limits`
and `budget` (else it names the field and exits 1). A task passes when strictly more than half
its runs pass (a tie does not). The comparison lists the tasks improved, regressed and
unchanged, the exact two-sided sign test on the discordant ones, and the ratios of mean cost
and mean tokens with a paired bootstrap 95 % interval (10,000 resamples, seeded from the two
reports' digests). It never prints a verdict. Live scoring is the engine's
(`imperium run --suite`), through the same library (`ratio::suite`).

The corpus is `conformance/tests/` (each file's header says how many tests pass and which fail
with what) and `conformance/suites/` (a scripted suite, its expected report and a comparison
with one regressed task).
