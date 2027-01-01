# `agents`: subagents and knowledge agents

These built-ins drive Imperium's own delegation (`docs/03-agent-engine.md#reactive-delegation`,
`docs/21-knowledge-agents.md`). A subagent is an engine agent with a task id, its own events and
agent record, and a kept conversation; it is not a harness call (chapter 04). Use a harness call
for a step of reasoning inside a turn; use a subagent for work the user should see as delegated,
that may run long, write in its own worktree, be resumed later, or be kept as a knowledge agent.

`Task<Report>` is a handle the engine tracks. Unlike every other handle it may outlive the scope
that created it: a task not joined when the turn ends keeps running as an ordinary subagent and
reports through `task_finished`, exactly as one the model spawned.

The delegation limits are Imperium's: today only the root delegates, subagents are depth 1, and
`delegate_chunks` is root only. A built-in that the engine does not allow in the current agent
raises `Denied { by: profile }`.

**Gating by tool name.** Every built-in here is decided as the Imperium tool it corresponds to
(`tool:spawn_agent`, `tool:ask_agent`, …, in the Needs column), so a frame's tool set and the
user's rules govern delegation exactly as they govern a model's own calls: a frame without
`spawn_agent` in its tools cannot spawn, and a `deny` rule on `ask_agent` refuses `agents.ask`.

**Secrecy.** Briefs, steering and queued texts, and questions to knowledge agents may not carry secret labels (chapter 03): `Denied { by: secrecy }`.

**Budgets.** A subagent's budget is carved from the spawning frame's by default: its spending
debits the frame and every ancestor, and `budget:` can only lower the cap. This needs per-task
budgets in the engine (chapter 10).

## Spawning and collecting

`SpawnOpts.context` is optional and typed as `SpawnContext`: `Fresh` starts the child with an
empty context, while `Excerpt { transcript }` supplies an immutable `Transcript` selected from the
caller with `context.excerpt`. Leaving the field out preserves the legacy eligible prefix within
the caller's effective scope; it is distinct from explicitly selecting `Fresh`. The child keeps
its own `main` conversation, and there is no option to fork the parent's full conversation.

