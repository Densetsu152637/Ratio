# `eval`: tests, metrics and the record and replay seam

These built-ins serve three readers: a harness that verifies its own work against tests, an
evaluation run (`imperium run --headless --json --harness …`, chapter 08) that scores harnesses,
and the package's own `test` blocks, which run against a scripted host.

## Verifying work

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `eval.run_tests` | `(command: Str, format: TestFormat = auto, timeout: Duration = 600s) -> Untrusted<TestReport>` | Runs a test command through `run_command` and parses its output: `auto` recognises cargo test, pytest, Jest and Vitest, Go test, TAP and JUnit XML written to stdout. `{ passed: Int, failed: Int, skipped: Int, ok: Bool, cases: [{ name, status: pass \| fail \| skip, message? }], exit_code, raw }`. Parsing never fails: unrecognised output gives `cases: []` and `ok` from the exit code | `Denied`, `Timeout` | `tool:run_command` |

## Recording results

Metrics, scores and labels are journalled as `ratio_metric` events and, in a headless run, appear
in the output's `ratio.metrics` (chapter 08).

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `eval.metric` | `(name: Str, value: Float, tags: Map<Str, Str> = {}) -> ()` | Records a named measurement (counts, latencies, rounds used) | `Invalid` (`NaN`) | `effect` |
| `eval.score` | `(name: Str, value: Float, reason: Untrusted<Str>? = none) -> ()` | Records a score in 0..1 the harness assigns to its own result (for example, the fraction of tests passing); scorers may use it or ignore it | `Invalid` (out of range) | `effect` |
| `eval.label` | `(key: Str, value: Str) -> ()` | A run-level label (the strategy chosen, the branch taken) | — | `effect` |
| `eval.expect` | `(cond: Bool, name: Str) -> Bool` | A soft assertion: records `name` as passed or failed and returns `cond`, without raising | — | `effect` |
| `eval.timer` | `<T>(name: Str, f: fn() -> T) -> T` | Runs `f` and records its wall time as a metric | Errors of `f` | `effect` |

