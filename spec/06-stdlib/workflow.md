# `std:workflow`

Import `std:workflow` to run a barrier or a pipeline, report progress, or repeat bounded
rounds. The package runs under the caller's Ratio frame and its host's permissions.

- `parallel(fs, limit: 4)` runs functions concurrently and yields `Result` values in source
  order after the barrier. A branch error leaves sibling work running.
- `pipeline(items, stages, limit: 4)` runs each item through its stages in order. Other items
  can finish their own earlier stages independently. Results are returned in item order.
- `run(opts, body)` opens a frame with the run limits below. `max_agents` bounds direct agent
  starts in the run and its descendants. Every spawn debits all enclosing limits before
  reaching the host. A chunk delegation with an unknown number of agents is refused in a
  capped scope.
- `loop_until_dry(initial, round, max_rounds: 3, dry_after: 1)` supplies each round with its
  one-based index and the latest state. It stops when `dry_after` consecutive rounds report
  `added: 0`, or after `max_rounds`.

Use a concrete report type at the agent call site. `agent` supplies the host spawn options to
the callback and emits start and finish events around it.

```ratio
import std:workflow

type Review = { findings: [Str] }

fn review(brief: Untrusted<Str>) -> Untrusted<Review> {
  workflow.agent({
    run: "review-42", phase: "inspect", label: "runtime", profile: "critic",
    tier: standard,
  }, |opts| agents.delegate_report::<Review>(brief, opts: opts))
}
```

`agent_options` selects `doctrine:<profile>`, forwards optional `tier`, `access` and `budget`,
and sets the title and `wf:`, `phase:` and `label:` tags. Use `access: write` for a writer
task with worktree isolation on a supporting host. `agents.delegate_report` uses typed
delegation when available. On an older host it emits a degraded workflow log and extracts the
typed value from a successful plain report. The strict `agents.delegate_as` entry requires the
typed-report capability.

`phase`, `log`, `agent_started` and `agent_finished` emit `session.emit("workflow", data)`.
The data has `schema: "workflow.event/1"`, `run` and `kind`. Phase events add `phase`
and log events add `text`. Agent events carry `phase`, `label` and `profile`, with a
`status` on finish. The host receives each event with its Ratio effect key, including its
branch path and occurrence.

## Run limits

A `run` whose caller states no value uses these:

| Limit | `RunOpts` field | Default |
| --- | --- | --- |
| Agents running at once (width) | `limit` | 8 |
| Agent starts in total | `max_agents` | 64 |
| Tokens | `budget.tokens` | 2,000,000 |
| Wall clock | `budget.wall` | 4 hours |

An explicit value replaces the default, lower or higher. The frame still only narrows: the
effective limit is never above what the enclosing run, frame or session allows, and a higher
request is cut to that without an error. A nested `run` that states no value gets the defaults
again, within the enclosing run's. `cost`, `steps`, `model_calls` and `tool_calls` have no
default. The per-call `limit` of `parallel`, `pipeline` and the patterns below stays 4 and
applies within the run's width.

Ratio alone does not guarantee two things; both depend on the host:

- **Unjoined spawns.** `agents.spawn` tasks that no branch is waiting for can run more than 8
  at once. Ratio bounds only their number (`max_agents`); a limit on how many run together is
  the host's.
- **Subagent tokens.** The 2,000,000 tokens do not include what subagents spend unless the host
  charges it against the frame's budget.

At each limit:

- **Width.** Further branches wait for a slot, without an error. Width counts running
  branches, so it bounds agents started and collected in a branch, as `agent` and the
  delegation built-ins do. An `agents.spawn` task that no branch is waiting for holds no
  slot; only `max_agents` bounds those.
- **Agent starts.** The next start raises `Budget { which: agents }` before the host is called.
- **Tokens.** A model call that the remaining tokens cannot cover is not started and raises
  `Budget { which: tokens }`. This meters the program's own model calls. A subagent's spending
  counts only where the host carves its budget from the frame's
  ([agents](agents.md)).
- **Wall clock.** The limit is measured from the start of the turn. Every host call carries
  the deadline: the host ends a call that reaches it with `Timeout`, and waits are cut there.
  Computation that makes no host call is not interrupted by this limit.

