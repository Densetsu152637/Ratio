# Changelog

Notable changes to the `ratio-lang` crates. Each slice's details are in `spec/README.md`
(the draft notes) and the crates' READMEs.

## Unreleased

### Added

- The static effect class `model` (R-RT/EFFECT, spec draft 0.52): `fn f(…) -> T effects: model`
  and `harness h(…) -> T effects: model with { … }`. The checker allows such a body, and
  everything it uses, only the model calls of `model` and `think` (not `think.clarify`,
  `think.formalise` or `model.loop`), the engine reads `retry`, `cancelled`, `budget_left` and
  `spent`, and pure computation; it refuses every other effect (`session.stream`,
  `memory.remember`, `state` writes, `think.clarify` and `agents.spawn` among them), a parameter
  that holds a function or a harness, a harness value call and any class but `model` (`C0066`).
  `Checked::effect_class` exposes each `fn`'s and harness's class (`EffectClass`). Additive: no
  existing program, IR hash, tape or host field changes; a thought's output stays model-derived
  for `C0039` and `C0053`, and obligations apply to it unchanged.

- Harness protocols and delegation slots (R-HL/R3) let packages with a canary suite
  declare a checked default harness. Hosts can select a signature-compatible public
  replacement, including an independently checked authored harness pinned by its closure
  hash. Selected harnesses run under their own package's tier and scope, and slot calls
  return untrusted text. Authored replacements cannot add model tools to the program.

## 0.8.0

Spec drafts 0.48 to 0.53. A minor version, with breaking changes for hosts:

- `HOST_API_VERSION` goes from 5 to 8 (6: the hard thinking cap; 7: Ratio-defined tools; 8: the `commitments` operations). A host written for 5 does not build or run against 8 until it implements the new operations.
- `TAPE_VERSION` goes from 9 to 10. Tapes written by 0.7.0 are in the older format, so resume by replay needs the new format.
- New public API: `Prepared::enum_value`, Ratio tools, `commitments`. `IR_VERSION` stays 2.

Imperium, pinned at 0.7.0, needs a pin bump to 0.8.0 to run `model.loop` (under 0.7.0 it raises `Unsupported`), and its host must answer `context.pending` (an empty list when nothing is pending).

### Added

- The Lite dialect (R-HL/S10A, spec draft 0.52): `meta { dialect: lite }` admits 40 built-ins (the agent
  loop and structured generation over the frame's own conversation, the read tools, a few `text`
  and `list` helpers, `think.steps`, `think.self_consistency`, the evaluation records and the
  checks) and refuses every other built-in the file names with the new checker code `C0065`
  (`ratio_check::dialect::LITE_BUILTINS`). A strict subset: the same file without the field
  checks and lowers with the same IR and closure hashes and runs the same, except that every
  frame of a Lite file has its tools cut to `read_file`, `list_dir`, `glob` and `grep`; Lite only
  removes capability (`Module.lite` records the flag outside the canonical form). `ratio doc --dialect lite`
  prints a reference of at most 2,000 tokens generated from the checker's tables.
  A Lite file also names only the four read tools in tool positions (no pattern, no `tool` item),
  writes `context` as `fresh` or `none` and `sees` empty, and has one `dialect` field (`C0065`).
- The `commitments` primitive (R-HL/S8, spec draft 0.53, host API 8): `commitments.read`,
  `propose`, `cas` and `supersede`, shared findings, decisions and questions on keys the
  interpreter derives from a declared `KeyTarget` (normalised, so synonyms meet); the checker
  refuses a target a model stated (`C0058`, through `trust` too). Reads are gated by
  `sees: { commitments }` and writes by the `commitments` capability, both attenuated and checked
  by `check_within`; every write is tainted `untrusted`. Hosts get `OpFamily::Commitments` and
  `Scope::commitments`, and must keep the store's rules (append-only, one owner per decision key,
  compare and set); `ratio_eval::commitments::store::Store` is the reference the scripted host
  answers from.
- Obligations and invariants (R-HL/R6, spec draft 0.51), an obligation check rather than a
  verification: `obligation before(write_file | …) requires check(args)` and
  `obligation dominates(effects: […]) requires verify(args)` with `@invariant fn verify`. The
  checker requires a gate of the check with exactly the pinned arguments to dominate every effect
  site of the declared kinds on the structured tree, never inside a `try` body and never with its
  `Bool` ignored, with every operand of the effect a value the gate checked (`C0061`, `C0062`); warns in such packages where a constant, a closure capturing
  one, or a model call decides a skip, a `raise`, a `tools.refuse` or an effect (`C0063`, lint
  `obligation_guard`); and checks `meta { canary: "<suite>" }` (`C0064`). Each package's
  guarantees (obligations hashed with their check's region, invariant regions, `@exempt` opt-outs,
  the canary) are in `Checked::guarantees` and the canonical IR (an additive `guarantee` line);
  `ratio_check::weakenings` compares a base with a patched version (set inclusion: a patch keeps
  every guarantee and adds no opt-out). `Checked::verdicts` gives each package's discharged,
  assumed and uncovered lists. No host, tape or existing hash changes.
