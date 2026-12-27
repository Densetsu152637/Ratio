# The Ratio specification

Version: draft 0.56 (2026-12-27). Status: design; stages 1 to 10, 11a, 11b and 12 of the
implementation (the token reader, the parser, modules and names, the type checker, schemas and
taint, the IR and core interpreter, the `text` and `re` built-ins with the offload pool, the
`json`, `list` and `map` built-ins, the `math`, `hash`, `diff`, `template`, `vec`, `path`, `url` and `codec` built-ins, frames, the host, the tape and the scheduler, `control`, `rand`, `time` and `state`, and prompt rendering with `model` and `think`) and stage C (the checker's signatures for every built-in
and `ratio check`) are built in this repository, as are stage L (`ratio lint`), slices T and E
(`ratio test` and `ratio eval`), stage 23 (the built-in packages) and Ratio's part of stage 21
(authored harnesses). This draft lists 537 built-ins.

**Changes in draft 0.56.** Host API version 13 adds three things. The scoped context: `context.scope_open`, `context.scope_close`, `context.recall`, `context.cull_candidates` and `context.cull` (chapter 06, `context`), offered by a host through `Host::offers_scoped_context`; recalled text is `Untrusted<Str>`, and on any other host each raises `Unsupported` without asking the host. `Value::host_image`, the image a host answers `tools.browser_screenshot` with, within the image limits; a tape keeps its bytes. And `meta.harness` loads of the packages a host declares when it prepares a turn (`prepare_with_host_packages`, chapter 06, `meta`), whose results stay untrusted under the trust rules of imports. Every closure hash changes, because the built-in table and the prelude changed, for every program; IR hashes do not. `TAPE_VERSION` 10 and `IR_VERSION` 2 are unchanged.

**Changes in draft 0.55.** The loop watch (chapter 05): `model.generate_watched`, `C0071` and
host API version 12. Loops without a step cap, unfinished tasks and section policies
(R-HL/S7). Two further checker codes (`C0069`, `C0070`), two lint rules (`W0109`, `W0110`), one
grammar clause from the latter; two test built-ins (below). Reserved words name fields (chapter 02); the
testing host's scripting built-ins are test code only (`C0072`), `AgentCall.brief` is
`Untrusted<Str>`, and a typed agent stopped at its step limit raises `Timeout` (chapter 06).

- **Reason free, constrain late** (chapter 05). The structured `think` built-ins take
  `lower: single | two_call` and `tokens`; the default is `single`. A `think.steps` whose answer
  holds a `Quote` lowers as `two_call`.
- **Scripted typed subagents** (chapter 06, `eval`). `eval.script_agent` answers
  `agents.spawn_as`, `join_as` and `delegate_as` in `test` blocks, and `eval.agent_calls`
  returns what each call asked. `HOST_API_VERSION` and `TAPE_VERSION` do not change: both are
  ordinary operations only the testing host answers.
- **Unfinished tasks** (chapter 06, `agents`). `TaskReport` and `Report` gain `unfinished?`: the
  subagent stopped at a step cap or its loop guard with work left, and its dispatcher resumes the
  same task. `std:default`'s `@task` entry sets it. `ratio lint` reports the same brief spawned
  again (`W0109`).
- **No step cap** (chapter 06, `model`). `model.loop`'s `max_steps` is `Int? = 50`, and `none` is no
  cap, allowed only with a `guard` or a frame budget (`C0069`). `guard: { repeats, period }` stops
  a loop that repeats itself (`LoopStop.looping`) and never counts progress as a loop.
- **Section policies** (chapter 04). `context { manifest; memories <= 2k; …; turn }` after an
  entry's configuration says which blocks its message is assembled from, in which order, and the
  memory cap; the order and the cap take evolvable `tune` constants. `TaskInput` gains `keys?`.
  `W0110` warns of an entry that never appends its turn.
- Chapter 10: `HOST_API_VERSION` 11 (`Host::offers_context_policy`, the `policy` argument,
  `Settings::sections`). `TAPE_VERSION` stays 10 and `IR_VERSION` 2.
- **Compatibility.** Host API version 9 is the last released one. A host written for it, or for the
  unreleased version 10, updates its version assertion and refuses
  policies until it opts in. A `match` on `LoopStop` with no `_` arm needs one for `looping`. The
  prelude grew, so closure and program hashes change, as does the hash of a package that uses one
  of the grown types (`TaskInput`, `Report`, `HarnessConfig`), calls `model.loop` or imports
  `std:default`.

**Changes in draft 0.54.** Host API version 9 adds ordered image attachments (chapter 05),
opt-in typed agent reports (chapters 06 and 10), and private commitment-refinement host
operations (R-HL/S9). The tape format stays at version 10 and the IR at version 2.
A host defaults to denying refinement, routes
the private operations through a dedicated method rather than generic `operate`, and may expose
read-only snapshot and commit-verification hooks. A trusted implementation binds evidence to its
host-owned turn, frame and exact effect, checks exact targets and performs an atomic journalled
compare-and-set. This is an API and runtime contract; it records no model experiment or training.

**Changes in draft 0.53.** The `commitments` primitive (R-HL/S8): shared findings, decisions and
questions on keys the interpreter derives. `HOST_API_VERSION` 8; four new built-ins;
no new checker code (`C0058` covers a stated key target); `TAPE_VERSION` stays 10 and the IR
version 2.

- Chapter 06, new page `commitments`: `read`, `propose`, `cas` and `supersede`; the shared types
  `KeyTarget`, `CommitmentView`, `CommitmentKind`, `CommitmentStatus` and `Commitment`; key
  normalisation; one owner per decision key (C2), compare and set (C3), append-only; every write
  tainted `untrusted`. The README's module table, the `commitments.write` permission, and the
  `commitments` fields of `Sees` and `HarnessConfig`.
- Chapter 04: the `sees` item `commitments` (a `CommitmentView`), the configuration field
  `commitments` (the write capability), and their row in the attenuation table.
- Chapter 03 and chapter 10: `C0058` also refuses a commitment key target a model or another
  agent stated, through `trust` and through a parameter that reaches one. Host API 8: the
  `commitments` operation family and the frame's commitment authority.
- **Compatibility.** Additive: `commitments` is a new standard module name (a local of that name
  still shadows it) and no program's meaning changes. A package's own hash is unchanged, but the
  prelude grew, so closure and program hashes (and with them suite scorer hashes) change, as for
  any standard-library addition; a `Sees` record holds one more optional field (24 bytes more
  heap where a program builds one).

**Also in draft 0.53.** A loop guard for visible text (R-RT/LOOPV): `think.loop_guard(n, k)`, a
pure built-in whose result is a function for `model.stream`'s `until`. The loop guard adds no grammar, host, tape or IR change.