Reaching a limit discards nothing already recorded. Reports collected before it stay in the
tape, and a recorded refusal replays as the same error, so [replay and resume](#recorded-and-interrupted-runs)
work as they do for any other run.

## Quality patterns

The pattern helpers call supplied functions, so a package can set its own prompts and report
schemas. Callbacks that delegate use the same frame as any other delegated workflow step.

- `adversarial_verify` calls each lens once with the whole batch. For a non-empty batch,
  at least one lens is required. Each lens returns one Boolean per item in order. Unanimous
  votes decide their items directly. The arbiter sees the items whose votes differ, with their
  vote rows, in a single call. A wrong-sized answer
  fails the pattern.
- `judge_panel` calls every judge in parallel with the same candidates. For a non-empty
  candidate list, at least one judge is required. Each judge returns one number per candidate
  in order. The helper computes the median per candidate and sorts
  by descending median.
- `completeness_critic` passes coverage notes and confirmed titles to its critic callback.
  The new findings go through `adversarial_verify`; the result contains the accepted ones.
- `multi_modal_sweep` calls each mode once in parallel, then deduplicates findings by the
  supplied key. The first occurrence in mode order supplies each retained value.

## Recorded and interrupted runs

A complete tape can replay validated reports and completed rounds without the agent host
operations. The recorded `agents.reports_available` answer selects the same typed-report or
plain-report path during replay, regardless of the replay host's current capability. A
missing or mismatched recorded agent operation fails replay; it never switches to the other
path or issues a live operation as fallback.

When typed reports are unavailable, each live `agents.delegate_report` emits exactly one
degraded `workflow.event/1` log event (`kind: "log"`, `status: "degraded"`) before collecting
the plain report. Replay suppresses this output-only event, so it is not emitted to the live
session again. When the frame model resolves to a named model, the fallback request binds
that identity explicitly. Replay uses the recorded extraction answer only when its request,
including the resolved model identity, matches; a changed identity or missing answer diverges
even in lenient mode.

An agent start refused by a `max_agents` limit is recorded as a terminal `agent_refuse` event
in a version 10 tape. Replay returns the recorded scoped agent-budget refusal without issuing
an operation; see [Decision R3: determinism and replay](../01-purpose-and-model.md#decision-r3-determinism-and-replay)
for the tape validation rules.

For the tape format and recovery rules, see [Decision R3](../01-purpose-and-model.md#decision-r3-determinism-and-replay)
and [streaming tape recording](../10-implementation.md#streaming-tape-recording).

A complete replay reuses the recorded reports. During a restart, Ratio reconstructs the
pipeline and loop state. The journal policy in the workflow examples determines which
effects can run again.

| Evidence at the interruption | Action under this policy |
| --- | --- |
| A finished task has a recorded report | Return the recorded report with its original labels. |
| A recorded or confirmed spawn identifies a task and its join was never issued | Join that same task once. |
| A spawn or join was issued and the journal confirms its outcome | Return the original task ID or join response. |
| An issued spawn or join lacks a confirmed outcome | Leave it unresolved. A task's current status cannot establish the original reply. |
| An intact durable prefix proves a spawn was never issued | Start the task once. |

If the recording sink failed, a missing `issue` entry cannot establish that a spawn was
never issued. Stop recovery in that case.

The [plain delegation matcher](agents.md#recovering-interrupted-delegation-answers) covers
`agents.spawn` and `agents.join`. It requires a consistent journal view with matching
session, turn, full effect key, issue sequence, operation and request digest. The typed
examples use the host's `Resolver::operation` to check the original `agents.spawn_as` and
`agents.join_as` attempts. They never authorize a fresh attempt for an unresolved agent call.

In the portable `agents.delegate_report` example, a verified prefix contains the plain
`agents.delegate` answer. Extraction can then proceed without starting another agent.
An interrupted extraction follows ordinary model-call recovery, which may reissue the
model request. An issued `agents.delegate` without a recorded reply falls outside the
plain matcher and this example offers no reattachment guarantee.
