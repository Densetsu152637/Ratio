# `model`: calling models

Every model call goes through the engine's `ChatClient` for the chosen model
(`docs/03-agent-engine.md#agent-loop`), is charged to the frame's budgets, and emits
`model_call_completed` and (for calls on a conversation) `context_breakdown`. The model is the
frame's unless `opts.model` names another; routing and location rules apply as in chapter 04.
Every model call is admitted by reservation (chapter 04): it reserves its counted input and its
effective `max_tokens`, and is sent with that `max_tokens`, so a reply never overshoots a budget;
a hosted model without a configured price is refused under a cost cap.

## Generation

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.generate` | `(p: Prompt, opts: GenOpts = {}) -> Untrusted<Str>` | Renders `p` (chapter 05) into a request of its own, without touching any conversation, and returns the reply text | `ModelFailed`, `Timeout`, `Invalid` (empty prompt) | `model ×1` |
| `model.generate_as` | `<T>(p: Prompt, opts: GenOpts = {}) -> Untrusted<T>` | Structured generation against `T`'s schema, using the strongest mechanism the backend has, then validation; repairs up to `opts.repairs` (default 2) | `SchemaMismatch`, `ModelFailed` | `model ×1..1+repairs` |
| `model.generate_n` | `(p: Prompt, n: Int, opts: GenOpts = {}) -> [Untrusted<Str>]` | `n` independent samples (the backend's `n` when it supports it, else `n` calls run in parallel within the frame's width); results in sample order. Temperature defaults to 0.8 when the frame sets none | `ModelFailed` (any sample), `Invalid` (`n` < 1 or > 64) | `model ×n` |
| `model.complete` | `(text: Str, opts: GenOpts = {}) -> Untrusted<Str>` | Raw text completion without a chat template, for endpoints with a completions route (local llama.cpp, vLLM). A raw completion has no channel separation, so its text is an instruction position: trusted text only | `Unsupported`, `ModelFailed` | `model ×1` |
| `model.stream` | `(p: Prompt, on_text: fn(Untrusted<Str>) -> (), until: fn(Untrusted<Str>, Untrusted<Str>) -> Bool = none, opts: GenOpts = {}) -> Untrusted<Streamed>` | As `generate`, calling `on_text` with each text delta as it arrives (in order, on the frame's task). After each delta it calls `until` (when given) with the delta and the text so far; when `until` returns `true`, the request is cancelled (as an `abort`, chapter 03) and the call returns the text so far with `stopped: until`. Returns `{ text, stopped: done \| until \| max_tokens }` (below). `on_text` may not make effects other than `session.stream` and logging; `until` may make none, and both must be a closure written in place or a named function, so the checker can see their effects (`C0041` refuses an effectful callback and one whose effects cannot be checked: a parameter, a `let`-bound closure, or a call of a function value inside it) | `ModelFailed`, `Invalid` (effectful callback) | `model ×1` |
| `model.logprobs` | `(p: Prompt, opts: GenOpts = {}) -> Untrusted<TokenText>` | Generates with token log probabilities: `{ text, tokens: [{ token, logprob, top: [{ token, logprob }] }] }` | `Unsupported` (no logprobs on this backend) | `model ×1` |

**Streaming with `until`.** `until` receives the new delta first, so a predicate can test only what
arrived; the text so far is meant to be a prefix view of one shared append-only buffer, built in
O(1) per delta. Until a text representation for that view exists (stage 12 builds it as a new
string per `until` call), the interpreter charges the work of building the text so far before
each call, so a long reply stays within its budgets.
A streamed response is taped with its delta boundaries, and its text is the text up to the stop, so
replay delivers the same deltas and `on_text` and `until` see what they saw live. Tokens are
charged as the provider reports them for the cancelled request or, when it reports nothing, as
the host counts the received text. The tape entry holds the usage actually charged, and replay
charges it: what the host reported; everything the request held, when a cancelled stream runs
past its abort grace; and, for a failure without a report, its counted input and the delivered
text at one token per four bytes. At most 65,536 deltas and 16 MiB are taken. `model.chat` has no `until`: an
assistant message cut in the middle of a tool call would break the pairing of calls and results.
`Streamed` and `StreamStop` are among the shared types (README).

## Conversations and the agent loop

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.chat` | `(conv: Conversation, tools: ToolSet? = none, opts: GenOpts = {}) -> ModelReply` | Runs a safe point on `conv` (steering, background notices, due compaction), sends the conversation with its system prompt and the offered tools (`tools`, default the frame's offered set, always intersected with the frame's tool set; `opts.tool_choice` as chapter 05), appends the assistant message to `conv`, and returns it. On the main conversation it streams `text_delta` to clients | `ModelFailed`, `Invalid` (`conv` has unanswered tool calls, belongs to another frame, or is the main conversation before the turn was appended) | `model ×1` |
| `model.chat_as` | `<T>(conv: Conversation, instructions: Prompt? = none, opts: GenOpts = {}) -> Untrusted<T>` | A structured reply on a conversation: appends `instructions` (if given) as a user message, asks for a `T` with no tools offered, by the mechanisms of `generate_as`, appends the reply, and returns it decoded | `SchemaMismatch`, `ModelFailed`, `Invalid` (as `chat`) | `model ×1..1+repairs` |
| `model.loop` | `(conv: Conversation, max_steps: Int = 50, tools: ToolSet? = none, until: fn(ModelReply) -> Bool = none, concurrent: Bool = true, opts: GenOpts = {}) -> LoopResult` | The tool-using agent loop: `model.chat`; if the reply has no tool calls, stop; else `tools.dispatch_all` the calls (concurrently when `concurrent` and the engine allows) and repeat; stop early when `until` is given and holds after a step. Returns `{ text, steps, stopped: done \| max_steps \| until, last: ModelReply }` | `ModelFailed` | `model ×1..max_steps`, plus each dispatched tool's own permission |

