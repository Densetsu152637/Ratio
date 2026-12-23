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
| `model.generate_as` | `<T>(p: Prompt, opts: GenOpts = {}) -> Untrusted<T>` | Structured generation against `T`'s schema, using the strongest mechanism the backend has, then validation; repairs up to `opts.repairs` (default 2). A `Quote` in `T` is checked against the prompt's evidence (`opts.quote`; chapter 05, "Quoted fields") | `SchemaMismatch`, `ModelFailed`, `Invalid` (a `Quote` in `T` with no evidence to check it against, or a bad `opts.quote`) | `model ×1..1+repairs` |
| `model.generate_rated` | `<T>(p: Prompt, opts: GenOpts = {}) -> Rated<T>` | `model.generate_as::<T>` with log probabilities asked: `{ value: Untrusted<T>, confidence?: Float, model: Str, usage: Usage, attempts: Int }`. `confidence` is the length-normalised probability `exp(mean logprob)` over the tokens of the reply that validated (repairs' tokens excluded); for a unit-only enum `T` it is the label confidence of `model.classify` (below); `none` when the reply has no usable tokens. `model` is the resolved model (from the user's model table, trusted); `usage` sums every call, repairs included (`cached_tokens` 0, `reasoning_tokens` none and `duration` 0 s, which the host does not report); `attempts` counts the calls. `quotes` is present when `T` holds a `Quote` and says what its check did to the reply that was returned (chapter 05, "Quoted fields") | `SchemaMismatch`, `ModelFailed`, `Invalid` (as `generate_as`) | `model ×1..1+repairs` |
| `model.generate_watched` | `<T>(p: Prompt, on_loop: LoopPolicy, nudge: Str? = none, temperature_delta: Float = 0.2, opts: GenOpts = {}) -> Watched<T>` | `model.generate_as::<T>` with the call's hidden reasoning watched for a loop: `{ value: Untrusted<T>, signal?: LoopSignal }`. The policies, the literal-only `nudge` and what is recorded are in chapter 05, "The loop watch" | `SchemaMismatch`, `ModelFailed`, `Unsupported` (a backend that does not stream reasoning), `Invalid` (as `generate_as`; `nudge` without its policy or the reverse; `temperature_delta` outside 0..2) | `model ×1..2 + repairs` |
| `model.generate_n` | `(p: Prompt, n: Int, opts: GenOpts = {}) -> [Untrusted<Str>]` | `n` independent samples (the backend's `n` when it supports it, else `n` calls run in parallel within the frame's width); results in sample order. Temperature defaults to 0.8 when the frame sets none | `ModelFailed` (any sample), `Invalid` (`n` < 1 or > 64) | `model ×n` |
| `model.complete` | `(text: Str, opts: GenOpts = {}) -> Untrusted<Str>` | Raw text completion without a chat template, for endpoints with a completions route (local llama.cpp, vLLM). A raw completion has no channel separation, so its text is an instruction position: trusted text only | `Unsupported`, `ModelFailed` | `model ×1` |
| `model.stream` | `(p: Prompt, on_text: fn(Untrusted<Str>) -> (), until: fn(Untrusted<Str>, Untrusted<Str>) -> Bool = none, opts: GenOpts = {}) -> Untrusted<Streamed>` | As `generate`, calling `on_text` with each text delta as it arrives (in order, on the frame's task). After each delta it calls `until` (when given) with the delta and the text so far; when `until` returns `true`, the request is cancelled (as an `abort`, chapter 03) and the call returns the text so far with `stopped: until`. Returns `{ text, stopped: done \| until \| max_tokens }` (below). `on_text` may not make effects other than `session.stream` and logging; `until` may make none, and both must be a closure written in place, a named function or (for `until`) a call of `think.loop_guard`, so the checker can see their effects (`C0041` refuses an effectful callback and one whose effects cannot be checked: a parameter, a `let`-bound closure, or a call of a function value inside it) | `ModelFailed`, `Invalid` (effectful callback) | `model ×1` |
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

### Host-attested refinement (phase one)

`model.generate_as::<T>(p, refine: {field: selector, ...})` can ask the host to
resolve selected fields against an authoritative snapshot. The argument is named and
may follow `p` and `opts`; there is no positional third argument. The piped form is
`p |> model.generate_as::<T>(refine: {field: selector, ...})`. `T` must be a concrete
record. The literal `refine` record is nonempty and has unique explicit field names;
each selected name must identify a required, top-level, nonsecret field of `T`.

Selectors are literal prelude values, for example
`RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }`, or the
corresponding `RefineTarget.Path` / `RefineTarget.Identifier`. Each target is an
explicit `KeyTarget.Key` with a nonempty constant name, and targets cannot repeat.
Computed, spread, or aliased selectors are refused. Decision fields must be `Int`
or a unit enum with at least two variants; Path and Identifier fields must be `Str`.
Unsupported field types, including `Quote` fields, fail before any effect.

The evaluator checks selectors and canonical keys before any generation. A failed
preflight incurs no model cost. After the optional free-field call, the host validates
the sorted, unique field list, keys, and tag set in the begin request before reading
the snapshot. The wire contract limits `refine` to 32 selected fields. Field names
must be ASCII identifiers of at most
128 bytes. A Decision enum must have 2 to 64 distinct canonical
tags: each tag is the snake_case variant name, is an ASCII identifier of at most 128
bytes, and contains no uppercase letters. Repeated selected fields or targets are
refused. Keys are canonicalized from the target before the call: non-path `key:` and
`symbol:` evidence keys are limited to 128 UTF-8 bytes including the prefix, while
canonical `path:` keys may be up to 256 bytes. Malformed wire data is rejected before
snapshot access.

The result marks selected fields as `Locked<F>` and leaves all other fields subject
to the usual untrusted result labels. `Locked<F>` is the nominal enum
`Kept { value: F } | Superseded { value: Untrusted<F>, basis: Untrusted<[Str]> }`.
`Kept` means the host confirmed the generated value equals its snapshot; `Superseded`
contains the model's replacement and evidence basis. Programs extract either case by
matching the enum. It has no constructors and is not a schema encoding accepted from
the model: the host and interpreter create it after resolving the request. This form
offers no tools and is a separate structured call, not conversation or tool dispatch.

This contract is in integration; phase M8 remains held. It does not change ordinary
generation, and documentation here makes no claim of live runtime availability.

## Conversations and the agent loop

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.chat` | `(conv: Conversation, tools: ToolSet? = none, opts: GenOpts = {}) -> ModelReply` | Runs a safe point on `conv` (steering, background notices, due compaction), sends the conversation with its system prompt and the offered tools (`tools`, default the frame's offered set, always intersected with the frame's tool set; `opts.tool_choice` as chapter 05), appends the assistant message to `conv`, and returns it. The reply's `tool_calls` are the calls the model requested, in its order, each with its `id` (unique within the reply), `name` and `arguments`, labelled as the reply is and with the arguments' own labels; `finish` is `tool_calls` when the model stopped for them. A reply with tool calls to a `model.chat` offering `tools: []` fails (`ModelFailed`), as does one whose calls have an empty or repeated id or arguments that are not JSON. On the main conversation it streams `text_delta` to clients | `ModelFailed`, `Invalid` (`conv` has unanswered tool calls, belongs to another frame, or is the main conversation before the turn was appended) | `model ×1` |
| `model.chat_as` | `<T>(conv: Conversation, instructions: Prompt? = none, opts: GenOpts = {}) -> Untrusted<T>` | A structured reply on a conversation: appends `instructions` (if given) as a user message, asks for a `T` with no tools offered, by the mechanisms of `generate_as`, appends the reply, and returns it decoded. The interpreter renders the instructions (chapter 05, rule 6 included) with the `format` part and sends them rendered; no host renders a prompt. The rendered `format` part is always sent as the request's instructions, so a call without `instructions` sends that part alone, and the host appends it to the conversation as the user's message as it would given instructions. A repair sends the instructions again with the reply and its violations as data. `T` may not hold a `Quote` (`C0055`; `Invalid` if one reaches the call): a conversation's messages are not evidence | `SchemaMismatch`, `ModelFailed`, `Invalid` (as `chat`, or a `Quote` in `T`), `Unsupported` (`decoding: constrained` on a model that enforces no schema) | `model ×1..1+repairs` |
| `model.loop` | `(conv: Conversation, max_steps: Int? = 50, tools: ToolSet? = none, until: fn(ModelReply) -> Bool = none, concurrent: Bool = true, guard: LoopGuard? = none, opts: GenOpts = {}) -> LoopResult` | The tool-using agent loop: `model.chat`; if the reply has no tool calls, stop; else `tools.dispatch_all` the calls (concurrently when `concurrent` and the engine allows) and repeat; stop early when `until` is given and holds after a step, or when `guard` finds the steps repeating. `max_steps: none` is no step cap (below). Returns `{ text, steps, stopped: done \| max_steps \| until \| looping, last: ModelReply }` | `ModelFailed`, `Invalid` (`max_steps` below 1; `none` with neither a guard nor a budget; a guard out of range), and whatever a step's `model.chat`, `tools.dispatch_all` or `context.pending` raises | `model ×1..max_steps`, plus each dispatched tool's own permission |

`model.loop` is the native loop's body in one built-in; `std:default` (chapter 08) shows it
written out in Ratio, which is how a harness changes one part of it. It is evaluated over the
seams a program already has: each step is a `model.chat(conv, tools, opts)` and, when the reply
has tool calls, a `tools.dispatch_all(conv, calls, concurrent)`, both made at the `model.loop`
call's site exactly as the written-out calls would be (admitted, charged, permission-checked,
guarded and taped as those calls; a replay drives the loop from their tape entries), so a host
implements nothing for it beyond `chat` with tool calls, the typed tool answers of
`HOST_API_VERSION` 5 and `context.pending` (an empty list when nothing is pending). The order within a step: the reply is counted as a step; a reply without
tool calls ends the loop (`done`, whatever `until` would say); otherwise its calls are
dispatched, so the conversation never ends with unanswered calls; then `until`, when given, is
called with the reply (`until`); then, if `steps` has reached `max_steps`, the loop stops
(`max_steps`; *The loop guard*, below, comes between the two). `text` is the last reply's text and `last` the last reply; the result carries
the labels of every reply, every tool result, every `context.pending` answer and every `until`
answer. As `std:default`'s `run`, a reply without tool calls is followed by
`context.pending(conv)`: when a steering message is pending, the loop goes on to another step
(after the `max_steps` check, so at `max_steps` it stops there), whose `model.chat` takes the
message at its safe point; otherwise it ends (`done`). `max_steps` has no upper bound: the
frame's budgets end a long loop. Unlike `run`, which stops at once at a `max_steps` of 0,
`model.loop` refuses a `max_steps` below 1 (`Invalid`), because a `LoopResult`'s `last` needs a
reply.

**No step cap.** `max_steps: none` sets no cap on the loop's steps. Something else must then be
able to end it: a `guard`, or a `budget` that caps `tokens`, `cost`, `wall`, `model_calls` or
`tool_calls` on the harness or the `with` block the call is written in. The checker refuses the
call otherwise (`C0069`). `until` is no bound, since it may never hold, and neither is a budget of
the interpreter's own `steps`, which every session caps. A `max_steps` whose type is optional
counts as `none`, and a `guard` whose type is optional as absent. The interpreter checks the values
again and raises `Invalid` before the first model call.

**The loop guard.** `guard: { repeats, period }` (3 and 4 by default; 2 to 16 and 1 to 16) detects
a loop that repeats itself. It caps nothing. After each step's calls have run it digests the step:
the calls' names and arguments, and their results' outcomes and texts. When the last steps are one
step, or one cycle of up to `period` steps, made `repeats` times in a row, the loop stops
(`looping`) with every call answered. A step whose arguments or results differ is progress, a poll
whose answer changes included, and is never counted, however long the loop runs. `until` is asked
first. Before it stops as `looping`, the loop asks `context.pending(conv)`: a pending steering
message changes what the model is asked, so it starts the guard afresh and the loop goes on to
another step (after the `max_steps` check), whose `model.chat` takes the message. A steering
message that keeps the loop going past a reply without tool calls starts it afresh too. The digest
costs an interpreter step per 64 bytes, charged only when a guard is given.

```ratio
type LoopGuard = { repeats?: Int, period?: Int }
```

`model.chat_as` is evaluated since slice D: its request reaches the host's `chat` with its
rendered instructions and its schema.

## Language tasks

Each of these uses a built-in prompt (replaceable with `instructions:`) and a fixed output schema.

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.classify` | `<E>(input: Untrusted<Str>, opts: GenOpts = {}) -> Classified<Untrusted<E>>` | Constrains the reply to one variant of the unit-only enum `E` (`model.classify::<Kind>(x)`); returns `{ label: E, confidence? }`; with `opts.sampling.logprobs` (any value from 1) the confidence is the label's probability (below), else `none`. The label is a trusted scalar (`Untrusted<E>` is `E` for a unit-only enum; at any other type the checker keeps it untrusted, so `classify::<Str>` launders nothing) | `SchemaMismatch`, `ModelFailed`, `Invalid` (`E` not a unit-only enum) | `model ×1` |
| `model.choose` | `(input: Untrusted<Str>, options: [Str], opts: GenOpts = {}) -> Chosen` | Constrains the reply to one of the strings; returns `{ index: Int, label: Untrusted<Str>, confidence? }`, the confidence as `classify`'s. The label is the model's output and stays untrusted; use `options[c.index]` for the trusted string | `SchemaMismatch`, `ModelFailed`, `Invalid` (empty or duplicate options) | `model ×1` |
| `model.extract` | `<T>(input: Untrusted<Str>, what: Str? = none, opts: GenOpts = {}) -> Untrusted<T>` | Extracts a `T` from the input; `what` describes what to look for. Fields the input does not support must be absent (optional) rather than invented; the prompt says so. A `Quote` in `T` is checked against the `input` (labelled `"input"`; `opts.quote.ground` is `Invalid` here), and the prompt then asks for quotes copied word for word | `SchemaMismatch`, `ModelFailed`, `Invalid` (a bad `opts.quote`) | `model ×1..3` |
| `model.summarize` | `(input: Untrusted<Str>, max_words: Int = 150, focus: Str? = none, opts: GenOpts = {}) -> Untrusted<Str>` | A summary within `max_words` (checked; one retry if over by more than 20 %); `focus` says what to keep | `ModelFailed` | `model ×1..2` |
| `model.rewrite` | `(input: Untrusted<Str>, instruction: Str, opts: GenOpts = {}) -> Untrusted<Str>` | Rewrites the input as instructed (tone, length, format) | `ModelFailed` | `model ×1` |
| `model.translate` | `(input: Untrusted<Str>, to: Str, opts: GenOpts = {}) -> Untrusted<Str>` | Translates into the language named by `to` (a name or BCP 47 tag) | `ModelFailed` | `model ×1` |

**Label confidence** (`classify`, `choose`; opt-in, so a request without
`opts.sampling.logprobs`, its digest and its tape are unchanged). The request asks for log
probabilities and the reply keeps its tokens. The **label span** is a byte range of the raw reply
text: the contents of the top-level JSON string between its quotes (code fences and leading text
counting in the offsets), or the bare word for a string schema. The label's tokens are those whose
byte range, the cumulative byte lengths of the reply's tokens, overlaps the span; the confidence
is `exp(Σ logprob)` over them, summed in index order with plain binary64 additions and the
deterministic `exp` of `math.exp`. It is `none` when the raw text of the span is not exactly the
label (an escape: the reply `"b\u0075g"` decodes to `bug`, but its tokens are not the label's),
and `none` with one `ratio_log` warning per call site in an evaluation when the tokens are
missing, more than 65,536, have a log probability that is not finite or is above 0, or do not
concatenate to the reply. The tokens are charged `⌈t / 64⌉` steps for `t` tokens, before the span
is computed, on top of the parse. The confidence carries the reply's labels; it is a trusted
`Float` but model-derived for `C0039` and `C0053`. Under constrained decoding the probabilities are
the backend's, uncalibrated, and comparable only within one backend. `Rated.mechanism` says which
mechanism the host reports enforced the reply's schema (`native`, `grammar`; `none` when none
did, or no schema was sent): a claim for reporting, never for validation (chapter 05).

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
| `model.count_tokens` | `(x: Countable, model: ModelRef? = none) -> TokenCount` | Counts a `Str` or a `Prompt` (rendered by the interpreter) for a model (`model`, else the frame's): `{ tokens, method: exact \| calibrated \| estimated }`, through the host's typed count (chapter 10), by the same machinery as context breakdowns (`docs/03-agent-engine.md#context-management`). Image-bearing prompts require the image-aware host count and an exact result; they cannot use an estimated fallback. An input-bearing effect: taped as a `count` entry (the digest of the model and what is counted) and answered from it in replay. The count carries the labels of what it counted. Never loads a model. A `Conversation`, which the engine holds, is counted by the engine as before (an engine operation, as `context.tokens`) | `Denied { by: secrecy }` (a secret, or a labelled conversation, counted for a hosted model), `Invalid` (`model` names no model), `Unsupported` (images are not supported) | `engine` |
| `model.window` | `(model: ModelRef? = none) -> Int?` | The model's context window as Imperium knows it (the server's, the model table's, or a local model's planned window); `none` when unknown | — | `engine` |
| `model.render` | `(p: Prompt, model: ModelRef? = none) -> Transcript` | The messages a prompt would send, after framing, without sending them. Each message exposes its text and ordered image list separately; image-aware host request rendering preserves text/image interleaving. The optional model does not trigger a host capability check | `Invalid` | `pure` |
| `model.prompt_hash` | `(p: Prompt) -> Str` | `sha256:` of the canonical rendered prompt, including ordered image MIME type, dimensions and SHA-256 but not pixel bytes; equal prompts hash equal. Text-only canonical hashes are unchanged | — | `pure` |
| `model.prioritize` | `<P>(p: P, priority: Int) -> P` | `p` with `priority` on every trimmable section of it (`context`, `data`, `image` and `example`, those of an included prompt too); a required section keeps none. 1 is dropped first by `model.fit`, 9 last. `P` is a `Prompt` or a `TrustedPrompt`, and the result has the type of the argument. The priority is not part of the rendered form, so `model.prompt_hash` is unchanged. The priority's labels become the prompt's own labels, since a priority decides what `model.fit` drops. A section's `priority n` clause is sugar for it, spliced without the included mark (chapter 05, *Fitting a prompt*; chapter 02, rule 16). Charged `linear` over the number of sections | `Invalid` (a priority outside 1..9) | `pure` |
| `model.fit` | `(p: Prompt, tokens: Int, model: ModelRef? = none, count: CountMode = exact, summarize: Summarize? = none, truncate: Bool = false) -> Fitted` | Fits `p` into `tokens` input tokens for `model` (the frame's when absent) by the fixed rule of chapter 05, *Fitting a prompt*, and returns `{ fitted, tokens, method, trims }`: the prompt, its final count, how the counts were made and what was trimmed, in the order it went. `count: exact` counts with the host's typed count for `model` (an effect at the call's site, taped as `count` entries, chapter 10); `count: estimate` is pure arithmetic, `⌈bytes / 4⌉`, `method: estimated`, and takes no host. `summarize` has the dropped `context` turns summarised by one model call (`model`, else the call's, else the frame's) and keeps the last `keep_turns` turns of each `context` section; `truncate` cuts a text `data` section instead of dropping it where that is enough. The result's `fitted` is a `Prompt`, whatever `p` was. Never trims a required section. The decision is one `fit` event on the tape (chapter 01) | `Invalid` (the required sections alone, or with every unit that may be removed gone, over `tokens`; more than 512 units; `tokens` negative; `model` naming no model; `summarize.max_words` outside 1..10,000 or `keep_turns` outside 0..512; an `image` section under `estimate`), `Unsupported` (the selected host or model does not support images), `Denied { by: secrecy }` (a secret counted, or summarised, for a hosted model), `ModelFailed` (the summary) | `model ×0..1` (with `summarize`); the counts are `engine` effects, which the checker's table declares with the `model` effect kind, so `model.fit` is refused where a model call is |
| `model.verify_example` | `<S>(example: Example<S>, checks: [Check<Example<S>>]) -> Example<S>` | Runs every check on the example, as `think.check` does (checks may make effects), and returns the example with the `Verified` of its `input`, `output` and `tags` (chapter 05, *Dynamic examples*; chapter 03, *Verified*). Charged as the checks are | `Invalid` (no check, a check failed or raised, naming them) | `pure` |
| `model.example_pool` | `<S>(examples: [Example<S>], model: ModelRef? = none) -> ExamplePool<S>` | Builds a pool: verifies every example (its `Verified` binds its own text; chapter 05, *Dynamic examples*), then embeds every `input` with `model` (else `memory.embedding_model`) as one `model.embed`, in batches of 16, and keeps the vectors and the model's id. Build it once and keep it (`cached(scope: session)` keeps labels). The result carries the labels of the vectors | `Invalid` (no example, more than 10,000, an example without a `Verified`, mixed vector sizes, `model` naming no model), `Unsupported` (no embedding model), `ModelFailed`, `Denied { by: secrecy }` (a secret embedded with a hosted model) | `model ×⌈n/16⌉` |
| `model.examples` | `(pool: ExamplePool<Str>, query: Untrusted<Str>, k: Int = 3, by: ExampleSelect = similar, tags: [Str] = [], order: ExampleOrder = ranked, diversity: Float = 0.0) -> TrustedPrompt` | Picks `k` examples by the rule of chapter 05, *Dynamic examples*, and returns them as `example` sections (an empty prompt for none). `similar` embeds the query with the pool's model; `tagged` embeds nothing. Verifies the pool's examples again. The choice is one `select` event. The result carries the labels of the query, the pool and every example examined. The `examples` prompt section is sugar for it or for `model.examples_framed`, chosen by the pool's type (chapter 05, *Dynamic examples*) | `Invalid` (`k` outside 0..16, `diversity` outside 0..1, an unverified example, `similar` on a pool without vectors, a query whose embedding is not of the pool's size), `Unsupported`, `ModelFailed`, `Denied { by: secrecy }` | `model ×1` (`similar`), `pure` (`tagged`, or no candidate); the checker's table declares the `model` effect kind |
| `model.examples_framed` | `<S>(pool: ExamplePool<S>, query: Untrusted<Str>, k: Int = 3, by: ExampleSelect = similar, tags: [Str] = [], order: ExampleOrder = ranked, diversity: Float = 0.0) -> Prompt` | The same choice, rendered as `data` sections labelled `example <i> input` and `example <i> output` after one fixed trusted line (chapter 05), for a pool of untrusted text | as `model.examples` | `model ×1` (`similar`), `pure` (`tagged`, or no candidate); the checker's table declares the `model` effect kind |

**Dynamic examples** (`example_pool`, `examples`, `examples_framed`): the rule, the labels and the
`select` event are chapter 05's *Dynamic examples*; this chapter lists the types.

```ratio
type Example<S> = { input: S, output: S, tags: [S], verified?: Verified }
type ExamplePool<S> = { examples: [Example<S>], vectors?: [Vector], model?: Str }
enum ExampleSelect { similar, tagged }
enum ExampleOrder { ranked, pool }
```

**Fitting** (`prioritize`, `fit`): the rule, the order, the summary, the labels and what the tape holds
are chapter 05's *Fitting a prompt*; this chapter lists the types.

```ratio
type Fitted = { fitted: Prompt, tokens: Int, method: CountMethod, trims: [Trim] }
type Trim = { kind: Str, label?: Untrusted<Str>, index: Int, tokens: Int, how: TrimHow }
enum TrimHow { dropped, truncated, summarised }
enum CountMode { exact, estimate }
type Summarize = { model?: ModelRef, max_words?: Int, keep_turns?: Int }   // 150 and 2 when absent
```

`Trim.kind` is `context`, `data`, `example` or `image`; `label` is a `data` section's label
(untrusted: it may come from untrusted text); `index` is the unit's number in rendered order;
`tokens` is what the trim freed (a truncated unit's count before the cut minus after). The field
of `Fitted` that holds the prompt is `fitted`, since a field of a shared type is never given a
keyword's name ([Naming and argument conventions](README.md#naming-and-argument-conventions)).

## Choosing models

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `model.route` | `(tier: Tier? = none, location: Location? = none, tags: [Str] = [], min_context: Int? = none) -> ModelRef` | Builds a routed reference; nothing is resolved until a call uses it | — | `pure` |
| `model.resolve` | `(m: ModelRef) -> ModelCard` | Asks the router which model the reference would use now (the same choice `spawn_agent` would make), without loading it. `ModelCard`: `{ id, spec, location, tier, tags, reasoning, window?, prices?, local, fits_now?, card_text? }` | `NotFound`, `Denied { by: attenuation }` (location) | `engine` |
| `model.list` | `(query: Str? = none, location: Location? = none, limit: Int = 20) -> [ModelCard]` | The models this frame may use, best match to `query` first, as `list_models` returns them (`docs/04-models-and-routing.md#model-awareness-and-model-cards-implemented`); card texts are untrusted | `Denied` | `tool:list_models` |
| `model.current` | `() -> ModelCard` | The frame's model, resolved | — | `engine` |
| `model.can_reason` | `(m: ModelRef? = none) -> Bool` | Whether effort is sent to this model (Imperium's four-step rule) | `NotFound` | `engine` |
| `model.cascade` | `<T>(p: Prompt, tiers: [ModelRef], accept: fn(Rated<T>) -> Bool = none, min_confidence: Float? = none, carry: Bool = false, budget: Budget? = none, opts: GenOpts = {}) -> Cascaded<T>` | For each tier in order, one attempt: `model.generate_rated::<T>(p, opts` with `model` set to the tier`)`. A candidate (an attempt that produced a validated value) is **accepted** when its confidence is at least `min_confidence` (a candidate without one fails it) and `accept`, when given, returns `true`; `accept` is called only for a candidate that passed the threshold. Stops at the first accepted candidate. Outcomes, escalation and `budget` below. A `Quote` in `T` is checked in every attempt as in `generate_rated`, and `accept` may read `r.quotes` | errors of `accept`; the last tier's error when no tier produced a candidate; `Budget` (below); `Invalid` (no tiers, more than 8, `min_confidence` outside 0..1, neither `accept` nor `min_confidence`, a `budget` cap other than `tokens`, `cost`, `model_calls`) | `model ×1..tiers × (1 + repairs)`, plus `accept`'s own |

**Cascades.** `Cascaded<T>`, `CascadeAttempt` and `CascadeStop` are among the shared types
(README). A call that leaves out both `accept` and `min_confidence` would accept its first tier
always: it is refused by the checker (`C0012`) and, through a function value, when it runs
(`Invalid`).

- **Outcomes.** The first accepted candidate is returned (`accepted: true`, `stopped: accepted`).
  Once every tier was tried, the most recent candidate is returned (`accepted: false`,
  `stopped: exhausted`, its `tier` saying which), also when later tiers failed. With no
  candidate at all, the last tier's error is raised, with the labels of everything examined.
- **Escalation.** `SchemaMismatch` after the attempt's repairs, `ModelFailed`, and a `Timeout` of
  the attempt's own call are recorded in `attempts[].error` and the cascade moves to the next
  tier. Everything else propagates: `Timeout` of an enclosing scope, `Budget` of the frame or an
  ancestor, `Cancelled`, `Replay`, `Denied` and `Unsupported`. A tier the data may not reach
  (`Denied { by: secrecy }`, `Denied { by: attenuation }`) fails the call; it is never skipped.
- **`budget`** is a child ledger node under the frame's, with the caps it gives, and every
  generation of the cascade is admitted against that node and its ancestors by reservation, so
  the cap is enforced by admission. A call that the frame or an ancestor would refuse as well is
  the frame's refusal and propagates as its `Budget`. When the node alone refuses, the cascade
  returns the most recent candidate with `stopped: budget`, or, with none, raises
  `Budget { which }` for the node's cap, which the cascade's caller may catch. Model calls inside
  `accept` are charged to the frame, at their own sites. The node's opening is the tape's `cap`
  event (chapter 01).
- **Missing confidence.** Under `min_confidence` a reply without a confidence fails the threshold
  and escalates. (Once the model card says which backends give log probabilities, a tier that
  gives none raises `Unsupported` before its call; until then it is tried.)
- **`carry`.** With `carry: true`, a rejected candidate's reply is added to the next tier's prompt
  as a `data` section labelled "an earlier attempt (rejected)". Off by default.
- **Labels and taint.** The result carries the labels of the prompt, every reply examined and
  every `accept` result; the value keeps its own. The value is `Untrusted<T>` at every confidence;
  `accept`'s parameter, `accepted`, `confidence` and `tier` are model-derived for `C0039`.
- **Charging and replay.** Every attempt is charged as `model.generate_rated` (rendering,
  admission, parse), rejected ones in full, and appears in `attempts[].usage`. Every generation
  is an effect at the cascade's site numbered by occurrence, with its attempt number continuing
  across tiers; each decision follows from taped replies, callback results and recorded
  admissions, so replay recomputes it.
