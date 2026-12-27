# Testing and scoring harnesses: `ratio test` and `ratio eval`

Slice T (specification draft 0.32). This page
describes what the code does; chapters 03, 06 (`eval`) and 10 of the specification state the
rules.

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
result fails the test), `--with <path>` (repeatable: another package registered beside the one under
test so its `import user:<name>` resolves; those packages are checked, and a check error in one
blocks the run, but their own tests do not run; a package named like the target or an earlier one is registered as `<name>_2` (the target keeps
its name); refused
with an embedded `--std <name>`; a folder named like an embedded built-in package overlays it, as a
`--std` folder does) and `--json` (`{ package, build_hash, tests: [{ name, outcome, kind?,
steps, model_calls, tool_calls, tokens, message?, site? }], passed, failed }`) are the other
options. The library function is `ratio::test::run` (and `ratio::test::run_std` for an
embedded package), which a host such as Imperium calls for `imperium harness test`.

### The test build

Lowering with tests (`ratio::lower_tests`) turns each block into a nullary function of its own
module, so a test sees that module's private items. The block's item slot holds it, marked
`test`; the canonical form leaves it out, and its nodes are numbered after every node of the
package. So the package's IR hash, its closure hash and every site id are those of the build
without tests: adding or editing a test never changes a hash. The overlay has its own digest
(`ir::Package::overlay_hash`); the **build hash** in the report is `sha256(IR hash ‖ closure hash ‖
overlay digest)`, so editing an imported package changes it. Tests are reported in module order (by path), then source order; a test of a module
other than the entry is named `<module path>::<name>`.

### What a test runs in

Each test is the entry of a session at the path `test@<index>`: the default limits, no budget
but what its `with` blocks set, unattended (`session.ask` raises `Question`), `sees` only
`secrets`, and the seed `sha256("ratio-test" ‖ build hash ‖ name)`. Seeing `secrets` lets a
test hold a labelled value (a reply scripted `secret: true`) and check where it may go; a test
has no authority (every effect is answered from its own script), so nothing is widened by it.
The testing host's wall clock starts at 2026-01-01T00:00:00Z for every test and for its
replay, advancing a millisecond per reading; timers fire at once.

Models: a model named `local` or `local:<name>` is a local scripted model, which may take a
labelled prompt; every other is hosted, and a labelled prompt to it is refused
(`Denied { by: secrecy }`). All are priced at zero unless the script says what a reply cost.
A routed reference (`model.route(location: local)`) cannot be told apart: it
reaches every host as the frame's or the default model, with the route only in its options, so
the guard treats it as hosted (see the deviations below).

The testing host answers `tools.has(name)` `true` for exactly the tools the test has scripted with
`eval.script_tool` (an empty list of results names one), and `false` for the rest.

The testing host answers `trust` and `as_task` with the value itself, so **tests do not
exercise trust-site policy**: an engine's audit or refusal of a trust site is the engine's to
test.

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