- Ratio tools (R-HL/S1, spec draft 0.50): a harness declared with `tool` (`pub tool name(…) -> R`)
  is a tool a model calls, named `ratio__<package>__<tool>`. Checked statically for every source
  (`C0060`: `pub`, not an entry, `run_harness`'s parameter rules, a result with a JSON form and
  no secret, a name of at most 64 bytes unique in the program and not an engine tool's, named only in the list
  written as a `model.chat`'s or `model.loop`'s `tools`); its name, description and types are in the IR hash. A `model.chat`
  (or `model.loop`) offers it when its `tools` names it (an imported one by its path, `lib.find`);
  a dispatch routes a call only to a tool the conversation's last chat offered, decodes its
  arguments deep-`Untrusted` (a repeated key is refused), and runs it as a child frame attenuated
  like any harness call; the result goes back as a data-framed tool result. Host API 7:
  `ChatRequest::ratio_tools`, `Host::offers_ratio_tools` (`StartError::RatioTools` on a host
  without it), and a dispatch's `answered` results (`ToolInvocation::answered`), which the host
  appends unchanged; a reply to a request that offers only Ratio tools may call no other tool.
  Chosen over a host-side tool list because the tool's code, schema and authority stay in one
  pinned package. No existing hash or tape changes.
- Host API 6: the hard thinking cap. `ModelRequest::thinking_cap` and `ChatRequest::thinking_cap`
  carry `thinking.budget_tokens` (the call's `opts.thinking`, else the frame's `thinking`) to the
  host, which enforces it where its backend can (`Card::thinking_cap`); elsewhere the cap is
  advisory and a `log.warn` event names the model once per call site. The cap is not part of a request's tape
  digest (a cap on `opts` is digested with them as before), so every existing tape replays. Chosen over a `think.steps(visible: false)` default
  because the cap must hold for every call, not only for programs that use `think.steps`.
