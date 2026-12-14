# Changelog

Notable changes to the `ratio-lang` crates. Each slice's details are in `spec/README.md`
(the draft notes) and the crates' READMEs.

## 0.8.0 (unreleased)

Spec draft 0.48.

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

### Fixed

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
