# `std:workflow`

Import `std:workflow` to run a barrier or a pipeline, report progress, or repeat bounded
rounds. The package runs under the caller's Ratio frame and its host's permissions.

- `parallel(fs, limit: 4)` runs functions concurrently and yields `Result` values in source
  order after the barrier. A branch error leaves sibling work running.
- `pipeline(items, stages, limit: 4)` runs each item through its stages in order. Other items
  can finish their own earlier stages independently. Results are returned in item order.
- `run(opts, body)` opens a frame with the requested budget and width within the caller's
  caps. An omitted wall budget uses the caller's cap or five minutes if it is unlimited.
  An omitted width uses four. `max_agents` defaults to 16 and bounds direct agent starts
  in the run and its descendants. Every spawn debits all enclosing limits before reaching
  the host. A limit breach raises `Budget { which: agents }`.
  A chunk delegation with an unknown number of agents is refused in a capped scope.
- `loop_until_dry(initial, round, max_rounds: 3, dry_after: 1)` supplies each round with its
  one-based index and the latest state. It stops when `dry_after` consecutive rounds report
  `added: 0`, or after `max_rounds`.

Use a concrete report type at the agent call site. `agent` supplies the host spawn options to
the callback and emits start and finish events around it. The example is illustrative and was
not executed in this handoff.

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
operations. The portable delegation capability decision is recorded, so replay follows the
same typed-report or plain-report fallback path. A missing or mismatched recorded agent
operation fails replay without issuing the operation live.

For tape format, prefix verification, interrupted-call reconciliation and restart behavior,
see [Decision R3: determinism and replay](../01-purpose-and-model.md#decision-r3-determinism-and-replay)
and [streaming tape recording](../10-implementation.md#streaming-tape-recording). Interrupted
agent calls follow the [delegation recovery rules](agents.md#recovering-interrupted-delegation-answers).
Sink failure or an unknown task record makes continuation unavailable.