- `model.loop` is evaluated (it raised `Unsupported`). Each step is a `model.chat` and, when the
  reply has tool calls, a `tools.dispatch_all` of them, made at the loop's call site as the
  written-out calls would be, so they are admitted, charged, permission-checked, guarded and
  taped as those calls and replay from the tape. A host needs no new method: `chat` with tool
  calls, the typed tool answers of host API 5 and an answer to `context.pending` are enough. It stops on a reply without tool
  calls (`done`), after `max_steps` model calls (`max_steps`, with the last step's calls
  answered), or when `until` holds after a step (`until`); `max_steps` below 1 is `Invalid`
  (unlike `std:default`'s `run`, which stops at once). As in `run`, a reply without calls is
  followed by `context.pending(conv)`, and a pending steering message keeps the loop going for
  another step.
- `Prepared::enum_value(enum, variant, payload)`: a host builds a value of any prelude enum
  (`PermissionMode`, `Effort`, `StepStatus`, `PendingKind`, `Access`, ...), with a record payload
  for a variant that has one, so the enum fields of `session.info`, `session.plan` and
  `context.pending` match `is` and `match` instead of arriving as text. As in a record literal,
  a payload may leave out only optional fields.

### Changed

- Tape version 10 (stage 27, resume by replay, slice S1). A recording writes an `issue` event
  (the call's key and built-in) immediately before every input-bearing call that has no
  admission (operations, `session.ask`, approvals, `declassify`, a program's count), a `timer`
  event at every `with timeout` scope entry and a `sleep` event at every sleep or retry backoff.
  The format also holds the lines a resumed turn will write: `resume`, `interrupted`,
  `honoured` and the `ended` outcome `interrupted`, each with its load rules. On load, every
  entry of a version 10 tape (but a session-cache hit's) must follow its `admit` or `issue`.
  Versions 8 and 9 still read and replay (`READS_TAPE_VERSIONS` is `[8, 9, 10]`); the new
  `RESUMES_TAPE_VERSIONS` is `[10]`. `tape::Event` is `#[non_exhaustive]`.
- `TAPE_VERSION` 10, enum values: an enum value in a host answer is taped by its enum's and its variant's
  names (`["e","PendingKind","steering"]`) and rebuilt in the program on replay; versions 8 and
  9 still read, and a version 9 reader refuses a version 10 tape. An answer a recording cannot
  write now fails the turn (it was left off the tape, so only a replay found it missing).
  Version 10 is shared with R-27's resume by replay.
- Every prelude enum is lowered into every program, so a host can build values of enums a
  program does not name (no IR hash changes: the canonical form names only the enums a package
  refers to). `LoopStop` joins `RUNTIME_ENUMS`.

### Fixed

- `context.safe_point` and `context.compact` reach the host. They were declared with the `model`
  effect kind, so a call was routed to the model path, found no rendered request and failed
  `Unsupported` ("reaches no host") instead of being asked of the host. They are now plain
  engine operations like the other `context.*` built-ins. Their results stay stated (a steering
  text is another agent's, so it still cannot feed `formal.eval`, `C0058`), `compact` is
  admitted for, and charged, the one model call it always makes against the frame's
  `model_calls` budget, and they no longer count as `model` effects in a harness's effect
  summary.
- Every closure hash changes (it names the digest of the built-in table, which the two
  declarations changed), so every `scorer_hash` in a saved evaluation report or baseline must be
  regenerated; the conformance reports are.
- A complete tape holding a part-way refusal (`admit k`, `refuse k~1`, no entry: a refused call
  records none) no longer fails its own end-of-tape check.

## 0.7.0

Spec drafts 0.40 to 0.47. Besides the host API change below, this release adds:

- Dynamic few-shot examples: verified pools, selection and a `select` event (tape version 7).
- Formal objects: `Computed<T>`, the formal built-ins, the expression evaluator and
  `formal.eval`; the stated-values analysis and diagnostics C0057 and C0058.
- `Quote` values can no longer be forged: `Repr::Quote` is distinct, and assignment through a
  `Quote` is refused.
- `Verified` is its own value (slice X hardening).
- `model.chat` returns the `ModelReply` record, taped as reply facts (tape version 8).
- `ratio lint`: the engine, configuration, rules, `--fix` and the CLI command (stage L, part one).
- Section sugar: the `priority n` clause and the `examples` section, with diagnostics for
  misplaced clauses; an additive IR section kind that keeps `IR_VERSION` 2.
- `think.needs_lookup`, a closed-book knowledge-gap probe, with warnings for samples that
  cannot differ.
- Testing host: `tools.has` answers from scripted tools; `ratio test --with`.
- CI: documentation-only changes skip the heavy jobs when their base is green.

### Added

- Host API 5: a model's tool calls cross the `Host` trait. `ModelResponse::tool_calls`
  (`ToolCall { id, name, arguments }`, the arguments as labelled JSON text, in the model's
  order) reach the program as `model.chat`'s `ModelReply.tool_calls`, with `finish` `tool_calls`
  (`Finish::ToolCalls`).
- `ChatRequest::tools`: the tool set a `model.chat` offers (its `tools` argument met with the
  frame's tool set; `None` when it passes none; the empty set for `model.chat_as`).
- Typed tool results: `ToolResult { call_id, name, outcome, text }` with
  `CallOutcome::{Ok, Failed, Denied { by }, Blocked { hook }, Refused { reason }}`, built with
  `ToolResult::ok`, `failed`, `denied`, `blocked` and `refused`; a host answers `tools.dispatch`
  with `ToolOutcome::result`, `tools.dispatch_all` with `ToolOutcome::results` and
  `tools.refuse` with `ToolResult::into_value`. The interpreter pairs results with calls by id
  and returns them in the calls' order; a result for an unknown call id, two results for one
  call, or a call left without a result is refused (`Invalid`).
- `ToolInvocation::tool_calls` and `host::tool_calls_in` read the calls a dispatch carries;
  `DeniedBy::named`; `host::MAX_TOOL_CALLS` (1,024).
- `Scripted::with_tool_calls` (and `Scripted::tool_calls`) script a reply's tool calls in
  `ScriptedHost`.
- Tape version 9 records a `model.chat` reply's tool calls and typed tool answers.
- `Prepared::find_root(path, name)` and `Prepared::root_package()`: the selected package's own
  entry, not a same-named entry of a package it imports (a selected `std:emperor` importing
  `std:consul`, both with `main.ratio::turn`, resolved `find` to Consul's). `Prepared::find` is
  unchanged; which of several same-named items it finds is unspecified.

### Changed

- **Breaking:** `HOST_API_VERSION` is 5. `ModelResponse` gains `tool_calls`, `ChatRequest`
  gains `tools` and `Scripted` gains `tool_calls` (struct literals must set them), and `Finish`
  gains `ToolCalls` (exhaustive matches must handle it).
- The guard refuses (`ModelFailed`) a reply with tool calls to a request that offers no tools
  (every `ModelRequest`, `model.chat_as`, a `model.chat` offering `[]`), and a reply whose tool
  calls have an empty or repeated id, arguments that are not JSON, or exceed `MAX_TOOL_CALLS`
  fails the call (`ModelFailed`).
- `TAPE_VERSION` is 9; version 8 tapes still read and replay (`tape::READS_TAPE_VERSIONS`).
- `Outcome` joins the prelude enums the interpreter builds (no IR hash changes).
- Spec draft 0.47.
