# 06 Standard library

The standard library is how a harness does anything: every model call, tool call, delegation,
memory access, user interaction and clock read is a built-in. It is organised in modules that are
always in scope (chapter 03, modules). This page gives the conventions and the shared types; each
module has its own page.

| Module | Page | What it covers | Built-ins |
| --- | --- | --- | --- |
| `model` | [model.md](model.md) | Generation, chat, structured output, classification, extraction, judging, ranking, embeddings, tokens, routing | 38 |
| `think` | [think.md](think.md) | Reasoning methods: steps, plans, critique, revision, verification, voting, debate, search, confidence, clarification, answering from passages, formal objects, knowledge-gap probes | 34 |
| `tools` | [tools.md](tools.md) | One built-in per Imperium tool, plus dispatch of model-chosen calls | 50 |
| `agents` | [agents.md](agents.md) | Subagents, knowledge agents, named agents and typed reports | 25 |
| `memory` | [memory.md](memory.md) | Memory entries by scope, and session search | 12 |
| `commitments` | [commitments.md](commitments.md) | Shared findings, decisions and questions on keys the interpreter derives; one owner per decision key, compare and set, append-only | 4 |
| `context` | [context.md](context.md) | Conversations, transcripts, pins, compaction, notices, token budgets, safe points, large inputs | 35 |
| `session` | [session.md](session.md) | The user, approvals, notifications, plans, checkpoints, branches | 22 |
| `state` | [session.md](session.md#state-package-state) | The package's declared state | 4 |
| `data` | [data.md](data.md) | Text, regex, JSON, lists, maps, math, random, time, hashing, diff, templates, vectors, paths, URLs, codecs, `Result` and option combinators, formal objects (18 submodules) | 240 |
| `control` | [control.md](control.md) | Retry, timeouts, races, fan-out, rate limits, caches, assertions, errors, budgets, logging, tracing | 30 |
| `eval` | [eval.md](eval.md) | Tests, metrics, fixtures, the record and replay seam | 16 |
| `meta` | [meta.md](meta.md) | Introspection, harness loading, candidate proposals, and authorized evaluations | 27 |
| **Total** | | | **537** |

The [`std:workflow` package](workflow.md) composes these built-ins for settled branches,
per-item pipelines, bounded rounds and progress events. Import it by package name.

The [`std:deliberation` package](deliberation.md) recommends answer dispositions and
follow-up checks from host-verified evidence. Import it by package name.

## How entries are written

Each built-in has one row:

- **Signature.** Parameters in order; `name: T = default` marks an optional parameter that may also
  be passed by name; `<T>` marks a type parameter. Return type after `->`.
- **Semantics.** What it does, precisely enough to implement and test.
- **Fails with.** The error kinds it raises itself (chapter 03), beyond the kinds any effect can
  raise (`Budget`, `Cancelled`, `Replay`), which are not repeated.
- **Needs.** The permission or capability, from the legend below.

## Permission legend

| Needs | Meaning |
| --- | --- |
| `pure` | No effect. Costs interpreter steps only. Never asks, never fails for permission |
| `effect` | An effect with no authority (clock, randomness, logging, events). Never asks. On the tape when the program reads its result (chapter 01); `rand.*` draws follow from the recorded seed |
| `engine` | Reads engine state (the frame, the conversation, agent records, the model table). Never asks |
| `model` | One or more model calls (the row says how many). Charged to `tokens`, `cost` and `model_calls`; subject to the frame's model location. Never asks, except that a session budget configured to ask before spending asks as it does for any model call |
| `tool:<name>` | Dispatched as (or, for a **pseudo-tool** in italics such as `tool:`*`session_checkpoint`*, decided as if it were) Imperium's tool `<name>` through the engine's own path: permission profile, frame tool set, rules (deny over ask over allow), safety floor, permission mode, `tool.before` and `tool.after` hooks, approval, events. Decided exactly as a model's direct call of that tool would be; reads run without asking unless a rule says otherwise |
| `user` | Talks to the person: only in attended frames; in an unattended frame it raises `Denied { by: unattended }` or, where noted, uses the recommendation |
| `commitments.write` | A commitments write: only on keys the frame's `commitments` capability holds (attenuated like tools, chapter 04); otherwise `Denied { by: attenuation }` |
| `memory.write` | A memory write: only in frames of the root agent's turn, under the scope's `memory.write.<scope>` policy (`ask` by default); refused in plan mode |
| `delegate` | Creates or controls engine subagents; always together with the `tool:` name of the corresponding Imperium tool, and subject to Imperium's delegation limits (today: root only, depth 1) |
| `meta` | Reads the registry or frame description, loads harnesses under chapter 03's trust rules, accesses the session candidate store, or evaluates a host-authorized candidate |
| `sees:<item>` | An ambient read of session state, allowed only when the frame's `sees` includes the item (chapter 04); otherwise `Denied { by: sees }` |
| `entry` | Only in an entry's own frame (or a `fork` frame of it) |

Every effect is also charged to `steps`, and every effect that reaches the engine is subject to
the frame's attenuated tool set, mode, rules, paths, location and secrecy flag (chapter 04),
checked by the engine itself.

**Pseudo-tools.** Built-ins with authority but no Imperium tool of their own are decided under a
pseudo-tool name, so that frame tool sets, user rules, permission modes and hooks apply to them
exactly as to tools: `ratio_approval`, `session_checkpoint`, `session_branch`,
`session_rewind_files`, `agent_merge`, `write_harness`, `run_harness`. A pseudo-tool is in a frame's
tool set only if listed (or matched by a pattern); entry frames have all of them. Rules match
them by name like any tool (`{ tool = "session_rewind_files", action = "deny" }`).

## Shared types

These types appear across modules. Text fields of anything produced outside the program are
`Untrusted` as described in chapter 03.

```ratio
// Turns and tasks (entries, chapter 01)
// UserText: the user's own words; trusted, a subtype of Str.
// Brief: a task given to this agent; may go in `task` sections (chapter 03).
type Turn = {
  message: UserText,                        // what the user (or the session's configuration) wrote
  payloads: [Untrusted<Payload>],           // text that came with the turn but was not written by the user
  attachments: [Untrusted<Attachment>],
  index: Int, resumed: Bool,
}
type Payload = { kind: PayloadKind, source: Str, text: Untrusted<Str> }
enum PayloadKind { ci_log, pr_comment, issue, review, page, other }
type Attachment = { name: Untrusted<Str>, kind: Str, text?: Untrusted<Str>, image?: Image, path?: Untrusted<Str>, bytes: Int }
// `image` is present only for accepted PNG/JPEG attachments (4 MiB, 4,096 px/side, 8,388,608 pixels max); always untrusted.
type Reply = { text: Untrusted<Str>, status: ReplyStatus }
enum ReplyStatus { done, step_limit, question, stopped }
type TaskInput = { brief: Brief, title: Untrusted<Str>, access: Access, profile?: AgentProfile, follow_up: Bool,
                   keys?: [KeyTarget] }                            // the commitment keys the dispatcher named
type Report = { text: Untrusted<Str>, ok: Bool, question?: Untrusted<Str>,
                unfinished?: Bool }                                // stopped at a step cap with work left
type Question = { question: Str, options: [Str], recommended: Str, secret?: Bool }
                                            // session.ask; an absent `secret` is false
enum Access { read, write }
type AgentProfile = {
  name: Str,                                // the agent file's name (engine-validated kebab-case)
  file_instructions?: TrustedPrompt,        // the agent file's body: configuration, trusted
  spawn_prompt?: Untrusted<Str>,            // a per-spawn `prompt` from the dispatching model: untrusted
  workflow?: Str,                           // a workflow companion reference
}

// Models
enum ModelRef { session, inherit, Named { id: Str }, Routed { tier?: Tier, location?: Location, tags: [Str] } }
                                            // a Str literal coerces to Named { id }; a Str constant
                                            // needs an explicit `: ModelRef` annotation
enum Tier { basic, standard, strong, frontier }
enum Location { local, cloud, any }
enum Effort { low, medium, high, max }
type Thinking = { effort?: Effort, budget_tokens?: Int, off?: Bool }
type Sampling = { }  // fields: chapter 05
enum ToolChoice { auto, no_tools, required, Named { name: Str } }
type GenOpts = { model?: ModelRef, effort?: Effort, thinking?: Thinking, sampling?: Sampling,
                 tool_choice?: ToolChoice, repairs?: Int, timeout?: Duration, title?: Str,
                 decoding?: Decoding,    // decoding: chapter 05, Structured generation
                 quote?: QuoteOpts }     // quote: chapter 05, Quoted fields (not part of a request's digest)
type QuoteOpts = { ground?: [Str], exact?: Bool, repair?: Bool, min_chars?: Int, max_chars?: Int }
type QuoteCount = { checked: Int, missed: Int, repairs: Int }   // Rated.quotes
type Quoted<T> = { value: T, quote: Quote }   // `Quote`: chapter 03, a built-in type
type Passage = { id: Untrusted<Str>, text: Untrusted<Str>, source?: Untrusted<Str> }   // think.answer_from
enum InsufficientWhy { no_passages, model_abstained, no_quote, unverified }
enum PassageAnswer {
  Answered { answer: Str, cites: [Int], quotes: [Quote], shown: [Int] },
  Insufficient { why: InsufficientWhy, missing?: Str, shown: [Int] },
}
enum LookupWhy { known, unknown, disagree, unconfident }   // think.needs_lookup
type LookupNeed = { needed: Bool, why: LookupWhy, answer?: Untrusted<Str>, uncertainty: Float,
                    confidence?: Float }
enum Decoding { auto, constrained, prompted }   // auto when absent
type Usage = { prompt_tokens: Int, completion_tokens: Int, cached_tokens: Int,
               reasoning_tokens?: Int, cost?: Money, model: Str, duration: Duration }
type Rated<T> = { value: Untrusted<T>, confidence?: Float, model: Str, usage: Usage, attempts: Int,
                  mechanism?: Mechanism,    // what the host says enforced the schema
                  quotes?: QuoteCount }     // present when T holds a Quote (chapter 05, Quoted fields)
enum Mechanism { native, grammar }
type Cascaded<T> = { value: Untrusted<T>, accepted: Bool, tier: Int, confidence?: Float,
                     attempts: [CascadeAttempt], stopped: CascadeStop }
type CascadeAttempt = { tier: Int, model: Str, confidence?: Float, accepted: Bool,
                        error?: ErrorKind, usage: Usage }   // model: the tier as written when no reply came
enum CascadeStop { accepted, exhausted, budget }
type Fitted = { fitted: Prompt, tokens: Int, method: CountMethod, trims: [Trim] }   // model.fit
type Trim = { kind: Str, label?: Untrusted<Str>, index: Int, tokens: Int, how: TrimHow }
enum TrimHow { dropped, truncated, summarised }
enum CountMode { exact, estimate }
type Example<S> = { input: S, output: S, tags: [S], verified?: Verified }   // model.verify_example makes the proof
type ExamplePool<S> = { examples: [Example<S>], vectors?: [Vector], model?: Str }
enum ExampleSelect { similar, tagged }
enum ExampleOrder { ranked, pool }
enum FormalKind { expr, regex, constraint }      // `formal.eval`, `think.formalise`; `Computed<T>`: chapter 03
enum Literals { small, listed }               // and `none` (a keyword): which numbers a model may write in its object
type Solver = { server: Str, tool: Str }         // an MCP solver; program text only
type FormalOpts = { literals?: Literals,         // small when absent
                    consts?: [Float],            // further numbers a model may write; program values
                    via?: Solver,                // local when absent; required for constraint
                    show_values?: Bool,          // true when absent: operand values are shown to the model
                    max_chars?: Int }            // the object's bound; 4,000 (expr, regex), 64,000 (constraint)
enum FormalCode { syntax, unknown_name, unknown_function, operand_type, result_type,
                  stated_literal, no_operand, trivial, too_large, evaluation, rejected, solver }
type FormalError = { code: FormalCode, message: Untrusted<Str>, start?: Int, end?: Int,
                     name?: Untrusted<Str> }     // start, end: character offsets in the object
enum FormalWhy { model_abstained, repairs_exhausted, hidden, solver }
enum Formalised<T> {
  Done { value: Computed<T>, attempts: Int },
  Failed { why: FormalWhy, errors: [FormalError], object?: Untrusted<Str>, attempts: Int },
}
enum Sat { sat, unsat, unknown }
type Span = { start: Int, end: Int }             // character offsets in a regex subject
enum Evaluator { local, Mcp { server: Str, tool: Str } }   // Computed.by
type Summarize = { model?: ModelRef, max_words?: Int, keep_turns?: Int }   // 150 and 2 when absent
type ModelCard = { id: Str, spec: Str, location: Location, tier: Tier, tags: [Str], reasoning: Bool,
                   images: Bool, window?: Int, prices?: Prices, local: Bool, fits_now?: Bool,
                   card_text?: Untrusted<Str>, structured: Structured, logprobs: Bool }
                   // `images` is true only when the model table explicitly declares image support;
                   // unknown or legacy host support defaults to false. ids and specs come from the user's model table
enum Structured { json_schema, grammar }   // and `none` (a keyword, added as ContextMode's is):
                                           // what the backend can enforce of a schema

// Prompts and conversations (chapter 05, context)
// Prompt, TrustedPrompt (values); Conversation, Mark, Pin (handles); Transcript (value); Image (value)
type Message = { role: Role, text: Untrusted<Str>, images: [Image], tool_calls: [ToolCall], tool_call_id?: Untrusted<Str> }
// A rendered request preserves ordered text/image parts; this transcript summary exposes images separately.
enum Role { system, user, assistant, tool }
type ToolCall = { id: Untrusted<Str>, name: Untrusted<Str>, arguments: Json }   // written by a model
type ToolResult = { call_id: Untrusted<Str>, name: Untrusted<Str>, outcome: Outcome, text: Untrusted<Str> }
enum Outcome { ok, failed, Denied { by: DeniedBy }, Blocked { hook: Str }, Refused { reason: Str } }
enum DeniedBy { rule, mode, floor, user, hook, profile, attenuation, unattended, secrecy, sees }
type ModelReply = { text: Untrusted<Str>, tool_calls: [ToolCall], usage: Usage, finish: Finish }
enum Finish { stop, tool_calls, length, content_filter, cancelled }

// Frames (chapter 04)
type Sees = { turn?: Bool, attachments?: Bool, plan?: Bool, memory_environment?: Bool,
              memory_index?: Bool, agents?: Bool, system_default?: Bool, state?: Bool, secrets?: Bool,
              commitments?: CommitmentView }   // CommitmentView: chapter 06, `commitments`
// chapter 04, "The configuration record": written without `..` (C0047)
type HarnessConfig = { model?: ModelRef, effort?: Effort, thinking?: Thinking, sampling?: Sampling,
                       tools?: ToolSet, permissions?: PermissionRequest, budget?: Budget,
                       limits?: Limits, context?: ContextMode, sees?: Sees, system?: TrustedPrompt,
                       system_append?: TrustedPrompt, title?: Str, attended?: Bool,
                       commitments?: CommitmentView, sections?: ContextPolicy }
enum ContextPart { manifest, memories, commitments, pins, turn }   // a section policy (chapter 04)
type ContextPolicy = { parts: [ContextPart], order?: [ContextPart], memories?: Int,
                       commitments?: [KeyTarget] }
enum SpawnContext { Fresh, Excerpt { transcript: Transcript } }  // context selection in SpawnOpts

// Tools
// ToolName: a tool's name, checked against the universe; ToolSet: a set of names and patterns
type FileText = { path: Untrusted<Str>, text: Untrusted<Str>, first_line: Int, last_line: Int,
                  total_lines: Int, more: Bool, next_offset?: Int }

// Budgets and limits (chapter 04)
type Budget = { tokens?: Int, cost?: Money, wall?: Duration, steps?: Int,
                model_calls?: Int, tool_calls?: Int }
type Limits = { depth?: Int, width?: Int, heap?: Int }
type Spent = { tokens: Int, cost: Money, wall: Duration, steps: Int, model_calls: Int, tool_calls: Int }

// Plans: the shape of Imperium's update_plan (docs/03-agent-engine.md#dispatch-contract)
type Plan = { goal: Str, steps: [PlanStep], assumptions: [Str], open_questions: [Str] }
type PlanStep = { title: Str, status: StepStatus, depends_on: [Str], owner?: Str, acceptance?: Str }
enum StepStatus { pending, in_progress, done, blocked, skipped }

// Diffs, URLs and vectors (generic in the text type: the diff or parse of untrusted text is untrusted)
enum DiffOp { equal, insert, delete }
type DiffLine<T> = { op: DiffOp, text: T }
type Diff<T> = [DiffLine<T>]
type DiffStats = { added: Int, removed: Int, unchanged: Int }
type Url<T> = { scheme: T, host: T, port?: Int, path: T, query: Map<T, T>, fragment?: T }

// Results and stopping
// The combinators on `Result<T>` and on options `T?` are the `either` and `maybe` submodules of `data`.
enum Result<T> { Ok { value: T }, Err { error: Error } }
enum JsonType { null, bool, number, string, array, object }          // json.type_of
type Violation = { pointer: Untrusted<Str>, message: Untrusted<Str> }   // json.validate: where, and why
type Scored<T> = { value: T, score: Float, reasons?: Untrusted<Str>, samples?: Int }   // samples: set by think.best_of
enum Fold<A> { Next { acc: A }, Stop { acc: A } }                  // par_fold (control)
enum FoldOrder { index, completion }
type Folded<A> = { value: A, delivered: Int, stopped: Bool }
enum StreamStop { done, until, max_tokens }                        // model.stream
type Streamed = { text: Str, stopped: StreamStop }
// Stop and Round: chapter 05
enum Backoff { Fixed { delay: Duration }, Exponential { start: Duration, factor: Float, max: Duration } }
                                                                   // retry (control)
enum CacheScope { turn, frame, session }                           // cached (control)

// Tests and scored suites (eval)
type EvalTask = { id: Str, text: Untrusted<Str>, raw: Json }      // eval.task; a suite scorer's task
type ScriptedReply = {                                             // eval.script_model
  when?: Str, text?: Str, json?: Json, tool_calls?: [ToolCall], error?: ErrorKind,
  usage?: ScriptedUsage,        // default: input counted by the test tokenizer, output ⌈bytes / 4⌉, cost 0
  tokens?: [TokenLogprob],      // must concatenate to the reply's text
  secret?: Bool,                // the reply is labelled with the test label source
  finish?: Finish,
  attempt?: Int,                // matches the request's attempt (samples, repairs)
  sample?: Int,                 // matches the index of the innermost branch the call is made in
}
type ScriptedUsage = { input: Int, output: Int, cost?: Money }
type ScriptedToolReply = { when?: Json, ok: Bool, text: Str, denied?: DeniedBy }   // eval.script_tool
type ScriptedAgentReply = {                                        // eval.script_agent
  label?: Str,                  // matches the call's `SpawnOpts.title`
  json?: Json, reports?: [Json], refused?: DeniedBy, error?: ErrorKind, unfinished?: Bool,
}                               // exactly one ending besides `label`
type AgentCall = {                                                 // eval.agent_calls
  order: Int, group?: Untrusted<Str>, label?: Untrusted<Str>, brief?: Untrusted<Str>,
  brief_digest: Str, package?: Str, agent?: Str, model?: ModelRef, tier?: Tier,
  access?: Access, tags: [Str], schema: Json, repairs: Int, attempts: Int, feedback: [Untrusted<Str>],
}
type RunRecord = {                                                 // a suite scorer's run
  reply: Untrusted<Str>, ok: Bool, error?: ErrorKind,
  scores: Map<Str, Float>, expectations: Map<Str, Bool>, labels: Map<Str, Str>,
  spent: Spent,
}
// Countable (model.count_tokens): a bound, not a type: Str or Untrusted<Str>, Prompt, Conversation
```

`ModelReply` is the reply of one chat model call; `Reply` is what a `@turn` entry returns. A
model reply is not yet the turn's answer. Every string in these types that an effect produced is
untrusted unless it is an engine-generated identifier (chapter 03, the effect rule); in
particular, a `ToolCall`'s name and id are what the model wrote, and a plan's text is
`Untrusted<Plan>` whenever it comes from `session.plan()` or a model.

## Naming and argument conventions

- Functions that make model calls take `opts: GenOpts = {}` last; its fields override the frame's
  defaults for that call only.
- Functions that take a collection take it first, so they read well with `|>` and as methods.
- Functions that can return nothing return `T?` (`list.find`, `map.get`); functions whose argument
  must exist raise `NotFound` (`memory.read`, `meta.harness`).
- Paths are `Str`. They are passed to the engine as written and resolved by it under its folder
  and grant rules (`docs/05-tools-and-isolation.md#isolation-tiers`); Ratio never resolves a path
  against the file system itself.
- Every built-in that makes model calls says how many in its row, as `model ×n`.
- A parameter whose name is a reserved keyword (`prompt`, `type`, …) can be passed only by
  position, since a named argument is an identifier (chapter 02): `session.start`'s `prompt`,
  `tools.media_image`'s `prompt`. A parameter added later is not given a keyword's name, and
  neither is a field of a shared type: a record literal cannot write one.
- An optional callback is written `f: fn(A) -> B = none`: it may be passed or left out, not
  passed as `none`. (`(fn(A) -> B)?` would be an option of a one-element tuple, chapter 02.)
- A type parameter named `S` is always the text bound of `data`, and `P` the prompt bound of
  `model.prioritize` (a `Prompt` or a `TrustedPrompt`, kept in the result's type); other type
  parameters use other names (`N` for the states of `think`'s searches, `State` for the package
  state).
- Every rule a built-in imposes on its arguments also holds when it is used as a function value.
  A built-in whose rule can be checked only where it is called may only be called, never used as
  a value (the checker refuses naming one otherwise, `C0036`): every **trust site** (its type and
  reason are fixed at the call), every **source or sink** whose rule depends on the call's
  written arguments, and every **generic secrecy sink** (a secret type argument is
  visible only at the call). Today these are `trust`, `as_task` and `declassify` (trust sites),
  `session.ask` (its answers are labelled from the questions written at the call),
  `meta.harness` (each load is listed by the name it is called with), `state.get`, `set`,
  `update` and `reset` (their type is the package's declared state, fixed at the call), and the
  generic secrecy sinks `model.rank` and `think.consensus` (their items reach a model).

## Built-in prompts

Built-ins in `model` and `think` that make model calls use prompt texts shipped with the standard
library (`std/prompts/*.md` in the crate), one per built-in. They are part of the IR hash, so an
eval records exactly which wording ran. To change a built-in's wording, a harness writes it in
Ratio (each is a short program over `model.*`); the rows list no `instructions` parameter yet.
The output schema stays fixed.