`eval.script_agent([ScriptedAgentReply])` answers typed subagents (`agents.spawn_as`,
`join_as`, `delegate_as`): by `label` (the call's `SpawnOpts.title`), else in order, with a
`json` report or `reports` (one per attempt), `refused`, `error` or `unfinished`. No agent
runs. `eval.agent_calls()` returns the calls the host received: order, `phase:` group, label,
brief and digest, model options, reply schema, attempts and repair feedback. The brief,
group, label and each feedback item are untrusted text. Tests can compare and search them
directly. An unscripted call fails the test, even if the program catches it:

```ratio
test "a report that breaks the schema is refused" {
  eval.script_agent([{ label: "runtime", json: { ok: "yes" } }])
  let answer = try {
    let _ = agents.delegate_as::<Verdict>("Inspect", opts: { title: "runtime" }, repairs: 1)
    "accepted"
  } catch error {
    "refused"
  }
  assert_eq(answer, "refused")
  assert_eq(eval.agent_calls()[0].attempts, 2)
}
```

The rules are in chapter 06 (`eval`, *Scripted agents*); `std/workflow/main.ratio` tests
`parallel`, `pipeline` and `loop_until_dry` this way.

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
is at most 16 MiB and nested at most 128 deep, and a test reads at most 64 MiB of fixtures in
all (`MAX_FIXTURE_TOTAL`: a fixture's value is built before the machine's heap sees it, so this
bounds that memory however often a test reads); it comes back as `Json`. A golden compares with
line endings normalised to `\n`; a mismatch fails the test with a line diff (at most 200
lines), and `--update-golden` writes the file instead.

Confinement: a name is `[a-z0-9][a-z0-9_.-]{0,63}`, without `..` or a final `.`, and never a
Windows device name (`con`, `prn`, `aux`, `nul`, `com1` to `com9`, `lpt1` to `lpt9`), on every
platform. Every component from the package folder down is read with metadata that does not
follow links, and a symbolic link, a junction or any other reparse point is refused. The file
is opened without following a link (`O_NOFOLLOW` on Unix, `FILE_FLAG_OPEN_REPARSE_POINT` on
Windows) and its handle checked again; on Unix a file with another name (a hard link) is
refused. A golden is written to a new file created exclusively in the golden folder (never
following a link), the folder is checked again just before the rename, and the file is then
renamed over the target, so a link there is replaced, not written through.

**What bounds a test.** Its steps, heap and call depth are the default limits; its file reads
are the fixture bounds above and goldens of at most a string's limit; a golden diff is
quadratic only up to a fixed size; nothing else reads or writes files, and no tool runs. The built-in
packages' `fixtures/` and `golden/` are embedded read-only beside their sources; their goldens
are updated only from the source folder.

### Every test runs twice

The recorded tape is replayed against a fresh testing host under a permuted completion order;
the outcome, the step total and every recorded decision must agree, else the test fails as
`nondeterministic` with the divergence.

### Resume checks

For each passing case, `ratio test` journals the recording and snapshots the testing host at the
header, which is cut one, and after every unfinished tape line through ordinal eight, then after
powers-of-two line ordinals. The terminal end line is not a cut. It resumes every sampled prefix
with a fresh testing host restored from that cut's fixture state and typed effect history. The
probe accepts a repeated start only when the scheduler reports a permitted reissue for the
same typed effect and the continuation records the matching marker. It restores only scripted
prompt answers completed by the cut and keeps pending prompts live. It checks resumed fixture
scripts, expectations, and golden updates. A replay-equivalent cut must reproduce the original
terminal reply digest.

A cut immediately after a synthetic model admission can instead end in a budget refusal. The
runner requires the exact typed retry, full settlement of its interrupted reservation, a refusal
of that same retry in the charged budget dimension, and no new host starts. It verifies the
joined terminal budget digest by permuted Complete replay and a second restart after the refusal.

All joined tapes are replayed under a deterministic permutation with divergence checked before
and after evaluation. For the first sampled prefix, the runner also samples the first new
checkpoint in its continuation and resumes again. A complete recording or continuation is not
itself treated as a restart. These are in-process synthetic checks of the Ratio library. They do not restart a
daemon or use real models or external tools. Their presence in source does not establish a passing
test run.

The five replay conformance programs have explicit resume expectations in
[`conformance/replay/resume-expectations.txt`](../conformance/replay/resume-expectations.txt).
The list distinguishes all unfinished lines from boundary cuts and records expected terminal
results and tool or operation start counts where applicable.

Focused integration cases exercise boundaries that the runner sampler does not force. The
[admission tests](../crates/ratio-eval/tests/resume_admissions.rs) cover a model waiting without a
hold, an embed give-back before and after a wait, and a two-reservation tool refusal on each side
of its give-back. They run three deterministic permutations and resume the joined tape again.
The [cache tests](../crates/ratio-eval/tests/resume_cache_cuts.rs) cut after a cache wait, a
waiter's leave, and a producer promotion. They check the cancelled waiter, promoted waiter, and a
second resume after the first continuation appends a promotion. The
[width tests](../crates/ratio-eval/tests/resume_width.rs) cover a nine-read fanout with widths
one and two under seventeen odd permutation seeds, plus
recorded race, parallel failure, and fold decisions under the same seed set. Separate runner unit
fixtures cover wall-clock reads around cache work, an expired cache entry, and combined cache and
clock events. These descriptions reflect the test code. Results remain unverified here.

The [line-kind tests](../crates/ratio-eval/tests/resume_line_kinds.rs) cover sequential `frame`,
`clock`, `reading`, cache, state, sleep, and output lines, then fit and select decisions, race and
parallel decisions, skipped branches, and a timeout reached on a second resume. Dedicated cache
and admission tests own `cache_wait`, `cache_leave`, `cache_promote`, `cap`, `refuse`, and `wait`
contention boundaries. The model-wait, embed, tool-refusal, cache, width, and line-kind suites are
focused integration coverage rather than a claim that every possible tape line or interleaving is
covered. RH-16 daemon restart validation remains separate.

## `ratio eval`: scored suites

```sh
ratio eval pkg/evals/smoke.json --json             # answers from each task's ratio_fixtures.model
ratio eval pkg/evals/smoke.json --keep-tapes tapes # keep each run's tape
ratio eval pkg/evals/smoke.json --replay tapes     # replay them strictly
ratio eval pkg/evals/smoke.json --baseline old.json
ratio eval suite.json --harness pkg --no-wall      # a suite kept outside the package's evals/
```

A suite file names the task file (JSON Lines: `id`, `text`, `ratio_fixtures`, `expected`), the
entry (`turn` or `task`), `runs` (1 to 20), the scorer (`"<path>#<function>"` of a separate
package, the path relative to the suite file, or `"self"` for the run's own `eval.score`s),
`pass_at`, and the `limits` and `budget` of every run. The scorer is a public
`fn(task: EvalTask, run: RunRecord) -> Float`, run in its own frame with no tools and `sees`
empty, pinned in the report by its closure hash; a score outside 0..1, or `NaN`, makes the run an
error. `ratio eval` refuses a scorer with the same source folder as the package under test (one in a folder
below it, such as `evals/scorers/`, is a separate package). A baseline is compared by the scorer's
hash and function, not by how its path is spelled; a task file with no task is refused.
A scorer may call `model.judge` and the rest of `model`; those calls answer from the task's
`ratio_fixtures.scorer_model` and are reported as a scoring ledger apart from the run's. A reply
a run labelled secret is shown as `[secret: <digest>]` and never reaches the scorer (the run is
an error, `Denied { by: sees }`). The report gives, per run, the score, `pass`, tokens, cost, calls, steps and wall time (taken
from the run's tape, so a replay reports what the recording did), and per suite the pass rate
with its Wilson 95 % interval, the share of tasks passing every run, mean and median tokens
and cost per task, cost per passing run and p50 and p90 wall times; `--no-wall` leaves the
wall times out, and the same tapes then give the same report byte for byte. Without `--json`
the same figures print as text: per task its runs, then the suite's figures. A replay is strict:
a changed prompt, or other limits or budget than the tape was recorded under, makes that run an
error (`Replay`), which shows that a change reaches the model.

`--baseline` compares only reports with the same task set, scorer, `runs`, `pass_at`, `limits`
and `budget` (else it names the field and exits 1). A task passes when strictly more than half
its runs pass (a tie does not). The comparison lists the tasks improved, regressed and
unchanged, the exact two-sided sign test on the discordant ones, and the ratios of mean cost
and mean tokens with a paired bootstrap 95 % interval (10,000 resamples, seeded from the two
reports' digests, so the same two reports give the same comparison); the ratios are of the sums
of each task's mean, and a baseline whose mean is 0 has no ratio. It prints numbers and task ids
and never a verdict word, as text or with `--json`. Live scoring is the engine's
(`imperium run --suite`), through the same library (`ratio::suite`); the contract is chapter 08's
*Running a suite live*.

## Choices the specification states

These were decided at review; draft 0.32 of the specification states them:

- A test's frame sees `secrets` (not empty), so secrecy paths can be
  tested; a test has no authority, so nothing widens.
- A test runs as the entry of a session at `test@<index>` (an entry frame), not a frame of a new
  kind `test`, which would need a change to the machine.
- `ScriptedReply.tool_calls` is refused (`Invalid`) unless empty: the testing host does not script
  tool calls yet (`ScriptedHost` does, with `Scripted::with_tool_calls`). `finish` takes `stop`, `length` and `cancelled` only;
  `error` takes the kinds a host raises (`ModelFailed`, `SchemaMismatch` as `ModelFailed`,
  `ToolFailed`, `RateLimited`, `Timeout`, `NotFound`, `Invalid`, `Unsupported`, `Denied`).
- In a concurrent branch a reply named by `attempt` or `sample` also names its call, not only
  one with `when` (what `model.generate_n` and `think.self_consistency` need).
- The script built-ins are secrecy sinks as well as engine effects.
- A test's cost is bounded in CPU by the limits, and memory and file
  reads are bounded too, by the fixture bounds (16 MiB each, 64 MiB per test) and the golden
  read bound, as "What bounds a test" above says.
- The testing host answers `trust` and `as_task` with the value; `eval.mode` is not answered
  (`Unsupported`).
- Local models are named (`local`, `local:<name>`); a routed reference reaches no host as its
  route (the bridge names it by the frame's or the default model), which a later host API should
  carry.
- A suite's report gives each run's tokens as one total: a tape keeps no split of input and
  output, and a replay must report what the recording did. `cost_per_pass` is the total cost
  over the passing runs; a scorer's model calls are scripted from `ratio_fixtures.scorer_model`;
  kept tapes are named `<task id>.<run>.jsonl`; a suite run's frame, like a test's, sees
  `secrets` only.

Slice E (draft 0.36) completed the suites: `ratio::suite::run` takes a `RunHost` (scripted, or a
replay of tapes) and not a host factory, since a live host's session, `eval.*` notes
and usage readback are the engine's to specify; the text report and comparison, the scorer-in-
package refusal and the corpus below are E's.

The corpus is `conformance/tests/` (each file's header says how many tests pass and which fail
with what) and `conformance/suites/` (scripted suites and their expected reports: three tasks
over a separate scorer and a comparison with one regressed task; a `@task` entry scored by
`"self"`; a judge-scored suite; a secret reply; scorers that break the 0..1 rule).