- Chapter 06, *think*, *The loop detector*: the one definition of a text loop (words, windows, the
  trailing n-gram holding `k` times anywhere in the text), evaluated incrementally against the stream's own text buffer, with charges for scanned bytes
  and exact window checks; LOOP-GUARD (Imperium-AI #523) is a separate
  tool-call rule.
- **Compatibility.** Additive: `think.loop_guard` is a new name; no existing program changes.

**Changes in draft 0.52.** The Lite dialect (R-HL/S10A): `meta { dialect: lite }` admits 40
built-ins and refuses every other with the new checker code `C0065`; `ratio doc --dialect lite`
prints a reference of at most 2,000 tokens generated from the checker's tables. No grammar change
(the header was a free record), no new built-in or type, no tape or host change. The lowered
`Module` gains `lite: bool` (outside the canonical form: no IR or closure hash changes), which
the engine reads to cut every Lite frame's tools to the read tools.

- Chapter 02, *Dialects*: the field, the table, what is left out by family, the scope (the file's
  own header, the names the author writes), and the strict-subset rule (the same file without
  the field has the same IR and closure hashes and runs the same, except that a Lite frame's
  tools are cut to the read tools; Lite only removes capability).
- Chapter 10: `C0065`, and the `conformance/dialect/` corpus.
- **Compatibility.** Additive: no existing program changes unless it has a `dialect` header field.

**Also in draft 0.52.** The static effect class `model` (R-RT/EFFECT, thought-language T1):
an `effects: model` clause on a `fn` or a harness, checked statically. New checker code `C0066`;
`effects` is contextual in a declaration head; no IR, tape, host or built-in change.

- Chapter 02: `effects_clause` (`effects: IDENT`) after the return type of `fn_decl`,
  `harness_decl` and `tool_decl`.
- Chapter 03, *Effect classes*: the allow-list (the model calls of `model` and `think`, except
  `think.clarify`, `think.formalise` and `model.loop`; the `control` reads `retry`, `cancelled`,
  `budget_left` and `spent`; pure computation), reach through closures, helpers and harnesses,
  no callable parameters and no harness values, the exposed class, and R-T5: a thought's output is
  model-derived for `C0039` and `C0053` and every obligation applies to it unchanged. The sentence
  "there is no effect annotation" is replaced.
- Chapter 10: `C0066`.
- **Compatibility.** Additive: `effects` stays a name everywhere but before a `:` in a declaration
  head, and no existing program, IR hash or tape changes.

**Changes in draft 0.51.** Obligations and invariants (R-HL/R6): an obligation check, not a
verification. New checker codes `C0061` to `C0064` (`C0063` a warning, lint `obligation_guard`);
the contextual keyword `obligation`; the attributes `@invariant` and `@exempt(check)`; the `meta`
field `canary`; the IR gains the additive `guarantee` line (no `IR_VERSION` bump, no existing hash
changes); no host, tape or built-in change.

- Chapter 02: `obligation_decl` (`obligation before(k | …) requires check(args)` and
  `obligation dominates(effects: [k, …]) requires check(args)`), `obligation` contextual at an
  item's head.
- Chapter 07, *Obligations and invariants*: effect kinds, sites, dominance on the structured tree
  (a condition gate or an early exit), pinned arguments, no handler, the regions and hashes of
  obligations and invariants, set inclusion with opt-outs a patch cannot add, the obligation-guard
  lint, the canary, and the three-valued verdict (discharged, assumed, uncovered).
- Chapter 10: `C0061` to `C0064`; `obligation_guard` among the checker lints `ratio lint`
  configures.
- **Compatibility.** Additive: `obligation` stays a name everywhere but an item's head, and no
  existing program, IR hash or tape changes.

**Changes in draft 0.50.** Ratio tools (R-HL/S1): harnesses a model calls as tools, written in
Ratio. `HOST_API_VERSION` 7; new checker code `C0060`; the contextual keyword `tool`; the IR gains
the additive kind `tool` (no `IR_VERSION` bump, no existing hash changes); `TAPE_VERSION` stays 10.

- Chapter 02: `tool_decl` (`tool name(…) -> R …`, `tool` contextual at an item's head); rule 10:
  a bare `tool` item where a `ToolSet` or `ToolName` is expected names that Ratio tool by its
  qualified name `ratio__<package>__<tool>`.
- Chapter 06, `tools`, *Ratio tools*: the declaration rules (`pub`, not an entry,
  `run_harness`'s parameter rules, a result with a JSON form and no secret, a name of at
  most 64 bytes unique in the program); offering by `model.chat`'s `tools` (the engine's name
  wins a collision); routing by `tools.dispatch` and `tools.dispatch_all` (and `model.loop`) to a
  child frame attenuated like any harness call, arguments decoded deep-`Untrusted`, the result a
  data-framed tool result; recursion bounded by the depth limit; taped and replayed.
- Chapter 07, *Harnesses reached by models*: tools as a third route under the same rules.
- Chapter 10: `HOST_API_VERSION` 7 (`ChatRequest::ratio_tools`, `Host::offers_ratio_tools`,
  `StartError::RatioTools`, a dispatch's `answered`), `C0060`, the IR kind `tool`.
- **Compatibility.** A breaking change for hosts (a struct gains a field, the version moves); a
  host that does not offer Ratio tools keeps its behaviour, and only programs that declare a
  tool are refused on it. No existing package, IR hash or tape changes.

**Changes in draft 0.49.** A hard thinking cap on the host trait (R-TC): `HOST_API_VERSION` 6. No grammar change,
no new checker code, no new built-in or shared type; `TAPE_VERSION` stays 10 (draft 0.48) and the IR version 2.

- Chapter 05, *Reasoning effort and budgets*: `thinking.budget_tokens` is a hard cap the host enforces, not a
  hint a backend may ignore. The interpreter resolves it (`opts.thinking`, then the frame's `thinking`) and a
  backend that cannot enforce it gets a once-per-site `log.warn` and the call as before; the alternative for a
  program that must bound reasoning there is `think.steps(visible: false)` with a step limit.
- Chapter 10, *The `Host` trait*: `ModelRequest::thinking_cap` and `ChatRequest::thinking_cap`
  (`Option<u64>`) carry the cap; `Card::thinking_cap` says the backend can enforce it. The cap is not part of the
  request's tape digest (a cap on the call's `opts` is digested with them already, a frame's `thinking`
  never was), so every existing tape replays.
- **Compatibility.** `HOST_API_VERSION` 6 is a breaking change for hosts (the structs gain a field); a host
  that does not enforce caps sets `Card::thinking_cap` false and keeps its behaviour, plus the warning.

**Changes in draft 0.48.** `model.loop` is evaluated, and a host can build enum values
(R-LOOP); tape version 10 (stage 27, resume by replay, slice S1) settles the format resume needs,
before 1.0 freezes `TAPE_VERSION`. No grammar change, no new checker code, no new built-in or
shared type; `HOST_API_VERSION` stays 5 and the IR version 2, and no package hash changes.
`TAPE_VERSION` is 10: enum values in host answers (R-LOOP) and the lines resume by replay needs
(R-27), the two landing in it together.

- Chapter 06, `model.loop`: evaluated over the existing seams. Each step is a `model.chat` and,
  for a reply with tool calls, a `tools.dispatch_all` of them, both made at the loop's call site
  as the written-out calls would be (admitted, charged, permission-checked, guarded and taped as
  those calls), so a host implements nothing new for it beyond answering `context.pending`. The order within a step is stated: a
  reply without calls ends the loop (`done`); otherwise its calls are dispatched, then `until`
  is asked, then `max_steps` is checked. `max_steps` below 1 is `Invalid`; it has no upper bound.
  As the native loop's body and `std:default`'s `run` (chapter 08), a reply without calls is
  followed by `context.pending(conv)`, and a steering message there keeps the loop going for
  another step (the next `model.chat` takes it at its safe point; at `max_steps` the loop stops
  there). The result carries the labels of every reply, tool result, `context.pending` answer
  and `until` answer.
- Chapter 10, *The public API*: `Prepared::enum_value(enum, variant, payload)` builds a value of
  a prelude enum, so a host answers the enum fields of `session.info`, `session.plan` and
  `context.pending` (and builds `TaskInput.access`) as enum values rather than text. As in a
  record literal, a payload may leave out only the variant's optional fields.
- Chapter 10, *Versions*: `TAPE_VERSION` 10 writes an enum value in a host answer by its enum's
  and its variant's names (`["e","PendingKind","steering"]`, the payload record after them), and
  replay rebuilds it in the replaying program; versions 8 and 9 still read. An answer a
  recording cannot write fails the turn instead of leaving its entry out.
- Library: every prelude enum is lowered into every program (the canonical form names only the
  enums a package refers to, so no IR hash changes); `LoopStop` joins the enums the interpreter
  builds values of.
- Chapter 06, *Compaction and pinning*: `context.safe_point` and `context.compact` are declared
  as plain engine operations in the checker's table, like every other `context.*` built-in that
  is not itself a rendered model request. They had been declared with the `model` effect kind,
  which routes a call to the model path, where no request is rendered for them, so a run that
  called either failed `Unsupported` (the guard had no rule) and never reached the host. They
  now reach the host as operations. Both stay `secrecy_sink`s, and both keep stated results (an
  explicit row in the stated-value analysis: `SafePoint.steered` is another agent's text, so,
  as before, it cannot be an input of a formal evaluation, `C0058`). `compact` is admitted for
  and charged one model call against the frame's budgets, the floor of its `model ×1..6`
  row; the compactor's further calls and its tokens are the host's and are not reported to the
  evaluator (since host API version 10 they are reported and charged, chapter 10). Neither counts as a `model` effect in a harness's effect summary any more; the
  guarded-effect lint is unchanged (`model` is not a guarded kind).
- Compatibility: every closure hash changes, because it names the digest of the built-in table
  and the two declarations changed it, whether or not a package calls either built-in; every
  saved `scorer_hash` (evaluation reports, baselines, the conformance suites') is regenerated.
  No `IR_VERSION` or `HOST_API_VERSION` change.
- **Readings chosen where the specification was silent:** `until` is not asked after a reply
  without tool calls (`done` wins); the last step's calls are dispatched before a `max_steps`
  stop, so the conversation never ends with unanswered calls; `max_steps` has no upper bound
  (budgets end a long loop).
- **Deviations, for root's acceptance:** `max_steps` below 1 is `Invalid`, where `std:default`'s
  `run` and the native loop stop at once with no model call: a `LoopResult`'s `last` needs a
  reply. A harness that passes `session.info().max_steps` straight through (Aedile) raises
  `Invalid` when `agents.max_steps` is 0.
- **Compatibility.** Additive for hosts, which must answer `context.pending` (an empty list when
  nothing is pending) for a loop that reaches a reply without calls. A version 9 reader refuses a
  version 10 tape. A program that called `model.loop` and caught its `Unsupported` now runs the
  loop, so a tape recorded of it by an earlier release diverges on replay. Imperium (pinned at
  ratio-lang 0.7.0) needs a pin bump to 0.8.0 for `model.loop`.
- Chapter 01, *The turn sequence*: the write-ahead `issue` event before every input-bearing call
  that has no admission (operations, `session.ask` included; approvals and `declassify`; a
  program's count), the `timer` and `sleep` events, and the lines a resumed turn writes
  (`resume`, `interrupted`, `honoured`, the `ended` outcome `interrupted`); the write-ahead rule,
  the definition of an open call, and the load rules of the new events; a part-way refusal needs
  no entry. *Tape storage*: version 10; versions 8 and 9 still read; only version 10 resumes.
- Chapter 10, *Versions*: `TAPE_VERSION` 10 and `RESUMES_TAPE_VERSIONS`; stage 27's row names its
  six slices and the S1 → 1.0 edge.

**Changes in draft 0.47** (kept for reference). A model's tool calls cross the host boundary (R-HOST5): `HOST_API_VERSION`
5 and `TAPE_VERSION` 9. No grammar change, no new checker code, no new built-in or shared type;
the IR version stays 2 and no package hash changes.

- Chapter 10, *The `Host` trait*: `ModelResponse` gains `tool_calls` (each a `ToolCall`: id,
  name and arguments as labelled JSON text, in the model's order) and `Finish` gains `ToolCalls`;
  `ChatRequest` gains `tools`, the set a `model.chat` offers (its `tools` argument met with the
  frame's tool set; `None` when it passes none; the empty set for `model.chat_as`); a host answers
  `tools.dispatch`, `tools.dispatch_all` and `tools.refuse` with typed `ToolResult`s (`call_id`,
  `name`, a `CallOutcome` of `ok`, `failed`, `denied { by }`, `blocked { hook }` or
  `refused { reason }`, and the text with its labels), which the interpreter pairs with the calls
  by id and gives to the program in the calls' order. A result whose id no call has, two results
  for one call and a call left without one are refused (`Invalid`); a reply whose tool calls
  break the reply rules (an empty or repeated id, arguments that are not JSON, more than 1,024
  calls) fails the call (`ModelFailed`), and so does a reply with tool calls to a request that
  offers no tools (`model.chat_as`, a `model.chat` offering `[]`, every single-request built-in).
  *Versions*: `TAPE_VERSION` 9 records the calls on a `model.chat` entry and a typed tool answer
  as the host gave it; a version 8 tape still reads and replays.
- Chapter 06, `model.chat`: the reply's `tool_calls` are the model's, in its order, labelled as
  the reply is; `tools.dispatch`, `tools.dispatch_all` and `tools.refuse`: results pair with
  calls by id.
- Chapter 10, *The public API*: `Prepared::find_root` and `Prepared::root_package` select the
  loaded package's own entry when a package it imports has one of the same path and name
  (`Prepared::find` leaves which it finds unspecified).
- Library: `Outcome` joins the enums the interpreter builds values of; `ScriptedHost` scripts
  tool calls (`Scripted::with_tool_calls`). The testing host (`eval.script_model`) still refuses
  a scripted reply's `tool_calls` (draft 0.32's deviation, now the testing host's alone).
- **Compatibility.** `HOST_API_VERSION` 5 is a breaking change for hosts: `ModelResponse`,
  `ChatRequest` and `Scripted` gain fields and `Finish` a variant. A version 8 tape replays
  unchanged; a version 9 tape is refused by a version 8 reader. (The number is the next free at
  the time of writing; it is assigned at merge.)

**Changes in draft 0.46** (kept for reference). A knowledge-gap probe, `think.needs_lookup` (slice NL, a follow-up to
slice R). No grammar change, no new checker code; one built-in and two shared types (`LookupNeed`,
`LookupWhy`) are added, 518 built-ins in all (chapter 06 README). `TAPE_VERSION` stays 8, the
`Host` trait version 4 and the IR version 2. (The number is the next free at the time of
writing; it is assigned at merge.)

- Chapter 06, `think`, *Confidence and clarification*: the `needs_lookup` row and its rules: `n`
  closed-book answers (from 2 to 64, the question as data and nothing else), at temperature 0.8
  unless the frame or `opts` sets a temperature (at temperature 0 or with a fixed seed,
  agreement says nothing, and the probe warns once per site),
  keys normalised by whitespace, case and one trailing full stop, `uncertainty` as
  `think.uncertainty` over them, the most common answer (the earliest on ties), its optional
  `exp(mean logprob)` confidence under `min_confidence`, the order of decisions (`unknown`,
  `disagree`, `unconfident`, `known`), how the result feeds a lookup or `model.cascade`, labels,
  taint and charges. The README gains the types and the counts (`think` 33).
- Chapter 05: the *Uncertainty* technique names the probe.
- Library: the built-in's instruction joins the interpreter's prompt texts (a package that does
  not use it keeps its IR hash); `LookupWhy` joins the enums the interpreter builds values of; a
  text request that asks for log probabilities keeps the reply's tokens for its job, with no
  error when the host gives none.
- **Compatibility.** No tape, host or IR change: the probe's calls are ordinary model calls, and
  its decisions a pure function of the recorded replies. A type a program declares itself named
  `LookupNeed` or `LookupWhy` is that program's own type in its module.

**Changes in draft 0.45** (kept for reference). Stage L, `ratio lint` (the engine and its first rules). No grammar change, no
new built-in, no new type and no new checker code; a new diagnostic series, `W`, which only
`ratio lint` emits. `TAPE_VERSION` stays 8, the `Host` trait version 4 and the IR version 2. (The number is
the next free at the time of writing; it is assigned at merge.)

- Chapter 10: stage L's text (the `W` codes and lint names, levels, `@allow` suppression,
  `ratio-lint.json`, `--fix` and its hash rule, the command line and exit status, `conformance/lint/`).
- Chapter 02: the naming sentence now says `ratio lint` warns on other spellings (`W0001`); the
  checker never did.
- **Readings in this draft.** At draft 0.45, `W0201` (the rule about a model-stated value gating
  an acceptance decision) was planned and not yet registered. It is now registered in chapter 10's
  lint table; the historical status of this draft is retained here.
- Stage L's second part is listed at the end of chapter 10's *Lint rules*: `W0006`'s fix, the
  `suggested` fixes, `W0901` for unused configuration entries and `--deny model_guard` over an
  `@allow(model_guard)` site.

**Changes in draft 0.44** (kept for reference). Section sugar (slice S): the `priority n` clause and the `examples` section. One grammar change, no new
built-in (517 in all), one parse code (`P0014`) and one checker code (`C0059`), both provisional
numbers.
`TAPE_VERSION` stays 8, the `Host` trait version 4 and the IR version 2. The Core IR gains one
section kind, `include-inline`, which only a program using the clause lowers to: only a package
that uses the clause gets a new hash, every other package keeps its IR hash, closure hash and
test seeds, and no pin needs re-selecting (chapter 10, "Versions").

- Chapter 02: `examples` joins the section words, `priority` is a keyword only after a complete
  section (rule 16), and the grammar gains both. A second clause on a section, or one after a
  prompt `if` or `for`, is `P0014`.
- Chapter 05: *Fitting a prompt* gains the `priority` clause (the section renders as written in
  place: the splice adds no included mark and removes none), and *Dynamic examples* the `examples`
  section (the checker picks `model.examples` or `model.examples_framed` by the pool's type).
- Chapter 10: `P0014`, `C0059` (which counts a negated literal such as `-1` as a literal), the
  `C0052` row names `model.prioritize_inline` (no built-in: naming the unmarked include the
  clause lowers to is refused), and "Versions" says why an additive IR kind such as
  `include-inline` does not bump `IR_VERSION`.

**Changes in draft 0.43** (kept for reference). Formal objects, part three: the checker's *stated* analysis and
`C0058` (slice F). No grammar change, no new built-in or type; one checker code. `TAPE_VERSION`
stays 7, the `Host` trait version 4 and the IR version 2.

- Chapter 03, a new section *Stated values*: which values a model or another agent stated
  (their sources, flow, the haystack a `Quote` carries, when a `Computed` is chosen by a stated
  condition and when a `Formalised` tag is no choice, callbacks, functions and their reach, the
  parameters no call can be seen for, and `state`), and that it is provenance, not trust.
- Chapter 10: `C0058`, a stated value as an input of a formal evaluation, an argument for a
  parameter that reaches one, or such a function named as a value.
- Library: the checker's tables gain `stated`, the analysis per expression, for lints to read.
- **Compatibility.** A package that calls neither `formal.eval` nor `think.formalise` checks as
  before; the guarded-effect lint's warnings are unchanged.

**Changes in draft 0.42** (kept for reference). Formal objects, second part: the `expr` evaluator and `formal.eval`
(slice F). No grammar change, no new built-in, no new type and no new checker code; the
`formal.eval` row now runs. `TAPE_VERSION` stays 7, the `Host` trait version 4 and the IR
version 2. (The number is the next free at the time of writing; it is assigned at merge.)

- Chapter 06, `data`, `formal`: the `expr` kind is evaluated locally by exact arithmetic over
  `i128` rationals, the same on every platform (the grammar, the functions, the operand
  preparation and its bounds, the `Quote` number grammar, the conversion to `Int`, `Float` and
  `Bool`, the literal policy a model's object will be held to, the bounds, the codes and the step
  charges). `regex`, `constraint` and `via` still raise `Unsupported`.
- Effects: `formal.eval` over the local evaluator is `@pure` and no longer a secrecy sink; the
  solver route is a tool call and the sink. Every closure hash changes (the table's attribute
  digest does), so a scorer hash saved in an earlier report no longer matches.
- Library: `Evaluator` joins the enums the interpreter builds values of; a package that does not
  name it keeps its canonical IR. A `Computed` made by `expr` keeps, beside its fields, the exact
  rational it was converted from; it is not a field and `json.encode` and `text.show` do not
  write it.
- **Readings in this draft.** A result beyond the binary64 range is `result_type`, though no
  `i128` rational reaches it. A numerator of exactly `-2^127` is outside the exact range (the
  magnitude bound is `i128::MAX`).

**Changes in draft 0.41** (kept for reference). Formal objects: the opaque type `Computed<T>` and the checker's
signatures for `think.formalise` and `formal.eval` (slice F, first part). No grammar change; two
built-ins, the built-in type `Computed<T>`, the bound `Operands`, the submodule `formal` of
`data`, eleven shared types and enums (`FormalKind`, `Literals`, `Solver`, `FormalOpts`,
`FormalCode`, `FormalError`, `FormalWhy`, `Formalised`, `Sat`, `Span`, `Evaluator`) and the
checker code `C0057` are added, 517 built-ins in all. `TAPE_VERSION` stays 7, the `Host` trait
version 4 and the IR version 2.

- Chapter 03, a new section *Computed*: the opaque type only an evaluator makes (its own type
  digest `computed(T)`, read-only fields `value`, `kind`, `object`, `by` and `used`, no literal,
  spread, conversion or decoder), why it is a type and not a run-time label, its taint, and that
  it has no keyed digest because nothing reads one back.
- Chapter 06: the `think.formalise` row (*Formal objects*), a new `formal` submodule of `data`
  with the `formal.eval` row, the bound `Operands`, and the shared types in the README, with the
  counts (`think` 32, `data` 240 in 18 submodules).
- Chapter 10: `C0057`, and the `C0015` row's wording gains a built-in's per-kind result types and
  the operand record's bound (an erratum to that row).
- Library: the type is added without an `IR_VERSION` change, as `Quote` and `Verified` were (a
  package that does not name it keeps its canonical IR). Every closure hash changes (it names
  the digest of the built-in table, which gained two entries), so a scorer hash saved in an
  earlier report no longer matches. The prelude gains the shared types, declared last so that no
  earlier enum's index moves.
- **Readings in this draft.** `think.formalise` and `formal.eval` check and type, and raise
  `Unsupported` when run: the evaluators and the repair loop arrive with the later changes of
  the slice, and their rules are written with them. A `Computed` is written by the tape's
  encoding under a tag of its own, so a request holding one digests its fields, and is never
  restored from a tape, a store or JSON. `Literals` has the variants `small`, `listed` and
  `none`.
- **Compatibility.** Additive. No `TAPE_VERSION`, `IR_VERSION` or `HOST_API_VERSION` change. A
  user declaration named like one of the new shared types shadows it in its own module, as for
  every other shared type.

**Changes in draft 0.40** (kept for reference). Dynamic few-shot examples (slice X). No grammar change; four
built-ins (`model.verify_example`, `model.example_pool`, `model.examples`,
`model.examples_framed`), the opaque type `Verified`, four shared types (`Example`,
`ExamplePool`, `ExampleSelect`, `ExampleOrder`), the checker code `C0056` and the `select` event
are added, 515 built-ins in all. `TAPE_VERSION` is 7; the `Host` trait stays version 4
(`Host::embed` is used as it is) and the IR version 2.

- Chapter 03, a new section *Verified*: the opaque proof type. Chapter 05, a new section
  *Dynamic examples*: pools are verified (an example enters a pool only with the `Verified` that
  `model.verify_example` binds to it after its checks passed, at least one, and a clean example
  with a proof is allowed), the selection rule (cosine, ties by pool index, the optional
  diversity step and its pick order, `tagged`), ranked and pool order, trusted pools through
  `example` sections and untrusted pools as framed data, the labels of every example examined,
  the charge and the `select` event.
- Chapter 06, `model`: the four rows and the shared types; the README gains the types and counts.
- Chapters 01, 07 (T13, T18b) and 10: the `select` event, `TAPE_VERSION` 7 and `C0056`.
- Library: the framed form's fixed line joins the interpreter's prompt texts (a package that does
  not use `model.examples_framed` keeps its IR hash); the section kinds are unchanged.
- **Readings in this draft.** The pool is verified again where it is selected from, because a
  pool is a plain record a program can write by hand; the proof binds a digest of `input`,
  `output` and `tags`. The `select` event's `chosen` is in the order rendered, and its pool
  digest is keyed in a headless tape over a labelled pool. A pool of no example is `Invalid`; the
  query is embedded with the pool's own model, so a query whose vector has another size than
  the pool's is `Invalid`. Generic functions are tracked for `C0056` as they are for
  `C0054` (a generic function reaching `cached`, `memo` or `once` is refused at an instantiation
  that holds a `Verified`). A `Verified`'s digest is keyed with a per-process secret the engine
  makes and never writes out, so a restored or hand-made `{ digest }` does not authenticate; a
  replay in another process re-runs `model.verify_example` and mints its own proof, which
  keeps replay exact because no tape names a `Verified`.
- **Compatibility.** `TAPE_VERSION` 7: a version 6 tape is refused by its version. No
  `IR_VERSION` or `HOST_API_VERSION` change. Every closure hash changes (it names the digest of
  the built-in table, which gained four entries), so a scorer hash saved in an earlier report no
  longer matches. The prelude gains the four types.

**Changes in draft 0.39** (kept for reference). Answering from passages (slice G2). No grammar change; one built-in,
`think.answer_from`, and three shared types (`Passage`, `PassageAnswer`, `InsufficientWhy`) are
added, 507 built-ins in all (chapter 06 README). No `HOST_API_VERSION`, `TAPE_VERSION` or
`IR_VERSION` changed: the `Host` trait stays version 4, the tape format version 6 and the IR
version 2.

- Chapter 06, `think`: a new section *Answering from evidence* with the `answer_from` row: the
  fixed reply schema, the order of decisions (no passages, the model's own abstention, the
  excerpt check with at most one repair, the cap, the optional `think.verify` pass), `cites`
  derived from verified excerpts and never claimed, the fitting priorities (question 9, passages
  8 down to 2) with stable passage numbers and `shown`, the bounds (64 passages, 4 MiB of
  evidence), labels and charging. The README gains the shared types and the counts (`think` 31).
- Chapter 07: passages are data; a passage's `id` and `source` are never rendered, sent to a host
  or put in a digest.
- Library: the built-in's instruction and repair texts join the interpreter's prompt texts (a
  package that does not use `think.answer_from` keeps its IR hash); `Passage.id` and `.source`
  are left out of a request's options, so no request digest of an existing call changes.
- **Readings in this draft.** A question that was cut, not only dropped, is `Invalid`. The fit
  counts with the frame's model, as a bare `model.fit` call does. `opts.quote.ground` is `Invalid`
  here (the evidence is the passages shown); `exact`, `min_chars`, `max_chars` and `repair` apply.
  A returned quote's `source` and `found` index the passages shown, not `passages` (they are the
  same when nothing was cut); `cites` index `passages`. A type a program declares itself named
  `Passage`, `PassageAnswer` or `InsufficientWhy` is that program's own type in its module.

**Changes in draft 0.38** (kept for reference). Quote-checked extraction (slice G1). No grammar change; one type, one
built-in, one option, one report and two checker codes are added, 506 built-ins in all (chapter 06
README); the `Host` trait stays version 4, the tape format version 6 and the IR version 2.

- Chapter 03, a new section *Quote: a verified excerpt*, and the rows it touches: `Quote` is an
  opaque built-in type (its own type digest `quote`, read-only fields, no literal, spread or
  conversion, never the type of a record with its fields) that is a string in a schema
  (`minLength` 1 and a fixed description sentence) and, as a value, the source's own text with the
  place it was found; `Untrusted<Quote>` is `Quote`; its numbers are model-derived for `C0039` and
  `C0053`; the schema key order gains `minLength` between `maxItems` and `minimum`; a `SchemaMismatch`
  violation may be a quote not found.
- Chapter 05, a new section *Quoted fields* (under *Structured generation*): which sections are
  evidence (`GenOpts.quote.ground`, required beside two or more text `data` sections), the match
  rule (white space, blank-rendering and other ignorable code points, quote and dash folds; case
  kept; no Unicode normalisation; searched as the program has the text and as the model was shown
  it), offsets, several hits, repair through the existing loop and then absence by the type's
  position, `Rated.quotes`, the charges and the bounded pool, and replay. *Fitting a prompt*: a
  cut section is evidence only as far as it was kept.
- Chapter 06: `text.locate`; the shared types `QuoteOpts`, `QuoteCount` and `Quoted<T>`,
  `GenOpts.quote` and `Rated.quotes`; the quote clauses of `generate_as`, `generate_rated`,
  `cascade`, `extract`, `chat_as` and `think.steps`.
- Chapters 07 and 10: threat T18; a `Quote` is never offered to a model by `run_harness`; the
  checker codes `C0054` (a `Quote` where nothing can check one) and `C0055` (no evidence to check
  it against); the shared quote vectors.
- Library: a package whose types name a `Quote` has the texts a quote adds to a request in its IR
  hash (a package that does not is unchanged); the checker's built-in tables, hence closure hashes,
  gain `text.locate` and the shared types; `GenOpts.quote` is the interpreter's own and is left out
  of a request's digest, so the digest of every call without it is what it was. A section of the
  interpreter's prompt value remembers how much of its text `model.fit` left.
- **Readings and deviations in this draft**, each a place where the specification's own rules
  decided:
  - the interpreter does not check `@len` on a reply today, so leaving a quote out of a list
    cannot break a length bound; a program that needs one checks it;
  - `text.locate` searches the source in both forms too (as written and as framing would show
    it), so `text.locate("Vec<T>", "Vec<\\T>")` finds what the same quote finds in a `data`
    section;
  - the work of a reply's quotes is one internal pure built-in, so a large check offloads to
    the pool like any large `text` built-in; no program names it (the checker has no signature
    for it);
  - a type a program declares itself named `Quote` is that program's own type in its module, as
    one named `Image` is, and not the built-in;
  - under `exact` the offsets are those of the first and last matched character, since nothing is
    deleted or collapsed;
  - a reply of more than 128 quotes is a violation that absence cannot cure, so after the last
    attempt it is `SchemaMismatch`.
- **Compatibility.** No `IR_VERSION`, `TAPE_VERSION` or `HOST_API_VERSION` change; the request
  digest and the tape of every call whose type holds no `Quote` are unchanged (a test pins them),
  and a package that names no `Quote` keeps its IR hash.

**Changes in draft 0.37** (kept for reference). Context budgets (slice C). No grammar change; two built-ins, five shared
types and the section priority are added, the `Host` trait stays version 4 and the tape format
is version 6.

- Chapter 05, a new section *Fitting a prompt*: the default priority of each section kind and
  `model.prioritize`; the **units** of a prompt (a `data`, `image` or `example` section, each turn
  of a `context` section) and the **remainder** (the required sections, never trimmed); the fixed
  removal order; truncation of a text `data` section with a marker line; summarising dropped
  turns into a framed `data` block in a prior user turn; the final check; the labels the fitted
  prompt carries (every counted unit's, dropped or kept), taint, secrecy and charge.
- Chapter 06, `model`: `model.prioritize` and `model.fit`; the shared types `Fitted`, `Trim`,
  `TrimHow`, `CountMode` and `Summarize`; `P`, the prompt bound of a type parameter.
- Chapters 01, 07 (T13) and 10: the `fit` event and `TAPE_VERSION` 6.
- Library: `model.fit`'s counts are `count` entries (the typed count of draft 0.35); the
  section priority is a field of the interpreter's prompt value, so `IR_VERSION` and the canonical
  rendered form are unchanged; a package that uses `model.fit` has the texts of its summary and
  its truncation marker in its IR hash (a package that does not is unchanged).
- **Readings and deviations in this draft**, each a place where the specification's own
  rules decided:
  - the field of `Fitted` that holds the prompt is `fitted`, not `prompt`: a field of a shared
    type is never given a keyword's name (chapter 06, *Naming and argument conventions*);
  - a unit is counted as the text it renders, framing included (a `data` section's count includes
    its data line and its tags), not as its bare text, so the sum of the counts is close to the
    whole's before the final check;
  - the `fit` event also names the `budget`, so a changed `tokens` always diverges in replay, and
    load checks the final count against it;
  - when the summary does not fit, the turns it would have replaced are reported `dropped`
    (not `summarised`); with several `context` sections, one call summarises the turns of all of
    them and the summary goes to the first section that lost a turn;
  - a unit with no line boundary to cut at is dropped, not truncated to nothing; an `image`
    section is `Unsupported` (as rendering it is), `Invalid` under `count: estimate`;
  - `model.prioritize` is charged over the number of sections, as its row says, not the
    prompt's weight;
  - the texts the summary and the marker use are the `model.fit` group of the built-in prompts
    (`ratio-ir`'s prompt table), the group name every built-in uses;
  - `model.fit` is declared with the `model` effect kind in the checker's table (so, like any
    model call, it is refused in constants and configuration and counts as a model effect for
    the guarded-effect lint), where chapter 06 had said `engine` with `model` only under
    `summarize`; the row now says so.
- **Compatibility.** `TAPE_VERSION` 6: a version 5 tape is refused by its version. No
  `IR_VERSION` or `HOST_API_VERSION` change; the IR hash of a package that does not call
  `model.fit` is unchanged, but every closure hash changes (it names the digest of the built-in
  table, which gained two entries), so a scorer hash saved in an earlier report no longer
  matches. A prompt value is no longer equal to the same prompt with other
  priorities. The prelude gains `Fitted`, `Trim`, `TrimHow`, `CountMode` and `Summarize`; a
  program that declared one of those names itself is unaffected (its own declaration shadows
  the shared one).

**Changes in draft 0.36** (kept for reference). Scored suites completed (slice E). Slice T had already built the suite
runner and the comparison (draft 0.32); this draft closes what remained for E and the gaps an
audit found. No grammar change, no
built-in added; the `Host` trait stays version 4 and the tape format version 5.

- Chapter 06, *Scored suites*: a scorer with the same source folder as the package under test
  is refused (`ratio eval`, exit 2; a scorer in a folder below the package, as `evals/scorers/`,
  is a separate package and is allowed), a task file with no task is refused naming the file,
  a baseline is compared by the scorer's hash and function (never the spelling of its path), a
  scorer is given the kind a run failed with, payload included; the report is also
  written as text with every figure (a run's score, tokens, cost, calls, steps, wall
  time, error or stop; the pass rate with its Wilson interval, the share of tasks passing in
  every run, mean and median tokens and cost, cost per passing run, wall percentiles, the
  scoring ledger's total), and the comparison as text with its numbers and no verdict word; a
  replay is strict about limits and budget as well as prompts; the ratio of means is defined.
- Chapter 08, a new section *Running a suite live*, and a row of the ownership table: the
  contract `imperium run --suite` implements (one format and one aggregation, a headless session
  per run, the scorer's own frame and ledger, secrecy, order, tapes), which Imperium builds.
- Chapter 10: the `ratio eval` paragraph lists the flags, the exit statuses and the corpus.
- Library: `ratio::suite::Stats` and `SuiteReport::stats`, `SuiteReport::to_text` and
  `Comparison::to_text` (the text forms; the JSON forms are unchanged).
- **Readings chosen where the specification was silent** (the safer one, recorded here): "cost per
  passed task" with `runs` above 1 is the suite's total cost over its passing runs (at `runs: 1`
  it is the cost per passed task); the ratio of mean cost (and of mean tokens) is the sum over
  tasks of each task's mean in the new report over that of the baseline, so a baseline whose
  mean is 0 has no ratio and no interval; the scorer "separate package" check is by source
  folder, since a package's name is not unique (two folders may both be `user:main`); a run
  whose replay diverges is an error (`Replay`) and the suite goes on, while a run with no tape
  stops the suite; a scorer's `RunRecord.error` carries `Denied { by }`, `Budget { which }` and
  `User { tag }` with their payload and every payload-free kind, but not a `Question`, whose
  text is untrusted and may be secret (that kind, which an unattended run does not raise, is
  `none`); a raised run is not scored (its score is `none`), though the scorer is still run on
  it and its spend is charged to the scoring ledger.
- **Known limit, for follow-up** (chapter 07, T13b): `[secret: <digest>]` is keyed with a constant
  in the source (`TAPE_KEY`, slice T's), so a low-entropy secret reply can be confirmed by
  guessing and one secret has one digest in every report. Draft 0.36 does not change the tape
  scheme; keying the digest per run, or leaving it out of live reports, is the follow-up.
- **Deviations, for root's acceptance:** `ratio::suite::run` takes a `RunHost`
  (scripted, or replay of recorded tapes) rather than a `host_factory`: a live host's
  session, its `eval.*` notes and its usage readback are the engine's to specify, and until
  `imperium run --suite` exists it builds `RunResult`s itself and uses `SuiteReport` for the
  report; a suite reports input and output tokens as one total, because a tape's `complete`
  entry holds one (a split needs a tape change, which E does not make).
- **Compatibility.** No `IR_VERSION`, `TAPE_VERSION` or `HOST_API_VERSION` change; package
  hashes, closure hashes and the JSON report and comparison are unchanged. The text output of
  `ratio eval` is longer; a program that parses it should read `--json`.

**Changes in draft 0.35** (kept for reference). Constrained decoding and the typed count (slice D). No grammar
change; one option, three
enums and two card fields are added, the `Host` trait is version 4 and the tape format version 5.

- Chapter 05, *Structured generation*: the `format` section always renders the schema, whatever
  the backend (a host that enforces it may leave it out of what it sends), so the rendered request
  and `model.prompt_hash` do not depend on the card; `GenOpts.decoding` (`auto`, `constrained`,
  `prompted`); `constrained` on a card with `structured: none` is `Unsupported` before admission;
  the mechanism the host reports is a claim for reporting, checked against what was sent; a schema
  sent is at most 64 KiB of JSON and 1,024 enum members (`constrained`: `Invalid`; `auto`: not
  sent, one warning per site).
- Chapter 06, shared types: `GenOpts.decoding` and `Decoding`; `ModelCard.structured`
  (`Structured`: `none`, `json_schema`, `grammar`) and `ModelCard.logprobs`; `Rated.mechanism`
  (`Mechanism`: `native`, `grammar`). Chapter 06, `model`: `model.count_tokens` is evaluated
  through the host's typed count and taped; `model.chat_as` is evaluated, its instructions
  rendered by the interpreter.
- Chapter 10: `HOST_API_VERSION` 4 (`Card.structured`, `Card.logprobs`,
  `ModelRequest.require_schema`, `ModelResponse.constrained`, the typed `count_tokens` with its
  `Option<EffectCtx>`, model and `TokenCount`; `ChatRequest.instructions`, `schema`,
  `require_schema`, `attempt`; `Operation.rendered`); no `Prompt` value crosses the trait, and the
  guard refuses one that would; `TAPE_VERSION` 5 (card capabilities on `admit`, the mechanism on
  model entries, `count` entries). Chapter 07: T13.
- **Readings chosen where the specification was silent** (the safer one, recorded here):
  `decoding` on a call that sends no schema (`model.generate`, `model.complete`) changes nothing;
  a host's mechanism claim for a request without a schema is refused live as well as in replay
  (`Unsupported`); "enum members" are the elements of every `enum` list and every `const` in the
  schema; an admission's `model` record without the card fields reads as `none` and `false`, and
  is then checked in replay like any other; `model.count_tokens` of a `Conversation` stays the
  engine operation it was (the typed `Countable` has no conversation, and the conversation is the
  engine's); `Structured`'s `none` is added by the checker, as `ContextMode`'s is, since it is a
  keyword.
- **Deviations, for root's acceptance:** `model.chat_as` is evaluated (chapter 06
  said it waits for stage 13): it is the main `Prompt` argument the binding rule moves, and its
  request needs the schema, so `ChatRequest` also gains `schema`, `require_schema` and `attempt`,
  beyond the list (one bump). `model.loop` still raised `Unsupported` then (evaluated since
  R-LOOP, below).
- **Compatibility.** `HOST_API_VERSION` 4: a host written for 3 fails to build (`RatioHost`
  asserts the version). `TAPE_VERSION` 5: a version 4 tape is refused by its version. No
  `IR_VERSION` change; the request digest of every call without `decoding` is unchanged (a test
  pins them against the previous release), and package IR hashes do not change; closure hashes
  do (they cover the built-in tables and the prelude). A context operation's request digest
  covers its rendered prompt's canonical text. The guard refuses (`Invalid`) a `Prompt` value
  anywhere in what it forwards, so `log.*` with a prompt as `data`, `trace.event` with a prompt,
  and a tool argument holding one now fail; pass `model.render(p)` instead. Every count of
  a secret for a hosted model is `Denied { by: secrecy }` (a program's, admission's count of an
  embedding's texts, and `model.count_tokens` of a labelled conversation), and a count's `model`
  that names no model is `Invalid`. Chapter 07, T14: a `count` entry shows a secret's token count in a headless
  tape.

**Changes in draft 0.34** (kept for reference). Confidence, rated replies and cascades (slice R). No grammar
change; two built-ins, four shared types and
one warning are added, and the tape format is version 4.

- Chapter 06, `model`: `classify` and `choose` give a label confidence with
  `opts.sampling.logprobs` (opt-in): `exp(Σ logprob)` over the tokens overlapping the label's raw
  byte span, `none` for an escaped label and, with one warning per site, for missing or
  inconsistent tokens; the tokens are charged `⌈t / 64⌉` steps. New `model.generate_rated`
  (`Rated<T>`: `exp(mean logprob)` over the reply that validated, the resolved model, the usage of
  every call) and `model.cascade` (tiers in order; `SchemaMismatch`, `ModelFailed` and the
  attempt's own `Timeout` escalate, everything else propagates; the most recent candidate beats a
  later failure; `budget` is a child ledger node enforced at admission, a call the frame would
  refuse too being the frame's refusal; `carry`).
- Chapter 06, shared types: `Rated`, `Cascaded`, `CascadeAttempt`, `CascadeStop`. Chapter 06,
  `think`: `think.confidence`'s `logprob` is the arithmetic mean of token probabilities.
- Chapter 03 and chapter 10: `C0053`, a warning for a trust site guarded only by model-derived
  conditions; `C0012` also refuses a cascade with neither `accept` nor `min_confidence`.
- Chapter 01 and chapter 10: the `cap` event, `"by":"cap"`, rated entries with their usage and
  model, and their checks on load and in replay (`TAPE_VERSION` 4). Chapter 07: T8 and T13.
- **Deviations, accepted:** `accept` is asked only for a candidate past the
  threshold; until the model card carries `logprobs` (slice D), a tier without log probabilities
  is tried and its candidates fail the threshold; a label after leading prose and a code fence is
  not found, since the reply parser's acceptance is unchanged (a fence after leading whitespace
  is); `Usage.cached_tokens`, `reasoning_tokens` and `duration` are 0, `none` and 0 s.
- **Compatibility.** `TAPE_VERSION` 4: a version 3 tape is refused by its version. No
  `IR_VERSION` or `HOST_API_VERSION` change; package IR hashes do not change, but closure hashes
  do (they cover the built-in tables and the prelude).

**Changes in draft 0.33** (kept for reference). Errata from the replay ledger fix (PR #39). No grammar change and no
built-in added.

- Chapter 01, *The turn sequence*: frame openings (`frame` events, with caps and width) are
  listed among the ledger events. The replaying run's own ledgers hold each recorded
  reservation and charge each recorded completion's actual amount, never what the replaying
  host reports; a completion the tape lacks is a divergence. A frame opens in replay with the
  room the model rebuilt from the tape gives at its `frame` event (`steps` and `wall` from the
  recorded caps), whatever order its siblings resolved in. Before, a replay charged nothing, so
  a frame opened after its siblings' calls (or beside a running one) inherited other budgets
  than on the tape and the replay diverged.
- Chapter 06, `eval`: `eval.task`'s `raw` and `eval.fixture` are built by the host with
  `Value::json_from_str`.
- Chapter 10, *The public API*: `ratio::Value::json_from_str(text, labels)`, a host's way to
  build a `Json` value, by `json.parse`'s limits, untrusted by construction, with the labels the
  host gives. Stage 11a's row: the replay's ledgers and frame rooms, and their tests.
- **Compatibility.** No `IR_VERSION`, `TAPE_VERSION` or `HOST_API_VERSION` change; package hashes
  and tapes do not change. The `ratio::tape::Tape` trait gains `held_named`, `completed_named`
  and `frame_room` (`TapeHost` implements them). Tapes of turns that opened a frame after
  spending now replay; before, they diverged.

**Changes in draft 0.32** (kept for reference). Tests and scored suites (slice T). No grammar
change; the `eval` built-ins gain run-time behaviour, and the script built-ins
change class.

- Chapter 03, *Tests*: the test build (each `test` block a nullary function of its module, the
  overlay, left out of the IR hash and numbered after the package's nodes, so no hash or site id
  changes), the test's session (`test@<index>`, unattended, `sees` only `secrets`, its seed),
  the testing host (its clock reset per test and replay, instant timers, hosted models but
  `local` and `local:<name>`, `trust` and `as_task` answered with the value), ordering under
  concurrency, the outcome, and every test run twice (recorded, then replayed under a permuted
  completion order). Tests run for `ratio test` as well as `imperium harness test`.
- Chapter 06, `eval`: `eval.script_model` and `eval.script_tool` are `engine` effects and
  secrecy sinks (no longer `pure`), refused by the interpreter without the test flag and by
  every host but the testing host; `when` matching, with `attempt` and `sample`; tool results
  matched by `when` containment; the folder layout of fixtures and goldens (`<dir>/fixtures/`
  and `<dir>/golden/`, or `<stem>.fixtures/` and `<stem>.golden/`), their confinement and
  bounds, and the embedded `std` packages' read-only copies. A new section, *Scored suites*:
  the suite file, the separate scorer pinned by its hash, `RunRecord`, the report, and the
  baseline comparison with its tie rule.
- Chapter 06, shared types: `ScriptedReply` gains `usage`, `tokens`, `secret`, `finish`,
  `attempt` and `sample`; `ScriptedUsage` and `RunRecord` are added; `EvalTask` and
  `ScriptedToolReply` are listed.
- Chapter 10: `ratio test` and `ratio eval`, `conformance/tests/` and `conformance/suites/`, and
  the host contract suite's `scripts` case.
- **Deviations, accepted:** a test's frame sees `secrets` (not empty); a test runs as a session entry, not a frame of a new kind; `ScriptedReply.tool_calls`
  is refused until a host API carries tool calls in a model reply; in a branch a reply named by
  `attempt` or `sample` names its call; a routed model reference reaches no host as its route
  under host API 4 (a later host API's to carry); a suite reports tokens as one total (a tape keeps no
  split) and labelled replies as `[secret: <digest>]`.
- **Compatibility.** No `IR_VERSION`, `TAPE_VERSION` or `HOST_API_VERSION` change; package hashes
  do not change. A host must answer the script operations with `Invalid`.

**Changes in draft 0.31** (kept for reference). Errata from the rule 6 fix (included prompts' `context`). No grammar
change and no built-in added.

- Chapter 05, framing rule 6 and the `include` row: an included prompt's `context` (through an
  `include` section at any depth, or a built-in's `context: Prompt` argument) is never prior
  turns: each message is a `data` block labelled with its role, framed once, in place in the
  final user message, in written order; trusted parts stay trusted and framed data is not
  framed again. Before, an `include` section copied a `context` that then rendered as real
  prior turns, so a transcript from a model or a tool could put forged user, assistant or tool
  turns in a request; and a `context: Prompt` argument framed a transcript's system message
  twice and put its contexts before the argument's other text.
- Chapter 05, rule 6: a prompt with an included section is not equal to the same prompt with the
  section written directly.
- **Compatibility.** Rendering, `model.prompt_hash` and tape request digests change for
  programs that include a prompt with a `context` (and for `context: Prompt` arguments whose
  context is not first or holds a system message), so earlier tapes of those programs diverge
  on replay. The `framing` digest and IR hashes do not change: no framing text, list, fold or
  bound changed (rule 7), only where the renderer puts what it frames. The shared framing
  vectors gain `included_context` sections; the earlier vectors are unchanged.
- Chapter 10, *The `Host` trait*: no host renders a `Prompt` value; the interpreter renders
  every prompt before it crosses the trait, and `model.chat_as`'s `instructions` and the other
  `Prompt` arguments of engine built-ins move to a `Rendered` in `HOST_API_VERSION` 4.

**Changes in draft 0.30** (kept for reference). The interpreter's hot path (slice P2). Values, labels, errors and their order, steps, yields and cancellation points are
unchanged; so is every charge but the heap's live total, which may now run ahead.

- Chapter 07, *Resource limits*: the interpreter may charge the values it gathers while it works
  up to 4 KiB ahead of use per evaluation or concurrent branch, so the heap limit can be reached
  that much earlier, deterministically (the bound E-6 refers to).

**Changes in draft 0.29** (kept for reference). Functional syntax (slice F). Every form is sugar desugared to the existing Core IR: a program written
with it hashes as the same program written out. No built-in added.

- Chapter 02: comprehensions `[e for p in xs if c]`, `_` placeholder closures, method stages
  `xs |> .m(a)`, `where { let … }` after a `fn` or `harness` body (`where` a contextual keyword),
  postfix `?`, and binds `p <- e` directly in a `do` block (rules 11 to 15). Parse codes
  `P0011` (a second `_` in one closure), `P0012` (a bare `_`) and `P0013` (a `where` block that
  is not `let`s).
- Chapter 03: the semantics of the forms (*Functional forms*); `?` (`either.or_raise`) and chain
  blocks (nested `either.and_then` or `maybe.and_then`), with E-7 to E-9; `then` and `compose` on
  function values; `x.unwrap_or(d)` and `maybe.unwrap_or(x, d)` as `x ?? d`; the guarded-effect
  lint's guards for these forms. Check codes `C0048` to `C0052` (chapter 10).
- Chapter 06: `list.comprehend` may no longer be named in source (`C0052`); `result(|| r?)`
  equals `r`; the pending notes of slice D4 go.
- Equivalence pairs 16g to 16i, 17b, 18, 19d and 20b, with an exact steps relation (`steps =`).

**Changes in draft 0.28** (kept for reference). Implicit flows in values (slice Q2), adopted by the user as
hardening, not a guarantee. No grammar change and no built-in added.

- Chapter 03, *Implicit flows in values* (after *Propagation*): the value of an `if` carries its
  condition's own labels; the value of an `if let`, a `while let` or a `match` carries the own
  labels of every value node a tested pattern examined, in the arms tried up to and including
  the chosen one, and the result of every guard evaluated, including `catch` arm guards. A
  `while let` adds the tests of every iteration to its `()`. Nothing is charged for it.
  Statements, a `var` assigned inside a branch, `break v`, an early `return`, a `while`
  condition, a raise from inside a branch and the `try` or `catch` choice stay implicit flows,
  so threat T11's residual risk is unchanged.
- Chapter 06, `data`: E-3's case (a) is an implicit flow only when the loop decides by a
  statement; a loop that assigns a branch value has the built-in's labels (corpus pairs 33a and
  33b). E-7: the combinators' labels equal the `match` form's, which contain the `result`
  form's (pair 16d; pair 16b's relation is reversed). E-8: `maybe.map` and the `if let` form
  carry the same labels (pair 29b). Chapter 03's loop bullet says the same.

**Changes in draft 0.27** (kept for reference). `meta.setting` (slice S).
No grammar change; one built-in added, 505 in all (chapter 06 README).

- `meta.setting(key: Str) -> Str?` (chapter 06, `meta`) reads `[harness.settings."<package>"]` of
  the user's and the environment's configuration, never a project's, so the value is trusted text
  like `harness.select`; `<package>` is the package that contains the call, not the calling
  frame's. The key is an identifier (ASCII letters, digits and `_`, 1 to 64 characters), checked
  when it is a literal and otherwise when the call runs (`Invalid`). The answer is at most 4 KiB
  (`Invalid` when longer) and is recorded on the tape like other engine readings.
- Model-written code cannot read a setting itself: an authored package always gets `none`,
  without the host being asked. A package may pass its own setting on like any trusted value, so
  settings must not hold secrets.
- Chapter 08 gains the `[harness.settings."<package>"]` table and the host's duty to read it from
  the user's and the environment's configuration only, and the `critic` setting of
  `std:consul_escalation`.

**Changes in draft 0.26** (kept for reference). Errata from stage 23 (built-in packages, Ratio's part). No grammar
change.

- A built-in package is a folder `std/<name>/` with its entry `main.ratio`; its `meta.name` is
  `std:<name>` and it has a `meta.version` (`MAJOR.MINOR.PATCH`) and a `meta.description`
  (chapter 10, "Crates"; `std/README.md`).
- The `examples` conformance category has one folder per example with its entry `main.ratio`; a
  header `// source: <chapter> <block>` names the specification block the program equals, and the
  corpus and chapters 08 and 09 are checked against each other (chapter 10, "The conformance
  suite").
- Chapter 09's examples are confirmed mechanically by the checker; the embedded `std/` is no
  longer "to arrive" (chapters 09 and 10).
- `ratio::STAGE` is 23.

**Changes in draft 0.25** (kept for reference). Errata from stage 21 (authored and offered harnesses, Ratio's
part) and its reviews. No grammar change.

- Names a package's author chose are `Untrusted<Str>` for every source (an authored package's
  are a model's): `HarnessInfo.name` and `version`, `Signature`'s names and kinds,
  `PackageInfo.name`, `version` and `path`, `Site.file` and `frame` (so every error's site),
  `FrameInfo.name`, `title` and `path`, and `CallerInfo.name` (chapter 06, `meta`; chapter 03).
- `meta.harness` and `meta.has_harness` take an `Untrusted<Str>` name: looking a harness up is a
  lookup, not a sink (chapter 03, "Sinks"). A computed or `authored:` name types the load for an
  untrusted result (`C0045`). Accepted risk: a model's output can now choose which registered
  harness trusted code loads, bounded by that untrusted result, the registry's trust rules and
  the loaded harness's own frame and tier (chapter 07).
- The authored rules in the checker: no trust site anywhere in the import closure (`C0042`), no
  `@turn`, no `context` but `fresh`, `fork` or `none` and no `context.main()` outside a `@task`
  entry (`C0043`), untrusted parameters on every harness a model can run (`C0044`), and results
  forced untrusted at `meta.harness` (`C0045`) (chapter 07; chapter 10's code table).
- The run-time rules of authored frames: errors leaving them (their bodies, defaults and declared
  configuration) are rewritten; caches and package state are keyed by `<package>@<authored
  package>`; only a `@task` entry may hold the main conversation, set its system prompt or
  reach its handle; no `secrets` at either tier (chapter 07).
- The closure hash's text, with its built-in tables' digest and authored rules' version lines;
  `meta.harness` loads are outside it (chapter 07).
- `run_harness` refuses private harnesses, entries, parameters with no JSON form and repeated
  keys; Ratio provides the decoding (chapter 07).

**Changes in draft 0.24** (kept for reference). Design slice D4: built-ins for results, options and lists. No grammar
change.

- New `data` submodules `either` (13 built-ins on `Result<T>`) and `maybe` (9 on `T?`),
  callable as methods on their receivers; a method of the receiver's module wins over a user
  function of the same name. `either` and `maybe` are module names (chapter 06, `data`).
- `list.scan` (one result per element, `init` excluded) and `list.zip_with`, `linear` callback
  built-ins, and the internal `list.comprehend` that list comprehensions will lower to (slice F).
- Equivalence rules E-7 to E-9 for results and options; `maybe.unwrap_or` and `x ?? d` wait
  for slice F. 25 new built-ins, 504 in all (chapter 06 README).

**Changes in draft 0.23** (kept for reference). Errata from stage 12's review: an entry's addition to the main
conversation's system prompt, and configuration records without spreads. No grammar change.

- `system_append: TrustedPrompt` in the configuration record: only on an entry's own frame with
  `context: main` and never beside `system` (`C0046`); the host keeps its own assembled prompt
  (`context.system_default`) and appends the text after it as a trusted section before the
  turn's first model call; never inherited; labelled or untrusted text is refused as for
  `system` (chapter 04; chapter 06, `context` and shared types; chapter 08).
- `FrameCtx::main_system` is `Option<MainSystem>` (`Replace` or `Append`) and the tape's frame
  `system` record is `{ kind, digest }`, both changed within `HOST_API_VERSION` 3 and
  `TAPE_VERSION` 3 (chapter 10).
- A `..` spread is refused in a configuration record (declared, override, `with` block) and in a
  record literal built as a `ToolSet` (`C0047`), since its fields would otherwise be dropped
  (chapter 04; chapter 10's code table).

**Changes in draft 0.22** (kept for reference). Errata from slice P0 (loops and built-ins). No grammar or
language change.

- Chapter 06 `data` states the equivalence between a loop and its vectorised built-in: E-1
  values and `Float` bits (plain index-order sums, including `list.sum`, `vec.dot`, `vec.add` and
  `vec.mean`), E-2 the documented compensated and rescaled sums in `math` and `vec` (`norm`,
  `normalize` and `cosine` state when they rescale), E-3 labels, E-4 errors and the exempt
  budgets, E-5 steps and E-6 determinism (chapter 06, `data`, `math`, `vec`).
- Chapter 03 control flow and chapter 07 resource limits carry the matching sentences, and
  `par_map` fails with the first failure in the turn sequence (chapters 03, 07, 06 `control`).
- Conformance: `conformance/equiv/` and `crates/ratio-eval/tests/equiv.rs`.

**Changes in draft 0.21** (kept for reference). Errata from stage 12, prompt rendering, `model` and `think`. No
grammar change.

- Defusing is stated as exact rules: tag openers use a safe set (`TAG_SKIP` and `TAG_LIVE`, by
  code point), bracket openers a folded name list with `tool_content` and `think`, more than 16
  skipped characters (or more than 16 gap characters inside a bracketed name) defuse, a label is cleaned and cut before it is defused, a transcript's
  system message becomes framed data, and the rules are in the IR hash (chapter 05, framing).
- `repairs` defaults to 2 (0 for a `model ×1` built-in) and is at most 8 (chapter 05).
- `model.stream`: the text so far is charged before each `until` call; the tape holds the usage
  the stream was charged; callbacks must be written in place or be named functions, and
  `C0041` refuses an effectful one or one whose effects cannot be checked; `model.chat_as` and
  `model.loop` waited for stage 13 (both are evaluated now: slice D and R-LOOP); `model.embed` is admitted as ⌈n/16⌉ model calls (chapter 06,
  `model`; chapter 10).
- `think`: the prompt texts live in `ratio_ir::prompts`; early stopping samples in
  deterministic batches, at most 256 samples, with `Scored.samples`; loops stop at 10,000
  rounds without `max_rounds`; `DebateResult.winner` is `none`; the scratchpad is deferred
  (chapter 06, `think`).
- An entry with `context: main` and a `system` prompt replaces the main conversation's system
  prompt; the host applies it before the turn's first model call, and its digest is on the tape
  (chapters 04 and 08; chapter 06, `context`).
- `IR_VERSION` 2 (`prompts` lines, `task-brief`, the result type as the last type argument),
  `HOST_API_VERSION` 3 (the rendered request, streaming, `finish` and `tokens`,
  `Countable::Rendered`, `FrameCtx::main_system`) and `TAPE_VERSION` 3 (stream entries and the
  frame `system` digest) (chapter 10).

**Changes in draft 0.20** (kept for reference). Errata from stage 11b, `control` (with `par_fold` and single-flight
caches), `rand`, `time` and `state`. No grammar change.

- `C0040` refuses a state write inside a concurrent branch or `par_fold`'s `step`, directly or
  through a function or harness called there (chapter 03, branch restrictions; chapter 10); a
  write outside an entry's own frame or its `fork` frames is `Denied { by: attenuation }`
  (chapter 06, `state`).
- `Backoff`'s variants are `Fixed` and `Exponential`, so a program can write them as variant
  literals (`retry`'s default is `Backoff.Exponential { start: 1s, factor: 2.0, max: 30s }`), and
  a retry's wait is uniform between half the delay and all of it (chapter 06, README, `control`).
- `time`'s pure functions know `UTC` and fixed offsets only, `local` is `time.today`'s alone,
  the format set is stated, and `Date.weekday` is ISO, Monday 1 (chapter 06, `time`).
- Caches: `once` and `session`-scoped `cached` keep separate entries; a `memo` function's entries
  belong to the `memo` call that made it (its frame, branch, site and occurrence); results carry
  the labels of what decided them; replay takes hits, misses and `ttl` from the tape, takes a
  `session` hit's value from the tape only when its type holds no trusted text, and unions its
  labels with the replaying session's own entry (chapter 06, `control`).
- `par_fold`'s `step` holds a width slot while it runs (chapter 06, `control`).
- The turn sequence records wall-clock readings and the digest of each package's stored state at
  the start of the turn; state is never read from a tape, and a replay writes none (chapters 01
  and 03). `TAPE_VERSION` is 2 and `HOST_API_VERSION` 2 (`Host::wall_clock`, `Suspend::Control`,
  `Finished::notices`, the session store), and `rate_limit` and `trace.span` are still host
  operations (chapters 01 and 10).
- A session-store eviction is journalled as a sealed `evict` record, and the host journals every
  record `take_journal` returns after every turn (chapter 08, events).

**Changes in draft 0.19** (kept for reference). Errata from stage 9, the `math`, `hash`, `diff`, `template`, `vec`,
`path`, `url` and `codec` built-ins. No grammar change.

- `diff` is a shortest edit script, not Myers' algorithm, whose time exceeds the `product`
  class's bound on very unequal inputs; `Diff`, `DiffLine`, `Url` and `DiffOp` are declared
  among the shared types, generic in the text type so that what comes out of untrusted text is
  untrusted; `diff.unified` and `diff.apply` state their line model and refusals (chapter 06,
  `diff`, README).
- `template` states its dialect: `{{.}}`, scope lookup, what is falsy, what is refused and why
  `render` is `Untrusted<Str>` (chapter 06, `template`).
- `hash.stable` writes `-0.0` as `0.0` and leaves out `none` fields, is charged for the
  canonical text it writes, and `hash.short`'s `n` is limited to 0..64 (chapter 06, `hash`).
- `math`: `pow` is for `Int` and `Float`; statistics of `Duration` and `Money` are in seconds and
  units; `round` rounds on the exact binary value; the transcendental functions are computed
  from exactly specified operations so their bits do not depend on the machine (chapter 06,
  `math`).
- `url.parse` is the strict subset of the WHATWG parser and says what it refuses; `file:` hosts,
  IPv4 spellings, ports and the case of hosts are stated; `csv_parse` and `csv_write` state
  their strictness (chapter 06, `url`, `codec`).
- `path.normalize` keeps a `./` before a relative path's leading drive-like component, and
  `path.relative_to` returns `none` when the rest would start with one (chapter 06, `path`).
- The conformance directory for the library is `conformance/data/`, one file per built-in
  (chapter 10, the conformance suite).

**Changes in draft 0.18** (kept for reference). Errata from stage C, checker-complete, from stage 11a's final review,
and from the Consul work. No grammar change.

- An optional callback is written `f: fn(A) -> B = none` (`model.stream`'s and `model.loop`'s
  `until`, `think.until`'s `score`): `(fn(A) -> B)?` is an option of a one-element tuple
  (chapter 02). `think.until`'s `score` is therefore an optional callback that returns a
  `Float`, not a callback returning an optional score as `fn(T) -> Float? = none` read
  (chapter 06, README).
- No field or variant of a shared type has a keyword's name, since a record literal cannot
  write one: memory's `type` is `kind` (`MemoryHit`, `MemoryEntry`, `NewMemory`, `IndexLine`, and
  `memory.search`'s parameter), `ScriptedReply.match` and `ScriptedToolReply.match` are `when`,
  `EvalTask.prompt` is `text`, `SessionInfo.harness` and `AgentFileInfo.harness` are `package`,
  `AgentInfo`'s role `harness` is `harness_agent`, `Hypothesis.test` is `check`, and the `type`
  of `meta.signature`'s parameters and result is `kind` (chapter 06).
- A type parameter named `S` is the text bound only: `think.tree_search`, `beam_search` and
  `mcts` take `<N>`, and the `state` built-ins are written over `State`, the package's declared
  state type, fixed at each call (chapter 06).
- `model.classify` returns `Classified<Untrusted<E>>`: the label is the trusted scalar for a
  unit-only enum and stays untrusted text at any other type, so `classify::<Str>` launders
  nothing (chapter 06, `model`).
- `Backoff` and `CacheScope` are shared types, `retry`'s default is the variant literal
  `Backoff.exponential { start: 1s, factor: 2.0, max: 30s }`, `Countable` is a bound (text, a
  `Prompt` or a `Conversation`), and `Round` is defined in chapter 05 (chapters 05 and 06).
- `tools.browser_switch` and `browser_close` take the tab as `Untrusted<Str>`, since a tab id
  arrives in an untrusted `PageView`; `context.safe_point`'s `steered` texts are untrusted
  (chapter 06).
- The built-ins that may only be called are listed whole: the `state` built-ins and the generic
  secrecy sinks `model.rank` and `think.consensus` join the trust sites, `session.ask` and
  `meta.harness`; the built-in prompts are changed by writing the built-in in Ratio, not by an
  `instructions` parameter the rows do not have (chapter 06, README).
- Chapter 09's examples check clean: `std:self_consistency` no longer shadows its `n`,
  `tree_of_thought`'s label and `std:tdd_fix`'s metric tag are trusted text, and the loops of
  `std:plan_execute_verify`'s `@turn` and `std:consul_escalation`'s `@task`, which act on a
  model's decisions, carry `@allow(model_guard)`.
- The scheduler's constructs (`par`, `race`, `par_map`, `par_map_settled`, `timeout`) are
  effects the host's scheduler runs, so constant expressions, parameter defaults and declared
  configuration may not use them (chapters 02, 04 and 06, `control`).
- Stage 11a: in replay, user answers and approvals are asked live, never taken from the tape,
  and every digest over labelled data in a headless tape is keyed (chapter 07, T13); a
  `budget_left()` or `spent()` reading is a recorded decision (chapter 10, stage 11a).
- Consul is not a model: Emperor and Consul are two Ratio harnesses over one model, Princeps.
  `std:consul_escalation` calls a read-only `consul(artifact, goals, kind, prior)` critic
  harness on `princeps` (no tools, plan mode) to review results and plans. After
  `TAKEOVER_AFTER = 2` rejections Consul takes over the remaining work in the task's
  own frame, with the subagent's tools and permissions: every later `model.chat` of the turn
  runs on Princeps under Consul's worker framing, and a critic on a frontier route, separate
  from the model doing the work, reviews the results; the debate example's `pro` side runs on `princeps`
  (chapters 08 and 09), and the model table id in chapter 04's example is `princeps`. Consul's
  wording there is illustrative: it is the Harnesses session's.

**Changes in draft 0.17** (kept for reference). Errata from stage 11a, the host, the tape and the scheduler. No
grammar change.

- The `Host` trait replaces the sketch: asynchronous methods take `self: Arc<Self>` and return a
  boxed `'static` future (object-safe, no runtime); `open_frame` verifies and records the child
  the interpreter built; `cancelled(frame)` gives way to the evaluation's cancellation token;
  `timer`, `is_secret_path`, `source_labels` and `conversation_labels` are new; `emit` can refuse;
  agents, memory and session go through `operate` until their stages type them (chapter 10).
- Every frame carries its origin (a harness entry or a harness by package, IR hash and key; a
  block by its `with` site), filled from the IR and consistent with its kind; a host verifies
  every kind against its own knowledge (a loaded harness, a loaded `with` site, the entry it
  started), so a harness forged as a block at any site that is not a `with` site, or as an
  entry, is refused, and an entry never replaces or closes the host's record of the session;
  one live frame per path, a child's path its parent's and one element; which open frame an
  effect belongs to stays Ratio's word, a residual in stage 24's scope; the contract suite
  checks each case (chapter 10).
- Tape verification checks the branches' step totals against every frame's own steps cap,
  counting a nested branch once, in time linear in the paths' length; every path-like field of
  a tape is bounded, every line but a blob's is at most 64 KiB, a turn starts at most 131,072
  branches, and the interpreter refuses paths and branches past those bounds (chapters 01, 07).
- `count_tokens` is asynchronous; admission awaits it and replay takes the recorded count
  (chapter 10).
- The contract suite holds the host-level cases; the cancellation cases that need a program run
  against `ScriptedHost` in the interpreter's tests (chapter 10).
- A tape alteration raises `Replay` when it changes a recorded decision or breaks the tape's
  consistency (chapter 10, stage 11a).
- `.jsonl.zst` compression is applied by the host to the file (chapters 01 and 10).
- `with timeout` and `timeout(d, f)` add no branch-path element (chapter 01).
- The `wall` deadline is measured from the start of the evaluation (chapter 03).
- The recording mode with digest-only entries for output-only effects is `full` (`strict` was the proposed name).
- Approvals, `declassify` and every answer of the user are never taken from a tape; every digest
  over labelled data in a headless tape is keyed; a truncated tape is refused (chapters 01, 07).
- The interpreter bounds `drain` calls itself and gives an unacknowledged `abort` call
  `ABORT_GRACE` (30 s) (chapters 03 and 10).

**Changes in draft 0.16** (kept for reference). Errata from stage 8, Data II. No grammar change.

- `json.validate` and `json.patch` are `product`, not `linear`: validation visits pairs of
  instance and schema nodes, and each patch operation may copy a path through the document
  (chapter 06, `data`).
- `list.sort`, `list.unique` and `map.from` compare whole elements, so their `nlogn` work is the
  elements' weight times ⌈log2(n + 1)⌉; the keyed ones add their keys' weight (chapter 06).
- `JsonType` and `Violation` are defined among the shared types (chapter 06).
- `list.insert` takes an index in `0..=len` and `list.remove_at` one in `0..len`, a negative
  index being out of range; `list.window` needs a size of at least 1 (chapter 06).
- `json.stringify` writes a record's keys in field-name order and returns `Untrusted<Str>`;
  `list.unique`, `group_by` and `map.from` take keys equal by natural order (chapter 06).
- Chapter 10 says a loop of N pushes or sets is charged *at most* O(N log N) steps.
- A schema `pattern` is read as ECMAScript reads it within the `@pattern` subset, and the forms
  the two syntaxes read differently are refused (chapter 03; chapter 06, `json.validate`).
- Walks over a value fit a small stack in release builds; the JSON walks of `data` in every
  build (chapter 07).

**Changes in draft 0.15** (kept for reference). Errata from stage 10, frames. No grammar change.

- A harness's parameter defaults and declared configuration run before its frame opens, so both
  are effect-free, with no calls of function values; every bound parameter, configuration value
  and setting (inherited ones included) is checked against the new frame's `sees` like an
  argument (chapter 04).
- A `with` block whose `sees` lacks `secrets` refuses reads of labelled values from its
  enclosing scope, by name, by capture and by assignment (chapter 04).
- `paths` are absolute folders under `/`, a drive root (`C:/`; a bare `C:` is refused) or a UNC
  share, roots never containing each other; tool patterns are prefixes ending in one `*`
  (chapter 04).
- Configuration lists hold at most 256 entries, and opening a frame is charged a step per
  comparison (chapter 07).
- An admission below the reply floor, or with its input uncovered, waits only while
  reservations are held on the ledger whose cap binds; an overshoot is debited in full
  (chapter 04).
- Overrides merge `budget`, `limits`, `sees` and `permissions` sub-field by sub-field; an
  attended request under an unattended caller, `context: main` outside an entry and `cloud`
  under `local` raise `Denied { by: attenuation }`; a frame's `limits.heap` is attenuated, not
  separately enforced (chapter 04).
- A `with` block is a frame-path element named `with` (chapter 01); of equal caps the outermost
  scope's runs out (chapter 03).
- `FrameInfo` and `CallerInfo` name the harness `name`, since `harness` is a keyword (chapter 06,
  `meta`).

**Changes in draft 0.14** (kept for reference). Errata from stage 7, Data I. No grammar change.

- The `re` built-ins are `product`: the text's characters times the compiled pattern's size
  (times one plus the capture slots tracked), plus the compile work, charged on a cache hit and
  for a refused pattern too; an iteration's work past a fixed multiple of the charge is debited
  as it is done, and the output as it is built (chapter 06, `data`).
- Each regex search is linear in its input; iterating over matches can be quadratic, as in
  Rust's `regex`, and is bounded by the step charge (chapters 06, 07).
- `Match<S>`, `Captures<S>` and `CodeBlock<S>` take the call's text type, so parts of untrusted
  text stay untrusted; `re` spans count characters (chapter 06).
- `text.extract_json` tries at most the first 32 `{` or `[` (chapter 06).
- `text.find` treats a negative `from` as 0, `text.split` refuses a `limit` below 1, and an
  empty `fill` leaves `pad_start` and `pad_end` text as it is (chapter 06).
- `re.replace`'s `with` is a keyword, so it is passed by position only (chapter 06).
- `text.pad_start` and `text.pad_end` are charged for their fill as input (chapter 06).
- A pure built-in is offloaded by its charge before running as well as by its input size, and a
  built-in that debits as it goes (an iteration over matches) whenever the steps left exceed the
  threshold (chapter 01).
- A pattern's compile work is its counted compile steps (one per node compiled, every repeated
  copy included), and parts that match nothing are dropped before compiling; the `product` row
  points to the `re` charges, where later work and output are debited as they go (chapter 06).

**Changes in draft 0.13** (kept for reference). Errata from stage 6, the IR and the core interpreter. No grammar
change.

- A step is defined: one IR expression, statement or pattern node entered, or one loop
  iteration, plus the charges of built-ins, text building and walking values by their weight
  (chapter 07); an `eval` conformance file runs `fn main()` with no arguments, and its
  expectations are stated (chapter 10).
- Division by zero is `Invalid` for `Float` too (chapter 02).
- Chapter 07's limits add value nesting (256, `Invalid`), say the heap counts live values with
  prompt sections and the values the interpreter gathers, and that rendering stops at the string
  limit.
- The interpreter enforces the branch restriction on `var`s, which the checker does not yet; a
  violation is fatal, and no `catch`, `result` or `race` branch can swallow it (chapter 03).
- Map built-ins and operators are charged by the key's size, `list.sort_by` by its keys'
  weight, `include` by what it copies, and comparisons by weight (chapter 06, `data`).
- `IR_VERSION` 1 is fixed at the first release; changes before it do not bump it (chapter 10).
- Wording: `C0037` covers a generic function returned too (chapter 03); the call-only criterion
  names every source or sink whose rule depends on the written arguments (chapter 06).

**Changes in draft 0.12** (kept for reference). Errata from stage 5, schemas and taint. No grammar change.

- Concatenating or interpolating a `Brief` with trusted text only gives a `Brief` (chapter 03).
- `steps` sections are instruction positions, with `system`, `instruct`, `note` and `example`
  (chapter 03).
- `trust`'s `T`, unless a turbofish gives it, is the argument's type with its trust labels
  removed (chapter 03).
- `trust`, `as_task`, `declassify`, `session.ask` and `meta.harness` may only be called, never
  used as function values: every rule a built-in imposes must hold for values too (chapters 03,
  06).
- The guarded-effect lint is silenced with `@allow(model_guard)` on the enclosing item, since
  statements take no attributes (chapter 03).
- The schema table gives `()` (`null`), map keys other than text (`propertyNames`), the `kind`
  constant's spelling (`snake_case`), that an optional field does not take `null`, and `$defs`
  for an enum that contains itself; schema attributes are checked against their fields,
  `@pattern` is the regular-expression syntax ECMAScript and `re` share, `@range` keeps its
  decimal literals, and the schema is canonical JSON (chapter 03).
- Type digests key the structure of values: their canonical form is given, keeps the labels and
  leaves out descriptions and refinements (chapter 03).
- `agents.spawn`, `agents.delegate` and `agents.map` name the package by `package:` (a keyword
  cannot name an argument, so `harness:` could not be written) (chapters 03, 06, 08).
- `session.ask`'s questions are the shared `Question` record, whose `secret?: Bool` is `false`
  when absent (chapter 06).
- Chapter 10 adds the codes `C0035` to `C0039` and the `conformance/taint/` directory.
- `session.start` names the package by `package:` too, and a parameter whose name is a reserved
  keyword (`prompt`, `type`) is passed only by position (chapter 06).
- The guarded-effect lint (`C0039`) also covers running a tool a model chose (chapter 03).
- The checker refuses instantiating a generic function that may reach a secrecy sink at a type
  holding a `Secret` (`C0037`, chapter 03).
- The call-only rule states its criterion (trust sites, sinks whose rule depends on the call's
  written arguments, generic secrecy sinks); the five built-ins are its current members
  (chapter 06).
- Canonical JSON's key order is given (fixed order for schema keywords, field names by UTF-8
  bytes), and digest enums are numbered from 0 (chapter 03).
- A `meta.harness` name's source is chosen first, then the longest prefix that names a
  registered package, then the harness; an ambiguous name makes the `harnesses.check` listing
  incomplete (chapters 04, 06).
- Wording: chapter 10's `C0036` row.

**Changes in draft 0.11** (kept for reference). Errata from stage 4, the type checker. One grammar change.

- Enums a program declares take no type parameters: `enum_decl` loses `[ type_params ]`, and
  only built-in enums (`Result<T>`, `Fold<A>`) may be generic (chapters 02, 03). An enum's type arguments relate by
  how its payloads use each parameter (chapter 03).
- A `prompt` declaration's type, `TrustedPrompt` or `Prompt`, is inferred; it has no written
  result type (chapter 05).
- The shared record `Task` is renamed `TaskInput`, so it no longer shares its name with the
  handle `Task<T>` (chapters 01, 03, 04, 06, 07, 08, 09).
- `ContextMode`'s variant `none` is read where a `ContextMode` is expected; where a
  `ContextMode?` is, `none` is the absent value (chapters 02, 04).
- A required record field may stand where it is declared optional, and spread against a declared
  record type takes only its fields (chapter 03).
- A pattern other than a binding, `_` or `none` matched against `T?` matches a present value
  (chapter 03).
- Chapter 10 adds the `C` codes (`C0001` to `C0034`) and the `check-ok`, `check-error` and
  `check-warning` expectations of `conformance/types/`.

**Changes in draft 0.10** (kept for reference). Errata from stage 3, modules and names. No grammar change.

- Bare names resolve to `std`, then `user` only; plugin, project and authored packages need their
  qualified name (chapters 03, 08).
- Trust follows source: the rule is stated as the list it always was, without "at least as
  trusted" (chapter 03).
- Import bindings, `pub` on imports, path characters, case conflicts, and package and plugin
  names (ASCII identifiers that are not keywords, at most 128 bytes, no device names) are
  specified (chapter 03).
- Version ranges are `^`, `~` or `=` with one to three numbers, checked against `meta.version`
  (chapter 03).
- Package names are importable identifiers, so the built-in packages are renamed with
  underscores: `std:consul_escalation`, `std:plan_execute_verify`, `std:self_consistency`,
  `std:tdd_fix` (chapters 08, 09, 10).
- Inside an authored package's import, `authored:<name>` means the importer's own area only
  (chapter 07).
- A warning (`N0021`) for shadowing `trust`, `as_task` or `declassify` (chapter 03).
- Chapter 07 adds the package-loading limits (1024 files, 64 packages, 4096 registry calls per
  load, 64 modules per import chain, 128-byte names); chapter 10 adds the `N` codes and the
  `conformance/names/` worlds.

**Changes in draft 0.9** (kept for reference). Performance, parallelism and concurrency: nine proposals
accepted. No grammar change.

- Effect keys gain a **branch path**, so keys no longer depend on completion order (chapter 01).
- One **turn sequence** numbers every scheduling event (ledger, cancellation, cache and ordering
  events); replay verifies it against the tape alone (chapter 01).
- Budgets admit effects by **bounded reservation** with an effective `max_tokens` and a reply
  floor (`ratio.limits.min_reply_tokens`, default 256); a hosted model (any location other than
  `local`) without an explicitly configured price is refused under a cost cap, while a `local`
  model's price of 0 counts as priced; budget decisions and readings are sequenced and
  verified in replay (chapters 04, 07).
- Every cancelled branch's cancellation point is recorded, whatever cancelled it (chapter 03).
- Width counts **running** branches only; parked branches release their slot, so nested fan-out
  cannot deadlock; waiting branches start in branch-path order (chapters 03, 04, 06 `control`).
- Tools have **cancellation classes** (`abort`, `drain`); pending approvals are withdrawn
  atomically; outstanding drains are re-parented and held by a **drain fence**; every host call
  carries a deadline; every `drain` call has a finite bound of at most 3600 s (chapters 03, 06
  `tools`, 07 T17, 10).
- New built-in `par_fold` and the types `Fold`, `FoldOrder`, `Folded` (chapter 06 `control` and
  README; `control` 30 built-ins, 479 in all).
- `cached`, `memo` and `once` are **single-flight**, with recorded and verified waits;
  session caches keep labels, a labelled hit is refused without `sees.secrets`, and headless
  tapes record labelled cache keys only by redaction digest (chapters 01, 03, 04, 06 `control`).
- Pure data built-ins are charged by **cost class** (including `product` for `text.similarity`,
  `diff.*` on lines or words, and `json.diff`), debited before running from the input sizes, with
  required representations and label summaries (chapters 01, 06 `data`, 07).
- The interpreter yields every 1,000 steps, offloads large built-ins to a bounded pool (heap
  accounted before dispatch), uses
  `Send` values and a prepared form that is never hashed (chapters 01, 07).
- Tapes: entries for input-bearing effects only, suppressed output effects and an end-of-turn
  reply digest, a `full` recording mode, content-addressed blobs, chained conversation digests,
  zstd files, and replayed labels that can only be added (chapters 01, 03, 08).
- Per-branch random generators: `rand` draws need no tape entries (chapter 06 `data`).
- `model.stream` gains `until` and returns `Streamed`; `think.self_consistency` and
  `think.best_of` gain `early_stop` (`best_of` refuses it without `good_enough`) (chapters 05,
  06 `model`, `think`, README).
- Chapter 08 states Imperium's host requirements: the class table, a conservative read-only
  command allowlist (stage 17; until then no command is read-only), read-only MCP tools from user
  configuration only, drain clamps, atomic withdrawal, and refusal of unpriced hosted models
  (from stage 13).
- Chapter 10: the `Host` sketch gains `EffectCtx`, `tool_class` and `conversation_digest`;
  `TAPE_VERSION` notes; ownership rows; stage 11 splits into **11a** (trait, tape, keys,
  scheduler) and **11b** (`control`, `par_fold`, single-flight caches, `rand`, `time`, `state`),
  and stages 6 to 14, 17 and 19 carry the new work and tests; the `steps` expectation.
- Chapter 07 adds limit rows (reply floor, pool jobs, drain bound) and threat T17, and widens
  T8, T10 and T13.

**Changes in draft 0.8** (kept for reference). Errata from the stage 2 parser. Chapter 02: a `>` that closes a generic
argument list ends a statement at a line end inside a type declaration or a prompt `format`
section (insertion condition 2); a block head's `{` must be on the head's line (`P0008`); the
parser takes the token reader's brace kind as disambiguation rule 1's decision (`P0003` when it
does not fit); `record_pattern` becomes `"{" [ ( field_pattern {"," field_pattern} ["," ".."] |
".." ) [","] ] "}"`; the grammar is applied strictly (trailing commas only where a production
allows one, jumps are not operands, `()` is not an expression); parser nesting counts tree depth,
one level per nested expression, type or pattern, per prefix operator and per link of a chain,
limited by `max_nesting` (`P0002`). Chapter 10 adds the parse diagnostic series `P0001` to
`P0010` (unexpected token, nesting too deep, wrong brace, not a place, chained comparison or
range, misplaced modifier, too many errors, head split across lines, positional after named,
internal error),
the expectation kinds `parse-ok`, `parse-error CODE at L:C` and `tree:`, says that
`RatioHost::open_frame` looks up the parent by frame path, and says that only the release
workflow creates a release, given the tag ruleset. Also in 0.8: in a type declaration or a
`format` section a line-ending `??` that ends a type ends the statement, like `>`; chapter 06's
`type Sampling` example uses a `//` comment (there are no block comments) and `ToolChoice`'s
`none` variant is renamed `no_tools` (`none` is a keyword; chapter 05 follows); chapter 07's
nesting row says the limit counts tree depth, chain links included. Chapter 02 also records
the token reader's reach: after a `:`, `fn()` is a function expression when a `{` follows it or
its result type, and a closure's parameter commas do not end a `match` arm; and the canonical
form (a new subsection): the printer's explicit `;` after a statement ending in `>`, `??` or a
`fn` or `harness` type, no trailing comma in an `import` list, `{ x, }` for a one-field
shorthand record, canonical quantity, duration and money units, ranges without spaces, long and
raw long string layout. A `defer` block and a prompt `if` or `for` section each count one level of nesting (chapter 02,
chapter 07). Chapter 10 says what a `tree:` line is. The round trip is stated for printed text within the
source limit, and `print`, the tree dump and the parser run on a large stack, clamping depth to
12 if no thread can be started (chapter 02, "Canonical form").

**Changes in draft 0.7** (kept for reference). Errata from the stage 1 review and the repository-split review.
Chapter 02: blocks and prompt bodies separate statements with `;` and allow one after the last;
insertion's condition 1 includes the top level of the file, condition 3's `.` includes `..` and
`..=`, and a line holding only attributes never ends a statement; disambiguation rule 1 is
ordered (head keywords, `with` and a record, variant literals after a type name such as
`Denied { by }`, then records) and says the token reader approximates the parser with it; the
number rules are written down (leading zeros, the `_` separator rule, durations as whole numbers
of their unit in microseconds, so `1.5s` is a lexical error, and why `-9223372036854775808` is
written `-9223372036854775807 - 1`); the long-string dedent algorithm is defined, the first
`"""` ends a long string, a bare carriage return is an error everywhere and `\r\n` reads as `\n`
in long strings; operators use maximal munch (`T??` is the token `??`, meaning `T?`; `> =` needs
its space). Chapter 03 pins the `Duration` unit for literals. Chapter 07 adds T4b, an injected
install. Chapter 10 lists the token reader's expectation lines and the `L0001` to `L0016`
codes, adds attribute lines to the stage 1 corpus, makes `RatioHost::open_frame` check against
Imperium's own record of the parent frame (never the `FrameCtx` passed in), adds a per-session
notice when a pinned `user:` or `plugin:` package was selected with another `ratio-lang`
version, and requires a GitHub release, not only a tag, in Imperium's source check.

**Changes in draft 0.6** (kept for reference). The repository split: Ratio is built as a language in this repository,
with its own Cargo workspace, CI and releases, and Imperium becomes a host that depends on a
release tag (R15 revised). Chapter 10 assigns each of the 28 stages to a repository (stages 1 to
12 here, the engine host, daemon, gates, clients and headless evaluation in Imperium, four stages
in both), defines the boundary (the `Host` trait as the public API of the `ratio` library,
semantic versioning with `HOST_API_VERSION`, `IR_VERSION` and `TAPE_VERSION`, pinning by tag,
releases, where cross-repository tests live) and says which side owns each security requirement:
the engine independently verifies every frame's attenuation at `open_frame`, label propagation is
named as Ratio's residual risk, and every `tools.install_extension` call is an agent-origin
install that asks per install in every mode (chapter 06); chapter 08 gains the same split
for its subjects. The specification is no longer pinned by revision; the conformance corpus names
the chapters it tests instead. No language change.

**Changes in draft 0.5** (kept for reference). Design review round 4: declassifying a conversation and subscribing
with `secrets: true` are desktop-only, through a single-use challenge and native dialog (no CLI
path); tool-call arguments on labelled conversations and engine state written from labelled
values (plans, aids' state, titles including auto-titles, authored source) carry the label, which
is journalled, carried into copies and kept context, and redacted; stubs keep labels, and the
invariant that replies after a secret are labelled is stated and tested; shadowing with `let` is
defined.

**Changes in draft 0.4** (kept for reference). Design review round 3: `run_harness` forces every argument untrusted
for every source and refuses harnesses with trusted text in their parameters (`std:self-consistency`
now takes its question untrusted); with secrecy enabled, commands whose line references a secret
path ask every time and are refused when unattended (best-effort, floor-style matching); labelled
conversations get a user notice and three recovery paths, and labels follow forks, excerpts and
snapshots; daemon-side redaction is staged explicitly (stage 18) and impossible to lift in
unattended sessions; `if let` over options is defined.

**Changes in draft 0.3** (kept for reference). Design review round 2 (N1 to N10 and nits): secrecy is a run-time
label on values, enforced at the host and at dispatch, opt-in and off by default, with more sinks,
labels on `Json` and on conversations; authored harnesses are pinned and approved by the hash of
their whole import closure, force taint on arguments and results, take approvals scoped to the
authority shown, use area-qualified names, and run contained on the caller's model with
provider-side tools off; every event leaving the daemon is redacted; example 8's path handling is
fixed; the security-relevant clients come before the security review, and engine stages are
split (28 stages); grammar nits (block heads, `/` in source names, constants).

Ratio is a language for writing **agent harnesses** for Imperium. A harness decides how an agent
works: what its model is told, which tools it may use, how results are checked, when it stops.
Imperium today has one harness, its Rust agent loop. Harnesses are selectable
per session, environment, agent file and subagent; Ratio is the language those harnesses are
written in.

**Changes in draft 0.2** (kept for reference). The design-gate review's findings (security S1 to S13, grammar and
types G1 to G7, integration I1 to I3, missing built-ins, nits) and the user's answers to the
twelve open questions are folded in: the effect rule for untrusted strings, `Brief`,
`TrustedPrompt`, abstract generics, monomorphic and gated `trust`, `Secret<T>`, frame `sees`,
turn payloads, source-qualified names, selection pinned by hash, plugin and floor gates, authored
(model-written) harnesses, the live harness view, contextual keywords, the turbofish, a full
string-interpolation grammar, recorded scheduling choices, a concurrent `&self` host, honest
engine seams and resized stages.

## Reading order

| Chapter | Contents |
| --- | --- |
| [01 Purpose and execution model](01-purpose-and-model.md) | What a program is, how the daemon runs it, the IR, determinism and replay, how an agent turn maps to execution, entry obligations |
| [02 Syntax](02-syntax.md) | Lexical structure, string interpolation, semicolon insertion and the complete EBNF grammar |
| [03 Semantics](03-semantics.md) | Values, types, taint (`Untrusted<T>`, `Brief`), secrecy (`Secret<T>`), errors, control flow, concurrency, modules, persistent state |
| [04 Harnesses as functions](04-harnesses.md) | Declaring and calling harnesses, frames, `sees`, context isolation, overrides, attenuation, depth, questions |
| [05 Shaping model thinking](05-thinking.md) | Prompts and `TrustedPrompt`, thinking steps, scratchpads, effort, sampling, tool choice, structured generation, stopping |
| [06 Standard library](06-stdlib/README.md) | Every built-in, by module, with signature, semantics, failures and permission |
| [07 Safety and security](07-security.md) | Sources and trust, no `eval`, authored harnesses, permissions, limits, prompt injection, threat model |
| [08 Integration with Imperium](08-imperium.md) | Sources, selection and pinning, the default harness and parity, Consul, hooks, the Agents panel and live harness view, code mode, headless evals, protocol, which repository owns what |
| [09 Examples](09-examples.md) | Nine complete programs |
| [10 Implementation plan](10-implementation.md) | The crates of this repository, the 28 stages split between Ratio and Imperium, the `Host` boundary and its versions, engine seams, the conformance suite, testing |
| [11 Candidate proposal tools](11-candidate-tools.md) | Session-scoped harness proposals, their untrusted rationale, limits, and the evidence a session can read |

## The repository

This specification is the `spec/` folder of the Ratio repository, next to the implementation:

| Path | Contents |
| --- | --- |
| `spec/` | This specification |
| `crates/ratio/` | The `ratio` library (package `ratio-lang`), the public facade hosts depend on |
| `crates/ratio-syntax/` | The token reader (stage 1); the parser from stage 2 |
| `std/` | The built-in packages' sources, embedded by the library (from stage 23) |
| `conformance/` | The conformance corpus by chapter, `spec-map.txt` (which chapters each directory tests) and `builtins.txt` |
| `scripts/` | The checks CI runs |

The repository's [README](../README.md) explains how to build and test it; chapter 10 explains how
the work is split with Imperium.

## Conventions

- **Must**, **must not** and **may** are normative. Everything else is explanation.
- Code is Ratio unless fenced otherwise. Comments start with `//`.
- Imperium references name the document on `origin/experimental` they come from, such as
  `docs/03-agent-engine.md#agent-loop`. Ratio never changes Imperium's behaviour by itself:
  where Ratio needs the engine to change, chapter 10 names the change as a dependency.
- "The engine" is `imperium-engine`; "the daemon" is `imperium-core`; "the host" is the side of
  the interpreter that performs effects (chapter 01).

## Decisions at a glance

Each decision is argued, with the alternatives rejected, in the chapter named.

| # | Decision | Chapter |
| --- | --- | --- |
| R1 | A Ratio program is a **harness package**: a file of typed declarations whose `@turn` entry runs once per user turn and whose `@task` entry runs a subagent's task | 01 |
| R2 | An **interpreter inside the daemon**, in process, over a typed intermediate representation (Ratio Core IR); no bytecode VM, no separate worker process | 01 |
| R3 | **Determinism by construction**: immutable values, no ambient effects, structured concurrency with branch restrictions; every effect and scheduling choice goes through one host interface and onto a tape that replays a run exactly | 01, 03 |
| R4 | **Expression-oriented**, brace-delimited, newline-terminated syntax with contextual keywords and turbofish type arguments | 02 |
| R5 | **Static types with local inference**, structural records and tagged enums, one dynamic escape (`Json`) that must be decoded through a schema; types double as generation schemas | 03 |
| R6 | **Taint typing**: every string an effect returns is `Untrusted` unless it is an engine identifier; it may flow anywhere except instruction positions; `task` sections take only `Brief`; `trust` and `as_task` are monomorphic, audited and gated by `ratio.trust`; guarantees cover explicit flows | 03, 07 |
| R7 | **Exceptions with a closed set of error kinds**, `try … catch` as an expression, `result()` to reify; cancellation and the budget that ran out cannot be swallowed by the scope they stop | 03 |
| R8 | **Structured concurrency only** (`par`, `par_map`, `par_fold`, `race`, `timeout`); no detached tasks except engine subagents, which the engine owns; cancellation by tool class, with a drain fence | 03 |
| R9 | **Harness calls are function calls** with their own frame (model, tools, permissions, budget, `sees`, conversation); a callee sees nothing of its caller or the session unless passed, forked or granted | 04 |
| R10 | **Attenuation only**: every frame's tools, permissions, model locations, `sees`, budgets and subagents are bounded by its caller's | 04, 07 |
| R11 | **Prompts are typed values** built from sections; only a `TrustedPrompt` may be a system prompt; the section decides how text is framed | 05 |
| R12 | **No `eval`** in a running program; every harness a model runs through `run_harness` gets untrusted arguments and must have untrusted parameters; models write harnesses only through the **authored-harness** path (stored, checked, pinned by closure hash, taint forced at the boundary, contained by default, caller authority only for a user-approved closure at the authority shown, never above the caller) | 07 |
| R13 | **Every side effect is an engine call**, decided by Imperium's dispatch (rules, floor, modes, hooks, approvals, events); delegation and session control are tool-gated; Ratio holds no authority of its own | 07, 08 |
| R14 | **`std:default` replaces the native loop** after the parity suite passes and one release cycle (the user's decision); until then the Rust loop is the default | 08 |
| R15 | Built as a **language in its own repository** (this one: specification, crates, conformance suite, CI, releases), independent of the engine behind a concurrent `Host` trait; Imperium implements the trait and depends on a release tag | 10 |
| R16 | **Secrecy is a run-time label** (`Secret<T>` statically only where known), opt-in and off by default; labelled values and the conversations they enter never reach network tools, hosted models, commands, non-secret writes, delegation or stored outputs, enforced at the host and at dispatch, and redacted from every event leaving the daemon | 03, 07 |

## Size of the standard library

| Module | Built-ins | Module | Built-ins |
| --- | --- | --- | --- |
| [`model`](06-stdlib/model.md) | 29 | [`session`](06-stdlib/session.md) | 22 |
| [`think`](06-stdlib/think.md) | 30 | [`state`](06-stdlib/session.md#state-package-state) | 4 |
| [`tools`](06-stdlib/tools.md) | 50 | [`data`](06-stdlib/data.md) (17 submodules) | 239 |
| [`agents`](06-stdlib/agents.md) | 20 | [`control`](06-stdlib/control.md) | 30 |
| [`memory`](06-stdlib/memory.md) | 12 | [`eval`](06-stdlib/eval.md) | 14 |
| [`context`](06-stdlib/context.md) | 35 | [`meta`](06-stdlib/meta.md) | 22 |
| | | **Total** | **507** |

The counts are maintained by hand; chapter 10's conformance suite checks, from a `builtins.txt`
generated from these tables, that every built-in has a test, that no implemented built-in is
missing, and that every effectful built-in's return type follows the effect rule.