## The headless task

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `eval.task` | `() -> EvalTask?` | In a headless run, the task: `{ id, text, raw: Json }` (`text` is the task's prompt) (the task file's other fields, as `task.raw` in the output; the host builds `raw` from the task file's text with `Value::json_from_str`, chapter 10); `none` in an ordinary session | — | `engine` |
| `eval.is_headless` | `() -> Bool` | Whether the session is an evaluation session | — | `engine` |
| `eval.fixture` | `(name: Str) -> Json` | A named fixture: in a headless run, `ratio_fixtures.<name>` of the task file; in `test` blocks, the package's fixture (*Fixtures and goldens in tests*, below), as `Json` (so untrusted; a host builds it with `Value::json_from_str`, chapter 10) | `NotFound`, `Invalid` (name, path, size, nesting) | `engine` |

## Record and replay

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `eval.mode` | `() -> TapeMode` | `live`, `record` or `replay` (chapter 01) | — | `engine` |
| `eval.tape` | `() -> TapeInfo?` | `{ path?, entries, replayed, diverged }` when a tape is in use | — | `engine` |
| `eval.golden` | `(name: Str, value: Untrusted<Str>) -> Bool` | In `test` blocks: compares with the package's golden (*Fixtures and goldens in tests*, below); a mismatch returns `false` and fails the test; `--update-golden` writes the file and returns `true`. Elsewhere records the value as a metric attachment and returns `true`. A secrecy sink | `Denied { by: secrecy }`, `Invalid` (name, path) | `effect` |

## Scripting the host in tests

The scripting built-ins (`eval.script_model`, `eval.script_tool`, `eval.script_agent` and
`eval.agent_calls`) are **test code only**: the checker accepts one, called or named as a value,
only where it is written inside a `test` block, closures in the block included, and reports
`C0072` anywhere else. Code outside a `test` block, a helper function of the same file or a
dependency included, can therefore neither script its own answers nor find out from one of these
that it is under test. A helper returns the replies (`[ScriptedAgentReply]`, say) or takes the
calls (`[AgentCall]`) as a parameter, and the `test` block makes the call.

The script built-ins are engine effects (`operate` operations of family `Eval`) and secrecy
sinks. At run time they are refused twice more: the interpreter raises `Invalid` for either before any host is
asked unless the evaluation carries the **test flag**, which only the test runner sets (no host
and no program can); and every host but the testing host answers them with `Invalid` (the host
contract suite checks it). Being effects, they are refused in constants, configuration and
`state` (`C0016`); in a concurrent branch they raise `Invalid` (chapter 03, *Tests*).

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `eval.script_model` | `(replies: [ScriptedReply]) -> ()` | Appends to the test's model script. A call takes the first queued reply whose `when` is a substring of the **request text** (the system text, then each message's role name and text, joined with blank lines), else the first queued reply without `when`; a reply's `attempt`, when given, must equal the request's attempt (`model.generate_n` gives each sample its index), and its `sample` the index of the innermost branch the call is made in (`think.self_consistency` and `think.best_of` sample in branches). A call no reply answers fails the test, naming the request's `model.prompt_hash` and its first 200 characters. `usage` defaults to the input counted by the test tokenizer, output `⌈bytes / 4⌉`, cost 0; `tokens` must concatenate to the reply's text; `secret: true` labels the reply with the test label source; `finish` is `stop`, `length` or `cancelled`; `error` is a kind a host raises (`ModelFailed`, `SchemaMismatch` as `ModelFailed`, `ToolFailed`, `RateLimited`, `Timeout`, `NotFound`, `Invalid`, `Unsupported`, `Denied`). A reply with `tool_calls` is refused until a host API carries tool calls in a model reply | `Invalid` (no test flag; not under the testing host; in a concurrent branch; a reply it cannot answer with) | `engine` |
| `eval.script_tool` | `(name: Str, replies: [ScriptedToolReply]) -> ()` | Appends results for a tool. A call takes the first queued result whose `when` is contained in its arguments (every key of `when` present with an equal value); its value is `text` (`ok: true`), else the failure (`Denied { by: denied }`, or `ToolFailed`). A tool call with no scripted result fails the test ("no scripted result for `<tool>`"); no tool ever runs. Naming a tool, even with an empty list, is what makes `tools.has(name)` answer `true` in the test (see below) | `Invalid` (as `script_model`) | `engine` |
| `eval.script_agent` | `(replies: [ScriptedAgentReply]) -> ()` | Appends to the test's agent script, which answers `agents.spawn_as`, `agents.join_as` and `agents.delegate_as` (see *Scripted agents*, below). A call with no scripted reply fails the test, naming it | `Invalid` (as `script_model`; a reply that does not give exactly one ending) | `engine` |
| `eval.agent_calls` | `(max_brief: Int = 4096) -> [AgentCall]` | The typed subagent calls made so far, as the testing host received them. `brief` is `none` for a brief longer than `max_brief` bytes; `brief_digest` is always given | `Invalid` (no test flag; not under the testing host; in a concurrent branch; `max_brief` below 0) | `engine` |

**Scripted agents.** `agents.delegate_as` is one `agents.spawn_as` followed by its
`agents.join_as`, so one scripted reply serves all three. A spawn takes the first queued reply
whose `label` equals its `SpawnOpts.title` (the label `std:workflow` sets), else the first
without a `label`, and keeps it. A reply gives exactly one ending:

- `json`: the report the agent submits. `reports`: one submission per attempt, for a program
  that repairs. The last submission is submitted again, so an invalid report ends as
  `SchemaMismatch` once `repairs` are spent, and `[invalid, valid]` shows a repair;
