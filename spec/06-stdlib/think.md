# `think`: reasoning methods

These built-ins package common ways of making a model reason better. Each one is a short program
over `model.*` and control flow, shipped in the standard library with its prompt texts (in
`ratio_ir::prompts`, part of the IR hash of every package that uses them); a harness can rewrite
any of them in Ratio when it needs a variant.
Single-shot calls (`model.generate*`) never see a conversation, so a critique, a judgement or a
vote is not anchored by the reasoning that produced the work it looks at.

Functions that take another function (`sample`, `expand`, `score`, …) accept harnesses as well
(chapter 04): pass a harness to run that part with its own model, tools and budget.

## Structured thinking

`think.steps`, `think.plan`, `think.replan`, `think.decompose`, `think.hypothesize`,
`think.reflect`, `think.rubric`, `think.critique`, `think.verify` and `think.counterexample`
take `lower: single | two_call` (default `single`) and `tokens`, the bound of the draft under
`two_call`: a free call first, then the structured call with its reply as data
([chapter 05](../05-thinking.md#reason-free-constrain-late)). The model calls in the tables are
those of `single`; `two_call` adds one.

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.steps` | `<A>(p: Prompt, steps: [Str], visible: Bool = true, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Stepped<A>` | One structured call whose schema has one note field per step, in order, and an `answer: A`. Returns `{ answer: Untrusted<A>, trace: [Untrusted<StepNote>] }`. With `visible: false` the notes are returned in `trace` only and never logged. An `A` that holds a `Quote` always lowers as `two_call`, its quotes checked against the prompt's `data` sections; `lower: single` is then refused (`C0055`; `Invalid` if it reaches the call) | `SchemaMismatch`, `ModelFailed`, `Invalid` (no steps, more than 12) | `model ×1..3` |
| `think.scratchpad` | `() -> Scratchpad` | A new private notes buffer for this frame (chapter 05). At most 64 KiB; older notes are dropped first with a marker. Deferred: it needs per-frame mutable state, and until then `scratchpad`, `note` and `notes` raise `Unsupported` ("arrives with a later stage") | — | `pure` |
| `think.note` | `(pad: Scratchpad, text: Untrusted<Str>) -> ()` | Appends a note (also `pad.note(text)`) | `Invalid` (pad from another frame) | `pure` |
| `think.notes` | `(pad: Scratchpad, last: Int? = none) -> Untrusted<Str>` | The notes, newest last, optionally only the last `n` (also `pad.text()`) | — | `pure` |
| `think.step_back` | `(question: Untrusted<Str>, opts: GenOpts = {}) -> Untrusted<Str>` | Asks for the general principle or concept behind the question before answering it; returns the principle text, for use as a `data` section in the answering prompt | `ModelFailed` | `model ×1` |
| `think.until` | `<T>(init: T, step: fn(T) -> T, stop: Stop, score: fn(T) -> Float = none) -> Iterated<T>` | Applies `step` repeatedly from `init` until `stop` fires (chapter 05); with `score`, `no_progress` and `converged` use it. Returns `{ value, rounds, stopped, best_score? }`, where `value` is the best-scoring value when `score` is given, else the last. Without `max_rounds` the loop stops at 10,000 rounds; `Stop.budget` is not read | Errors of `step` | as `step` |

## Planning, decomposition, reflection

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.plan` | `(goal: Untrusted<Str>, context: Prompt? = none, max_steps: Int = 8, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Plan>` | A plan in Imperium's `update_plan` shape: goal, ordered steps with acceptance checks and dependencies, assumptions, open questions. Steps that depend on later steps are refused and repaired | `SchemaMismatch`, `ModelFailed` | `model ×1..3` |
| `think.replan` | `(plan: Untrusted<Plan>, step: Untrusted<Str>, reason: Untrusted<Str>, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Plan>` | Revises the remaining steps after `step` failed for `reason`; steps marked `done` are kept unchanged (checked) | `SchemaMismatch`, `ModelFailed`, `NotFound` (no such step) | `model ×1..3` |
| `think.decompose` | `(task: Untrusted<Str>, max_parts: Int = 6, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<[Subtask]>` | Splits a task into self-contained parts, each `{ title, brief, depends_on: [Str], kind: research \| change \| check }`, each brief written to stand alone (the shape of a `spawn_agent` brief) | `SchemaMismatch`, `ModelFailed` | `model ×1..3` |
| `think.hypothesize` | `(observations: Untrusted<Str>, n: Int = 3, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<[Hypothesis]>` | `n` distinct explanations, each `{ statement, check, likelihood: Float }`, where `check` is how to tell it apart from the others | `SchemaMismatch`, `ModelFailed` | `model ×1` |
| `think.reflect` | `(trace: Untrusted<Str>, outcome: Str, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Reflection>` | After an attempt, `{ what_happened, mistakes: [Str], lessons: [Str] }`; lessons are phrased as reusable rules (the shape of a `lesson` memory) | `SchemaMismatch`, `ModelFailed` | `model ×1` |
| `think.rubric` | `(task: Untrusted<Str>, n: Int = 5, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<[Criterion]>` | Writes `n` grading criteria for a task, each `{ name, description, weight }`, for `model.score` and `think.critique` | `SchemaMismatch`, `ModelFailed` | `model ×1` |

## Critique, revision, verification

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.critique` | `(work: Untrusted<Str>, rubric: Str, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Critique>` | `{ pass: Bool, issues: [{ severity: blocker \| major \| minor, location?, problem, fix? }], summary }`. `pass` must be false when any blocker is listed (checked, repaired) | `SchemaMismatch`, `ModelFailed` | `model ×1..3` |
| `think.revise` | `(work: Untrusted<Str>, critique: Untrusted<Critique>, opts: GenOpts = {}) -> Untrusted<Str>` | Rewrites the work to address the issues, blockers first, changing nothing the critique did not raise | `ModelFailed` | `model ×1` |
| `think.refine` | `<T>(draft: T, critique: fn(T) -> Untrusted<Critique>, revise: fn(T, Untrusted<Critique>) -> T, stop: Stop = { max_rounds: 3 }) -> Refined<T>` | The critique-and-revise loop: critique; stop if `pass` (or `stop.until`); else revise. Returns `{ value, rounds, history: [Untrusted<Critique>], stopped }`; `value` is the last revision, or the draft when the first critique passes | Errors of the callbacks | as callbacks |
| `think.verify` | `(claim: Untrusted<Str>, evidence: [Untrusted<Str>], opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Verification>` | Checks a claim against numbered evidence only: `{ status: supported \| refuted \| unknown, citations: [Int], reasons }`. A `supported` with no citations is repaired to `unknown` | `SchemaMismatch`, `ModelFailed` | `model ×1..2` |
| `think.check` | `<T>(value: T, checks: [Check<T>]) -> CheckReport` | Runs each `Check { name, run: fn(T) -> Bool }` in order (all of them, not stopping at the first failure); `{ passed, results: [{ name, ok, error? }] }`. A check that raises counts as failed with its error. Checks may make effects (run tests, read files) | — | as checks |
| `think.counterexample` | `(claim: Untrusted<Str>, context: Prompt? = none, opts: GenOpts = {}, lower: Lowering = single, tokens: Int? = none) -> Untrusted<Counterexample?>` | Tries to find an input or case that breaks the claim; `none` when the model finds none. A returned counterexample is a candidate to check, not proof | `SchemaMismatch`, `ModelFailed` | `model ×1` |

## Sampling, voting, consensus

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.vote` | `<T>(candidates: [T], key: fn(T) -> Untrusted<Str>) -> Vote<T>` | Groups candidates by `key` and picks the largest group; ties go to the group whose first member came first. Returns `{ winner: T, key, counts: Map<Untrusted<Str>, Int>, agreement: Float, failures: Int }` where `winner` is the first member of the winning group, `agreement` its share of the candidates, and `failures` is 0 | `Invalid` (no candidates) | `pure` |
| `think.self_consistency` | `<T>(n: Int, sample: fn() -> T, key: fn(T) -> Untrusted<Str>, parallel: Bool = true, early_stop: Bool = false) -> Vote<T>` | Calls `sample` `n` times (in parallel within the frame's width when `parallel`), then `think.vote` over the samples that returned. Samples that raise are dropped and counted in `Vote.failures` (never as a key of `counts`, so no answer can collide with them); if all raise, the error of the first sample in order propagates. With `early_stop`, sampling runs in deterministic batches of `n − m` (`m` the strict majority of `n`; batches of one without `parallel`), the stop rule checked after each, and stops once the leading key holds a strict majority of `n`, so the number of calls is the same live and in replay; `counts` and `failures` then cover only the samples taken. At most 256 samples | Errors of `sample` (all failed) | as `sample` ×n |
| `think.best_of` | `<T>(n: Int, sample: fn() -> T, score: fn(T) -> Float, parallel: Bool = true, early_stop: Bool = false, good_enough: Float? = none) -> Scored<T>` | `n` samples, each scored; returns the highest (first on ties), with `samples` set to the number of samples taken. With `early_stop`, sampling runs in deterministic batches of ⌈n/2⌉ and stops after the batch in which a sample scores at or above `good_enough` (at most 256 samples; `Scored.samples`, in the README's shared types, is the number taken); `early_stop: true` with `good_enough: none` is refused (a checker error when both are written as literals, else `Invalid`) | as `self_consistency`; `Invalid` (`early_stop` without `good_enough`) | as callbacks ×n |
| `think.consensus` | `<T>(answers: [T], method: ConsensusMethod = majority, show: fn(T) -> Untrusted<Str> = text.show, opts: GenOpts = {}) -> Consensus<T>` | `majority` (more than half share a `show` text), `unanimous` (all do), or `judge` (a model reads all answers as data and picks or merges one). Returns `{ value?: T, agreed: Bool, dissent: [T] }` | `ModelFailed` (judge) | `pure`, or `model ×1` for `judge` |
| `think.reconcile` | `(answers: [Untrusted<Str>], question: Untrusted<Str>, opts: GenOpts = {}) -> Untrusted<Str>` | Writes one answer consistent with the points the answers agree on, and states the points of disagreement it could not settle | `ModelFailed` | `model ×1` |
| `think.debate` | `(question: Untrusted<Str>, sides: [fn(DebateTurn) -> Untrusted<Str>], judge: fn(DebateRecord) -> Untrusted<Judgement>, rounds: Int = 2) -> DebateResult` | Each round, each side gets `DebateTurn { question: Untrusted<Str>, round: Int, record: DebateRecord }` (every earlier argument as data) and argues; after the last round the judge gets the whole record. Sides of a round run in parallel. Returns `{ record, verdict, winner?: Int }`; `winner` is `none`, since nothing derives it from the verdict yet. At most 20 rounds. Sides are typically harnesses with different models or system prompts | Errors of callbacks; `Invalid` (fewer than 2 sides) | as callbacks |

## Answering from evidence

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.answer_from` | `(passages: [Passage], question: Untrusted<Str>, tokens: Int? = none, max_quotes: Int = 3, verify: Bool = false, opts: GenOpts = {}) -> Untrusted<PassageAnswer>` | Answers `question` from the numbered passages only, and returns either `Answered { answer, cites, quotes, shown }` or `Insufficient { why, missing?, shown }`. A `match` on the result must write what happens on `Insufficient`, so an answer cannot be read without it. The rules are below | `Invalid` (more than 64 passages, `max_quotes` outside 1 to 8, a question that does not fit `tokens`, evidence over 4 MiB, `opts.quote.ground`), `SchemaMismatch`, `ModelFailed`, `Denied` | `model ×0..2`, plus `×1..2` with `verify` |

`Passage` is `{ id, text, source? }`. Only `text` is shown to a model; `id` and `source` are the
caller's own handles (a document id, a URL) and are never rendered, sent to a host or put in a
request's digest. The caller maps `cites` and `shown` back to `passages[i].id`.

**The request.** Passages are numbered from 1 in list order and rendered as `data` sections
labelled `passage 1`, `passage 2`, and so on; the question is a `data` section labelled
`question`. The instruction (a built-in text, part of the IR hash of a package that uses the
built-in) tells the model to answer from the passages only, to copy the shortest excerpts that
show the answer word for word, and to say what is missing when they do not contain the answer.
The reply has a fixed schema: a status (`answered` or `insufficient`), the answer, up to eight
excerpts as plain strings, and what is missing. The excerpts are asked for without a quote clause,
so a reply that abstains is never repaired for excerpts it should not have sent.

**Order of decisions.**

- **No passages** gives `Insufficient { why: no_passages }` with no model call and no tape entry.
- **The model's own abstention** is honoured first: `Insufficient { why: model_abstained, missing }`,
  its excerpts unread, no repair and no verification.
- **Excerpts are checked** with the rule of chapter 05, *Quoted fields*, against the passages the
  model was shown, in both forms, exactly as a `Quote` field is. An answered reply of which no
  excerpt is found, or which has none, costs one repair call when `opts.repairs` (default 1 here)
  leaves one, with the problems as data. An answer that still has no verified excerpt, or is
  blank, is dropped: `Insufficient { why: no_quote }`. The caller can tell `no_quote` (asserted
  without support), `model_abstained` and `unverified` apart. `opts.quote` may set `exact`,
  `min_chars`, `max_chars` and `repair`; it may not name sections.
- **`cites` are derived, not claimed.** They are the indexes into `passages`, ascending, of every
  passage that contains a verified excerpt. The model is never asked for passage numbers, so a
  wrong one cannot exist. `cites` means "contains the quoted text", not "the answer relied on
  this passage": an excerpt found in two passages cites both. `quotes` are the verified excerpts
  in the model's order, at most `max_quotes`; each one's `source` and `found` index the passages
  that were shown (`shown`), which are the passages themselves when nothing was cut.
- **Entailment is opt-in.** An excerpt shows the model read something that is there, not that it
  supports the answer. With `verify: true`, one `think.verify` call over the excerpt texts alone
  (so it cannot lean on text the model did not quote) turns any verdict but `supported` into
  `Insufficient { why: unverified }`. A support number mismatch (the answer says 45, the excerpt
  says 30) is not caught without it.

**Fitting.** With `tokens`, the prompt goes through `model.fit(..., truncate: true)` (chapter 05,
*Fitting a prompt*). The question has priority 9 and passage `i` of `n` (0-based, best first: the
caller's order is the rank) has `8 - min(6, ⌊6i / (n - 1)⌋)`, 8 when `n` is 1, so the last passage
is cut or dropped first. Passage numbers do not change when others are dropped. `shown` lists the
passages (indexes into `passages`) the model saw, any part of them, so a caller can tell evidence
that was cut from evidence that was absent; an excerpt from a dropped or cut-off span is not
found. A question that was dropped or cut is `Invalid`: an answer without its question is not an
answer. Counts are the typed count of `model.fit`; the fit counts with the frame's model. Without
`tokens` the passages go whole, bounded by 64 passages and the 4 MiB of evidence a `Quote` is
checked against.

**Labels.** The result carries the labels of every passage, shown or not (which were cut
depended on sizes), of the question and of the replies. Any secret passage given to a hosted
model, shown or dropped by the fit, is refused as for any call (`Denied { by: secrecy }`). Nothing is trusted: a passage is data, an excerpt of
it is data, and an answer derived from hostile evidence is still `Untrusted`. `answer_from` does
not judge how reliable a passage is; the caller weighs passages by `source` before passing them.

**Charge.** `model ×0..2` without `verify`: none for no passages, otherwise one to `1 + repairs`
calls, at most one of them for excerpts; `verify` adds the `think.verify` call (`×1..2`). The
fit's counts and the excerpt check (chapter 05) are charged as there. No summarisation is
offered. The check is a pure function of the recorded replies, so replay needs no new tape
entry.

## Formal objects

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.formalise` | `<T, Operands>(p: Prompt, kind: FormalKind, operands: Operands, formal: FormalOpts = {}, validate: fn(Computed<T>) -> [Str] = none, opts: GenOpts = {}) -> Formalised<T>` | Asks the model to write a formal object of `kind` for the task in `p`, over the named `operands`; an evaluator evaluates it; on a structured error the model is asked to repair it, at most `opts.repairs` times (2 when absent). Returns `Done { value, attempts }` with the `Computed<T>` or `Failed { why, errors, object?, attempts }`. A `match` on the result must handle `Failed`, and a reply that never validates ends as `Failed`, never `SchemaMismatch`. The kinds, the operand rules and the evaluators are in [`formal`](data.md#formal) | `Invalid` (a `T` the kind cannot produce, an operand the kind cannot take, a bound exceeded before any call, a `Quote` operand that is not a number, `constraint` without `via`), `ModelFailed`, `Denied`, `ToolFailed` (solver transport) | `model ×1..1+repairs`, plus `tool:mcp__<server>__<tool>` ×attempts with `via` |

`T` is what the kind produces: `Int`, `Float`, `Bool`, `Sat` or `[Span]`. The result `Done.value`
is a `Computed<T>` (chapter 03): the value, the object the model wrote, and which evaluator ran
it. The checker refuses a `T` the kind cannot produce, written as a literal `kind`, and an
operand record that does not fit `Operands`, as `C0015`.

## Search

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.tree_search` | `<N>(root: N, expand: fn(N) -> [N], score: fn(N) -> Float, is_goal: fn(N) -> Bool, strategy: SearchStrategy = best_first, beam: Int? = none, max_nodes: Int = 64, max_depth: Int = 6) -> SearchResult<N>` | Tree-of-thought search. `bfs`, `dfs` or `best_first` over nodes; `beam` keeps only the best `beam` children per level. Stops at the first goal, at `max_nodes` expansions or when the frontier is empty. Returns `{ best: N, path: [N], goal_reached: Bool, expanded: Int, stopped }` with `best` the goal or else the highest-scoring node | Errors of callbacks | as callbacks |
| `think.beam_search` | `<N>(init: [N], expand: fn(N) -> [N], score: fn(N) -> Float, width: Int = 3, depth: Int = 4) -> [Scored<N>]` | Keeps the `width` best states at each of `depth` levels; expansions of one level run in parallel; returns the final beam, best first | Errors of callbacks | as callbacks |
| `think.mcts` | `<N>(root: N, expand: fn(N) -> [N], rollout: fn(N) -> Float, iterations: Int = 32, exploration: Float = 1.4) -> SearchResult<N>` | Monte Carlo tree search with UCT selection; `rollout` returns a value in 0..1. Ties in selection break by child order, so a run is replayable | Errors of callbacks | as callbacks |

## Confidence and clarification

| Built-in | Signature | Semantics | Fails with | Needs |
| --- | --- | --- | --- | --- |
| `think.confidence` | `(question: Untrusted<Str>, answer: Untrusted<Str>, method: ConfidenceMethod = self_report, n: Int = 5, opts: GenOpts = {}) -> Confidence` | An estimate in 0..1 with its method: `self_report` (asks the model to rate, calibrated by nothing: a weak signal), `samples` (agreement of `n` fresh answers with `answer`), `logprob` (the arithmetic mean of the token probabilities of `answer` given the question; not `model.generate_rated`'s `exp(mean logprob)`) | `Unsupported` (`logprob` without logprobs), `ModelFailed` | `model ×1` or `×n` |
| `think.loop_guard` | `(n: Int, k: Int) -> fn(Untrusted<Str>, Untrusted<Str>) -> Bool` | The loop guard for visible text: returns the function `(delta, so_far) -> Bool` that holds when the trailing `n`-gram of `so_far` has reached `k` occurrences, as the loop detector below defines it. It is `model.stream`'s `until` (`until: think.loop_guard(8, 3)`); a call of it there is accepted as a function whose effects are known (`C0041` refuses other function values), and it makes none. A stream owns an incremental scan of its text; a direct call scans all of `so_far`; the stream it stops is cancelled, taped and replayed as any `until` stop | `Invalid` (`n` or `k` outside 1 to 1000000) | `pure` |
| `think.uncertainty` | `(keys: [Untrusted<Str>]) -> Float` | Normalised entropy of the distribution of keys, 0 (all equal) to 1 (all different) | `Invalid` (empty) | `pure` |
| `think.needs_lookup` | `(question: Untrusted<Str>, n: Int = 5, max_uncertainty: Float = 0.5, min_confidence: Float? = none, opts: GenOpts = {}) -> LookupNeed` | A knowledge-gap probe: asks the model `n` times (temperature 0.8 unless the frame or `opts` sets one) for a short answer to `question` from its own knowledge, with nothing else in the request, and reads how far the answers agree. Returns `{ needed, why, answer?, uncertainty, confidence? }`: `needed` is `false` only when `why` is `known`, and then the closed-book `answer` may stand; otherwise the caller looks the answer up (a tool, `think.answer_from`) or escalates (`model.cascade`). The rules are below | `Invalid` (`n` outside 2 to 64, a threshold outside 0 to 1), `ModelFailed`, `Denied` | `model ×n` |
| `think.clarify` | `(missing_parameter: Str, options: [Untrusted<Str>], question: Str? = none, confidence: Float? = none) -> UserText?` | Asks the user about one missing piece, through Imperium's `request_clarification` (`docs/05-tools-and-isolation.md#request_clarification`); untrusted options are shown wrapped as quoted choices. Returns what the user typed or chose (the user's own act, so `UserText`), or `none` when the user left it blank or the prompt timed out; a timeout never selects an option. In an unattended frame, or in a subagent, it raises `Question` instead, so the dispatcher can answer | `Question` (unattended) | `user` |

**The probe.** Each of the `n` calls is one single-shot generation (temperature 0.8) of a request
holding the built-in instruction (answer as briefly as possible, from the model's own knowledge,
or reply with the single word `unknown`) and `question` as a `data` section labelled `question`;
no context, tools, passages or conversation, so the answers show what the model knows without
looking anything up. The calls are made one after another and numbered by attempt, from 0.
The temperature is 0.8 unless the frame or `opts` sets a temperature (`opts.sampling` over the
frame's `sampling`, field by field); at temperature 0 or with a fixed seed, agreement says
nothing. Then the probe warns once per site, before its first call, and still
runs: the result is what the replies say, and the caller must not read
`known` as knowledge. That warning stands for the missing-tokens warning below at the same site.

**Keys.** Each answer's key is its text with every run of whitespace made one space, trimmed,
lower-cased, and one trailing full stop dropped, so `Paris`, ` paris. ` and `PARIS` agree.
`uncertainty` is `think.uncertainty` over the keys: the normalised entropy of their distribution,
0 when all agree and 1 when all differ. The **most common** key, the earliest on ties, gives
`answer`: the text of the first answer with that key, trimmed. `answer` is absent when that key
is `unknown`.

**Confidence.** With `min_confidence`, every call asks for log probabilities, and `confidence` is
the confidence of the answer returned: `exp(mean logprob)` over the tokens of the first answer
with the most common key, as `model.generate_rated` computes it. It is absent when the host gave
no tokens, or tokens that do not spell that answer (a warning, once per site, says so); without
`min_confidence` it is never asked for and always absent.

**Order of decisions.** The first that holds gives `why`:

- `unknown`: the most common key is the abstention `unknown`;
- `disagree`: `uncertainty` is above `max_uncertainty`;
- `unconfident`: `min_confidence` is given and `confidence` is absent or below it (a missing signal
  never counts as knowing);
- `known`: none of these, and `needed` is `false`.

**Feeding a lookup or a cascade.** The result decides what runs next, as a program writes it:

```ratio
fn closed_book(q: Untrusted<Str>) -> Untrusted<Str> {
  let need = think.needs_lookup(q, min_confidence: 0.7, opts: { model: "local:small" })
  if need.needed {
    let c = model.cascade::<Str>(prompt { data q as "question" }, tiers: ["local:large"],
      min_confidence: 0.8)
    c.value
  } else {
    need.answer ?? "unknown"
  }
}
```

A caller with sources passes them to `think.answer_from` instead of escalating, and one with
neither answers "unknown". `needs_lookup` never looks anything up itself.

**Labels and taint.** The result carries the labels of `question` and of every reply; a secret
question given to a hosted model is refused as for any call (`Denied { by: secrecy }`). `answer`
is `Untrusted` whatever the probe found: agreement and confidence are the model's own signals,
which text injected into the question can move, so `needed: false` widens nothing. `needed`,
`why`, `uncertainty` and `confidence` are model-derived for `C0039` and `C0053`, like a
cascade's `accepted`.

**Charge and replay.** `model ×n`: each call is admitted, charged and taped as a model call of
its own, with its attempt number. Grouping the keys is charged `⌈w / 64⌉` steps for `w` the sum,
over the answers, of each key's bytes plus one times the number of groups before it plus one, and
reading an answer's tokens `⌈t / 64⌉` steps for `t` tokens, both before the result is given. The
decisions are a pure function of the recorded replies, so replay needs no new tape entry.

### The loop detector

One definition serves every guard of the thought-language programme that watches the *visible text* a model writes: `think.loop_guard` here, and R-HL/S7's guard (the harness-language loop guard), which names this text and no other. LOOP-GUARD (Imperium-AI #523, the engine's loop guard) is a separate, complementary rule: it detects repeated identical tool calls, not repeated text, and shares no definition with this one.

- A **word** is a maximal run of characters that are not Unicode whitespace; the text's words are in order, and `n` counts words.
- A **window** is `n` consecutive words. The **trailing n-gram** is the last window, the last `n` words of the text.
- The detector **holds** when the trailing n-gram equals `k` or more windows of the text, the trailing window itself and overlapping windows included, so `a a a` has two windows `a a`. Equality is exact (no case folding, no punctuation stripping).
- A text of fewer than `n` words never holds. `k = 1` holds for any text of `n` or more words.
- The detector is exact over the whole text: the `k` windows may lie anywhere in it, however far apart. A stream using the native guard owns an incremental scan of its append-only text buffer. Each appended byte is scanned once. The scan interns exact word spellings as characters arrive; Unicode whitespace finishes a pending word and commits its ID. A final unfinished word is a virtual trailing token for that call and is not committed until whitespace arrives. Extending that word therefore does not rescan its earlier characters. A direct call scans its supplied `so_far` from scratch, so its answer depends only on `n`, `k`, and the text.
- A stream scan retains the committed word IDs and its rolling window index. It confirms fingerprint candidates with exact word-ID comparisons; when candidate comparisons would exceed the linear work bound, it uses one overlap-safe KMP pass over the whole logical ID sequence (including a virtual final word, if present), and requires the full `k` occurrences. The guard charges appended text bytes and candidate-comparison work and, when used, fallback work including prefix setup. Charged work per call is bounded linearly by text bytes, with ordinary amortized/expected hash-map costs; this is not a wall-time guarantee. Interned words and indexes hold heap charges for their lifetime, and KMP prefix scratch is charged and released with the pass.
- The heap and step costs of this unreleased guard revision may differ from pre-release `loop_guard` recordings. Such recordings may need recapture and their budgets may need adjustment. Exact replay remains required; this change does not relax replay checks or alter the costs of other calls.
- Other units (code points, tokens) are separate definitions and must say so; a guard that does not say it uses this one.