The host checks an excerpt against the current parent conversation before starting the child. The
selected messages must preserve their original order, allowed roles, complete tool-call/result
pairs and labels, and stay within the caller's effective scope. A foreign, secret, invalid or
out-of-scope excerpt is refused before provider effects. The same read-only typed excerpt may be
passed to multiple children; none of them receives a writable alias to the parent's conversation.
These semantics apply to operations that accept `SpawnOpts`; operations with direct spawn fields
have no context override.

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `agents.spawn` | `(brief: Untrusted<Str>, package: Str? = none, agent: Str? = none, model: ModelRef? = none, tier: Tier? = none, location: Location? = none, tags: [Str] = [], effort: Effort? = none, access: Access = read, knowledge: Str? = none, title: Str? = none, single_call: Bool = false, budget: Budget? = none) -> Task<Report>` | Starts a subagent as `spawn_agent` does, returning at once. `package` (a keyword cannot name an argument, so not `harness`) names a registered package whose `@task` entry runs it (unset inherits the spawning agent's package, chapter 08); `agent` names an agent file; `budget` lowers the cap of the budget carved from the frame's (chapter 04). The subagent's tools, permissions, location and `sees` are bounded by the frame's, never the session's alone; its `Task.title` is untrusted when a model wrote it | `Denied`, `NotFound` (harness, agent, model), `Invalid` (`single_call` with `agent`) | `delegate`, `tool:spawn_agent` |
| `agents.spawn_as` | `<T>(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}, repairs: Int = 2) -> Task<T>` | Starts an agent with a `submit_report` tool whose JSON argument conforms to `T`. The repair limit is between 0 and 8. | `Denied`, `NotFound`, `Invalid` | `delegate`, `tool:spawn_agent` |
| `agents.join_as` | `<T>(task: Task<T>, timeout: Duration? = none) -> Untrusted<T>` | Validates the agent's submitted JSON. On a schema violation, sends feedback to the same task and collects another submission, up to the spawn's repair limit. | `Denied`, `Timeout`, `SchemaMismatch` | `delegate`, `tool:await_tasks` |
| `agents.delegate_as` | `<T>(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}, repairs: Int = 2) -> Untrusted<T>` | Starts a typed task and collects its report. Requires permission to both spawn and collect. | as `spawn_as` and `join_as` | `delegate`, `tool:spawn_agent`, `tool:await_tasks` |
| `agents.delegate_report` | `<T>(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}, repairs: Int = 2) -> Untrusted<T>` | Uses typed delegation when available. Otherwise collects a plain report, emits a degraded workflow event, and extracts `T` under the caller's model and budget policy. | as `delegate_as` and `model.extract` | `delegate`, `model`, `tool:spawn_agent`, `tool:await_tasks` |
| `agents.reports_available` | `() -> Bool` | Whether the host supports typed subagent reports. The decision is recorded for replay. | — | `engine` |
| `agents.await` | `(tasks: [Task<Report>], timeout: Duration? = none) -> [TaskReport]` | Waits without model calls until every task reports, as `await_tasks`; `{ task, ok, report: Untrusted<Str>, question?, usage, status, unfinished? }` per task, in the order given. With `timeout`, tasks still running are returned with `status: running` | — | `delegate`, `tool:await_tasks` |
| `agents.join` | `(task: Task<Report>, timeout: Duration? = none) -> TaskReport` | `await` of one task | `Timeout` | `delegate`, `tool:await_tasks` |
| `agents.delegate` | `(brief: Untrusted<Str>, package: Str? = none, opts: SpawnOpts = {}) -> TaskReport` | `spawn` then `join`, for a single delegated piece of work | as `spawn` | `delegate`, `tool:spawn_agent` |
| `agents.map` | `(briefs: [Untrusted<Str>], package: Str? = none, limit: Int? = none, opts: SpawnOpts = {}) -> [TaskReport]` | Spawns one subagent per brief and returns reports in brief order. An explicit `limit` caps this request; when omitted, Ratio adds no request-local concurrency cap and the host applies its concurrency policy. The frame's total-agent budget still applies to the whole batch | as `spawn` | `delegate`, `tool:spawn_agent` |
| `agents.delegate_chunks` | `(artefact: Artefact, chunk_tokens: Int, brief: Untrusted<Str>, reduce: Untrusted<Str>? = none) -> [Task<Report>]` | Splits a stored large input and starts one subagent per chunk, as `delegate_chunks` (`docs/03-agent-engine.md#large-inputs-and-delegate_chunks`); with `reduce`, the last task is the reducer | `NotFound` (artefact), `Invalid` (too many chunks), `Denied` | `delegate`, `tool:delegate_chunks` |

Typed report calls require a concrete type with a JSON form. Report types may not contain
`Secret` fields or a `Quote`, which requires separate evidence validation. The strict
`spawn_as`, `join_as` and `delegate_as` calls require the typed-report capability. The
portable `delegate_report` call can use a plain-report fallback when that capability is
unavailable. Validated reports remain untrusted. Complete tape replay reads recorded
submissions without spawning, requesting repairs or collecting again.

**Unfinished tasks.** `TaskReport.unfinished` is `true` when the subagent stopped at a step cap, or
at its loop guard, with work left: the engine sets it when the native loop reaches its cap, and
from `Report.unfinished` when a `@task` entry reports it. It is absent when the host does not say.
The task is idle and its conversation is kept, so a dispatcher that wants the rest **resumes** it:

```ratio
@allow(model_guard)
fn finish(brief: Untrusted<Str>, rounds: Int) -> TaskReport {
  var report = agents.join(agents.spawn(brief))
  for _ in 0..rounds {
    if not (report.unfinished ?? false) {
      break
    }
    report = agents.join(agents.resume(report.task, "Continue where you stopped."))
  }
  report
}
```

**Typed reports at the step limit.** A typed task (`spawn_as`, `delegate_as`) that stops at
its step limit or loop guard without having submitted a report has no `TaskReport` to say so.
Collecting it, with `join_as` or inside `delegate_as`, raises `Timeout`: a host raises that kind
and no other for this stop, and returns no value made from the agent's unsubmitted text. A report
the agent did submit is validated and returned as usual. The testing host does the same for a
scripted `unfinished: true` (chapter 06, `eval`).

`agents.resume` adds a turn to the same session. Spawning the same brief again starts a second
agent that knows nothing of the first one's work; `ratio lint` reports it (`W0109`).

## Controlling running and finished subagents

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `agents.steer` | `(task: Task<Report>, text: Untrusted<Str>) -> ()` | Puts a message into the subagent's running turn at its next safe point (`steer_agent`) | `Invalid` (not running), `NotFound` | `delegate`, `tool:steer_agent` |
| `agents.queue` | `(task: Task<Report>, text: Untrusted<Str>) -> ()` | Queues a further turn for a running subagent (`queue_agent`) | `Invalid`, `NotFound` | `delegate`, `tool:queue_agent` |
| `agents.resume` | `(task: Task<Report>, text: Untrusted<Str>) -> Task<Report>` | Gives an idle, failed, interrupted or paused subagent a follow-up with its kept conversation (`resume_agent`) | `Invalid` (running, not collected), `NotFound` | `delegate`, `tool:resume_agent` |
| `agents.cancel` | `(task: Task<Report>) -> ()` | Ends a paused subagent (`resume_agent` with `cancel: true`), or cancels a running one at its next safe point (cancelling a running subagent is an engine dependency, chapter 10) | `NotFound` | `delegate`, `tool:resume_agent` |
| `agents.status` | `(task: Task<Report>) -> AgentSummary` | The agent record: `{ id, title: Untrusted<Str>, model, status: running \| idle \| failed \| interrupted \| paused, turns, usage, cost, latest_report?: Untrusted<Str> }` | `NotFound`, `Denied` | `sees:agents` |
| `agents.worktree` | `(task: Task<Report>) -> WorktreeInfo?` | For a writer subagent (`access: write`): `{ branch: Untrusted<Str>, path: Str, files: [Untrusted<Str>], commits: Int, merges_cleanly: Bool, conflicts: [Untrusted<Str>] }` from its worktree (`docs/14-projects-and-automation.md#worktrees`); `none` for readers | `NotFound` | `engine` |
| `agents.merge` | `(task: Task<Report>) -> MergeResult` | Merges a finished writer's branch into the working folder's branch with git, as the root would; conflicts are reported (`{ merged: Bool, conflicts: [Untrusted<Str>] }`), never resolved. Decided as the pseudo-tool `agent_merge`, which asks by default | `Denied`, `Invalid` (running, not a writer) | `tool:`*`agent_merge`* |
| `agents.list` | `() -> [AgentSummary]` | Every agent of the session, root first, as `list_agents` (including tasks the model spawned and running harness agents) | `Denied` | `sees:agents` |
| `agents.current` | `() -> AgentInfo` | The agent this frame runs in: `{ id, role: root \| subagent \| harness_agent \| knowledge_fork, parent?, title }` | — | `engine` |
| `agents.named` | `() -> [AgentFileInfo]` | The agent files the session can use, `{ name, description, origin, tools?, model?, package? }` (`docs/06-extensibility.md#named-agents-implemented`) | — | `engine` |

## Knowledge agents

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `agents.ask` | `(agent: Str, question: Untrusted<Str>, timeout: Duration = 300s) -> Untrusted<Str>` | Asks a knowledge agent (by id or title) in an ephemeral fork, as `ask_agent`; the answer is untrusted and arrives already framed by the engine | `NotFound`, `Timeout`, `Denied` (a knowledge fork may not ask) | `delegate`, `tool:ask_agent` |
| `agents.knowledge` | `(query: Str? = none) -> [KnowledgeCard]` | The session's knowledge agents' cards, best match first (`list_knowledge_agents`); topics and sources are untrusted | `Denied` | `tool:list_knowledge_agents` |
| `agents.keep_as_knowledge` | `(task: Task<Report>, topic: Str) -> KnowledgeCard` | Promotes an idle, read-only subagent (`keep_as_knowledge`) | `Invalid` (not promotable, with the reason), `Denied` | `delegate`, `tool:keep_as_knowledge` |
| `agents.retire_knowledge` | `(task: Task<Report>) -> ()` | Retires a knowledge agent | `NotFound` | `delegate`, `tool:keep_as_knowledge` |

## Recovering interrupted delegation answers

The tape reconciliation module matches durable host evidence for interrupted
agents.spawn and agents.join calls. Match the host session and turn, full effect key,
write-ahead sequence number, operation and rebuilt request digest. Successive
attempts at the same effect key have different write-ahead sequence numbers.

Pass a consistent journal view covering every candidate for that attempt. A spawn
answer requires an established task identity. A join answer requires the original
result and labels. Current task status cannot establish the result of an earlier
join. The host must check current access before supplying a committed answer.
Missing, incomplete and conflicting records leave the interruption unresolved.

Deliver a recovered answer only after the replay barrier and deferred cancellations.
The matcher never invokes the host, grants permission or changes the tape format.