- `refused: <DeniedBy>`: the host refuses to start the agent (`Denied { by }` at the spawn);
- `error: <ErrorKind>`: collecting the report raises that kind (as a scripted model reply's);
- `unfinished: true`: the agent stopped at its step limit without submitting a report, so
  collecting raises `Timeout`, as under every host (chapter 06, `agents`, *Unfinished tasks*). A
  typed report has no other place for this: a report type with its own `unfinished` field, such
  as `Report`, scripts it in `json`.

In a concurrent branch only a reply with the call's `label` answers, and several different
ones with that label fail the test, as for tools. A call no reply answers, and a `join_as` of
a task no scripted spawn started, fail the test even when the program catches the error. With
`--strict-script`, an unused reply or submission fails it too.

```ratio
type AgentCall = {
  order: Int,                      // 0 for the first spawn, in the order the host received them
  group?: Untrusted<Str>,          // the suffix of the first `phase:` tag in `SpawnOpts.tags`
  label?: Untrusted<Str>,          // `SpawnOpts.title`
  brief?: Untrusted<Str>,          // the brief: it may come from untrusted input
  brief_digest: Str,               // "sha256:<hex>"
  package?: Str, agent?: Str, model?: ModelRef, tier?: Tier, access?: Access, tags: [Str],
  schema: Json,                    // the reply schema the call asked for
  repairs: Int,
  attempts: Int,                   // submissions collected
  feedback: [Untrusted<Str>],      // the violations sent back to the agent
}

test "the runtime critic is asked for a Verdict" {
  eval.script_agent([{ label: "runtime", json: { ok: true, note: "fine" } }])
  let answer = agents.delegate_as::<Verdict>(
    "Inspect the runtime", opts: { title: "runtime", tier: strong })
  eval.expect(answer.ok, "the report reached the program")
  let calls = eval.agent_calls()
  assert_eq(calls.len(), 1)
  assert_eq(calls[0].label, "runtime")
  assert_eq(calls[0].brief, "Inspect the runtime")
  assert_eq(calls[0].tier, strong)
}
```

The recorded group and label come from the spawn options, and feedback can quote the
agent's submission. Tests may compare or search this text directly. Passing it to a
parameter of type `Str` requires an audited `trust`.

**`tools.has` in tests.** The testing host's tool set is the tools the test has scripted:
`tools.has(name)` answers `true` once `eval.script_tool(name, …)` has named the tool (an empty
list of results suffices, and using up the results does not remove the tool) and `false` for
every other name, however often it has been asked or called. The testing host ignores the
frame's tool scope, for `has` and for calls alike: a scripted tool is present and callable
whatever the frame's `tools` allow. A headless suite run (`ratio eval`) scripts no tools, so
there `tools.has` has no answer and raises `Unsupported`, as before. The answer is the test's own, so a
test of a harness that branches on `tools.has` scripts the tools it wants present and leaves
the rest out.

**Fixtures and goldens in tests.** A package whose entry is `<dir>/main.ratio` keeps them in
`<dir>/fixtures/<name>.json` and `<dir>/golden/<name>.txt`; a one-file package `<stem>.ratio`, in
`<stem>.fixtures/` and `<stem>.golden/` beside it. A fixture is at most 16 MiB and nested at most
128 deep, and a test reads at most 64 MiB of fixtures in all. A golden compares the text, line
endings normalised to `\n`; a mismatch returns `false` and fails the test; `--update-golden`
writes the file and returns `true`. Confinement:

- a name matches `[a-z0-9][a-z0-9_.-]{0,63}`, contains no `..` and does not end in `.`; a name
  whose stem is a Windows device name (`con`, `prn`, `aux`, `nul`, `com1` to `com9`, `lpt1` to
  `lpt9`) is refused on every platform;
- every component from the package folder down is checked with metadata that does not follow
  links: a symbolic link, a junction or any other reparse point is refused (`Invalid`); the file
  is opened without following a link and its handle checked again, and a file with another name
  (a hard link, where the platform can tell) is refused;
- `--update-golden` writes a new file created exclusively in the golden folder, never following a
  link, checks the folder again, then renames the file over the target, so a link at the target
  is replaced rather than written through; a missing golden folder is created;
- the built-in packages embedded in the library carry their `fixtures/*.json` and `golden/*.txt`
  read-only; `--update-golden` on an embedded package is refused ("update goldens from the
  source folder").

## Scored suites

A **suite** scores a package over a task set. The suite file (JSON) is `{ suite, entry: "turn" |
"task", tasks, runs, scorer, pass_at, limits?: { steps }, budget?: { cost, tokens } }`: `tasks` is
a JSON Lines file of `{ id, text, ratio_fixtures?, expected? }`, relative to the suite file;
`entry` runs the package's `@turn` entry with the task's text as the turn's message, or its
`@task` entry with it as the brief; `runs` (1 to 20) repeats each task; `limits` and `budget`
apply to every run, whose frame is unattended and sees `secrets` only.

The **scorer** is a public `fn(task: EvalTask, run: RunRecord) -> Float` of a separate package,
named `"<path>#<function>"` and pinned in the report by its closure hash, so the package under
test cannot grade itself; `"scorer": "self"` explicitly uses the mean of the run's own
`eval.score`s instead (the report names the scorer `self`, carries no scorer hash, and the text
form says the scores are the run's own). `ratio eval` refuses a scorer that is in the package
under test (the same source folder; a scorer in a folder below the package, such as
`evals/scorers/`, is a separate package and is allowed). The scorer runs in its own frame with no tools and `sees`
empty, its model calls (`model.judge` and the rest of `model`) charged to a scoring ledger of
its own and reported apart from the run's; a judge's spend is never the harness's. A labelled reply is refused before it reaches the scorer
(`Denied { by: sees }`), as is a labelled score; a score outside 0..1 or `NaN` makes the run an
error.

```ratio
type RunRecord = {
  reply: Untrusted<Str>, ok: Bool, error?: ErrorKind,
  scores: Map<Str, Float>, expectations: Map<Str, Bool>, labels: Map<Str, Str>,
  spent: Spent,
}
```

**The report** gives, per run, the score, `pass` (score ≥ `pass_at`), the reply (a labelled one
as `[secret: <digest>]`), tokens, cost, model and tool calls, steps, wall time, and the error or
stop reason; and per suite the pass rate (the mean over tasks of each task's passing share) with
a Wilson 95 % interval over tasks × runs, the share of tasks passing in every run, mean and
median tokens and cost per task, cost per passing run, and p50 and p90 wall time. Usage is what
the run's tape completes, so a replay reports what the recording did (a tape keeps tokens as one
total, so a suite reports input and output tokens together). Tasks are in id order and runs in
index order, and every number is written with six decimals, so the same tapes give the same
report apart from wall times. The report is written as JSON (one object, `--json`) and as text
for a person, which gives the same figures: per task its runs, then the pass rate and its
interval, the share of tasks passing in every run, mean and median tokens and cost per task, cost
per passing run (the suite's total cost over its passing runs), p50 and p90 wall time, and the
scoring ledger's total. A run whose entry raised is an error run: its score is `none`, it does
not pass, and the report names the error kind; a turn that ends other than `done` names its
status as the stop reason. A task file with no task is refused (a report over no tasks would pass
vacuously). A scorer's `RunRecord.error` carries the kind with its payload (`Denied { by }`,
`Budget { which }`, `User { tag }`); a raised run is not scored. A reply the run labelled secret is
shown as `[secret: <digest>]` in
every form, and a labelled reply is refused before the scorer, so a scorer or a judge never sees
it. In this repository `ratio eval` answers each task from its `ratio_fixtures.model` (a
`[ScriptedReply]`; a scorer's calls from `ratio_fixtures.scorer_model`; `--host scripted`, the
default) or replays tapes kept as `<task id>.<run>.jsonl` (`--replay <dir>`). A replay is strict:
a changed prompt, or limits or a budget other than those the tape was recorded under, diverges at
the first request or the first frame and makes that run an error (`Replay`), which shows that a
change reaches the model; a run with no tape stops the suite. A host of the caller's own, one per
run (`RunHost::Live`), gives the same report: Ratio records the run's tape over it and scores and
reports the run as it does a scripted one (chapter 10, *The public API*). Live scoring is the
engine's (chapter 08, *Running a suite live*).

**Comparing with a baseline.** Two reports compare only when the task set's digest, the scorer
(both `self`, or both a package's function: the function's name and the package's closure hash,
never the spelling of its path), `runs`, `pass_at`, `limits` and `budget` are equal (else the comparison is refused,
naming the field). A task passes when strictly more than half of its runs pass; a tie counts as
not passing, in both reports alike. The comparison gives the tasks improved, regressed and
unchanged; the exact two-sided sign test (McNemar's exact binomial test) on the discordant
tasks; and the ratio of mean cost and of mean tokens (the sum over tasks of each task's mean in
the new report over the baseline's) with a paired bootstrap 95 % interval over tasks (10,000
resamples, seeded from the two reports' digests, so the same two reports give the same
comparison). A ratio has no value, and so no interval, when the baseline's mean is 0. The
comparison is written as JSON and as text; it reports numbers, never a verdict word. A report is
digested without its wall times, so two runs of one suite compare as identical.