`model.loop` is the native loop's body in one built-in; `std:default` (chapter 08) shows it
written out in Ratio, which is how a harness changes one part of it. `model.chat_as` and
`model.loop` arrive with stage 13 (conversations); until then they raise `Unsupported`.

## Language tasks

Each of these uses a built-in prompt (replaceable with `instructions:`) and a fixed output schema.

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.classify` | `<E>(input: Untrusted<Str>, opts: GenOpts = {}) -> Classified<Untrusted<E>>` | Constrains the reply to one variant of the unit-only enum `E` (`model.classify::<Kind>(x)`); returns `{ label: E, confidence? }`, where confidence is the label's probability when the backend gives logprobs. The label is a trusted scalar (`Untrusted<E>` is `E` for a unit-only enum; at any other type the checker keeps it untrusted, so `classify::<Str>` launders nothing) | `SchemaMismatch`, `ModelFailed`, `Invalid` (`E` not a unit-only enum) | `model ×1` |
| `model.choose` | `(input: Untrusted<Str>, options: [Str], opts: GenOpts = {}) -> Chosen` | Constrains the reply to one of the strings; returns `{ index: Int, label: Untrusted<Str>, confidence? }`. The label is the model's output and stays untrusted; use `options[c.index]` for the trusted string | `SchemaMismatch`, `ModelFailed`, `Invalid` (empty or duplicate options) | `model ×1` |
| `model.extract` | `<T>(input: Untrusted<Str>, what: Str? = none, opts: GenOpts = {}) -> Untrusted<T>` | Extracts a `T` from the input; `what` describes what to look for. Fields the input does not support must be absent (optional) rather than invented; the prompt says so | `SchemaMismatch`, `ModelFailed` | `model ×1..3` |
| `model.summarize` | `(input: Untrusted<Str>, max_words: Int = 150, focus: Str? = none, opts: GenOpts = {}) -> Untrusted<Str>` | A summary within `max_words` (checked; one retry if over by more than 20 %); `focus` says what to keep | `ModelFailed` | `model ×1..2` |
| `model.rewrite` | `(input: Untrusted<Str>, instruction: Str, opts: GenOpts = {}) -> Untrusted<Str>` | Rewrites the input as instructed (tone, length, format) | `ModelFailed` | `model ×1` |
| `model.translate` | `(input: Untrusted<Str>, to: Str, opts: GenOpts = {}) -> Untrusted<Str>` | Translates into the language named by `to` (a name or BCP 47 tag) | `ModelFailed` | `model ×1` |

## Judging, comparing, ranking

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.judge` | `(candidate: Untrusted<Str>, rubric: Str, opts: GenOpts = {}) -> Untrusted<Judgement>` | `{ verdict: pass \| fail \| unsure, score: Float (0..1), reasons }` against the rubric. The candidate is a `data` section; the rubric is an instruction, so it must be trusted | `SchemaMismatch`, `ModelFailed` | `model ×1` |
| `model.score` | `(candidate: Untrusted<Str>, criteria: [Criterion], opts: GenOpts = {}) -> Untrusted<Scores>` | Scores each `Criterion { name, description, weight }` from 0 to 1 with a reason; `total` is the weighted mean | `SchemaMismatch`, `ModelFailed` | `model ×1` |
| `model.compare` | `(a: Untrusted<Str>, b: Untrusted<Str>, criteria: Str, swap: Bool = true, opts: GenOpts = {}) -> Untrusted<Preference>` | `{ winner: a \| b \| tie, margin: Float, reasons }`. With `swap`, asks twice with the order reversed and reports `tie` when the two answers disagree (position bias control) | `SchemaMismatch`, `ModelFailed` | `model ×1..2` |
| `model.rank` | `<T>(items: [T], show: fn(T) -> Untrusted<Str>, criteria: Str, method: RankMethod = listwise, opts: GenOpts = {}) -> [Scored<T>]` | Orders items best first. `pointwise` scores each item alone (n calls); `listwise` ranks all in one call (up to 20 items, else falls back to pointwise); `pairwise` runs a comparison sort with `model.compare` (about n log n calls, capped by budget) | `SchemaMismatch`, `ModelFailed`, `Invalid` (empty) | `model ×1..n log n` |

## Embeddings and tokens

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.embed` | `(texts: [Untrusted<Str>], model: ModelRef? = none) -> [Vector]` | Embeds each text with `model`, else `memory.embedding_model` (`docs/17-memory.md#configuration`), in batches of 16 through `POST /embeddings`, each batch admitted as one model call for its share of the counted input and one output token. `Vector` is `[Float]` normalised to unit length; the vectors of a labelled text carry its labels | `Unsupported` (no embedding model), `ModelFailed` | `model ×⌈n/16⌉` |
| `model.count_tokens` | `(x: Countable, model: ModelRef? = none) -> TokenCount` | Counts a `Str`, `Prompt` or `Conversation` for a model: `{ tokens, method: exact \| calibrated \| estimated }`, by the same machinery as context breakdowns (`docs/03-agent-engine.md#context-management`). Never loads a model | — | `engine` |
| `model.window` | `(model: ModelRef? = none) -> Int?` | The model's context window as Imperium knows it (the server's, the model table's, or a local model's planned window); `none` when unknown | — | `engine` |
| `model.render` | `(p: Prompt, model: ModelRef? = none) -> Transcript` | The messages a prompt would send, after framing, without sending them | `Invalid` | `pure` |
| `model.prompt_hash` | `(p: Prompt) -> Str` | `sha256:` of the canonical rendered prompt; equal prompts hash equal | — | `pure` |

## Choosing models

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.route` | `(tier: Tier? = none, location: Location? = none, tags: [Str] = [], min_context: Int? = none) -> ModelRef` | Builds a routed reference; nothing is resolved until a call uses it | — | `pure` |
| `model.resolve` | `(m: ModelRef) -> ModelCard` | Asks the router which model the reference would use now (the same choice `spawn_agent` would make), without loading it. `ModelCard`: `{ id, spec, location, tier, tags, reasoning, window?, prices?, local, fits_now?, card_text? }` | `NotFound`, `Denied { by: attenuation }` (location) | `engine` |
| `model.list` | `(query: Str? = none, location: Location? = none, limit: Int = 20) -> [ModelCard]` | The models this frame may use, best match to `query` first, as `list_models` returns them (`docs/04-models-and-routing.md#model-awareness-and-model-cards-implemented`); card texts are untrusted | `Denied` | `tool:list_models` |
| `model.current` | `() -> ModelCard` | The frame's model, resolved | — | `engine` |
| `model.can_reason` | `(m: ModelRef? = none) -> Bool` | Whether effort is sent to this model (Imperium's four-step rule) | `NotFound` | `engine` |
