# Changelog

Notable changes to the `ratio-lang` crates. Each slice's details are in `spec/README.md`
(the draft notes) and the crates' READMEs.

## 0.12.9-experimental (unreleased)

### Added

- CI-RATIO-PROMOTE: Add tested-promotion workflows that validate candidate source, branch tips, merge tree, current CI attempt, and required jobs; stale or failed evidence blocks promotion, and release eligibility requires Linux and Windows proof for the tested tree.
- RLIB-ASYNC: Specify opt-in asynchronous tool runs with bounded admission, terminal-result delivery, stable resume cursors, cancellation semantics, and tape v10 replay compatibility. The streaming default lets the model react to an all-rejected addition while earlier calls remain active; reactions remain bounded by `max_steps`.
- RLIB-CONTRACT: Add source-qualified, version- and digest-pinned workflow library exports for task, turn, and verifier entries, with checked selection and invocation/result contract helpers.
- RLIB-JSON: Add checked JSON argument decoding and result encoding on resolved workflow exports, retaining labels and declared failures while enforcing heap and signature limits.
- RLIB-STD: Expose the embedded standard packages as source-qualified, version- and closure-pinned workflow libraries with checked named exports.
- RLIB-SPAWN-CONTEXT: Add typed child-context selection for spawned tasks, including fresh context and validated transcript excerpts bound into spawn requests.

### Changed

- RLIB-AGENT-WAITS: Queue accepted asynchronous tool requests without per-agent or queue caps; hosts limit active effects to 256 across the session and promote queued requests as capacity opens, while completion pages remain capped at 128.
- RLIB-HOST-POLICY: The evaluation lab now accepts host-owned canary requirements and validates evidence against the exact pinned digest and fixture set. Ratio no longer includes product-specific canary fixtures or scoring; trusted embedding hosts supply those and use the generic isolated fixture runner.
- RLIB-WORKFLOW-LIMIT: Remove default fan-out caps; omitted limits use the available branch or input count within frame and host limits, and agents.map leaves concurrency to the host.

## 0.12.0

Spec draft 0.56. `HOST_API_VERSION` goes from 12 to 13; `TAPE_VERSION` 10 and `IR_VERSION` 2 are
unchanged. This minor release includes a source change for hosts and changes stored hashes.

### For users

- A program can load a harness by name at run time, from the packages the host declared for it.
  Trust never rises through that load: the loaded package keeps the trust rules of imports, and
  results of an agent-written package stay untrusted.
- A host can hand images to a program as untrusted values, within the image limits.
- Five built-ins read and recall the conversation's context where the host offers them. On a host
  that does not offer them, each raises `Unsupported`.
- Host API 13. A host that still asserts 12 does not compile against 0.12.0.
- Every program's closure hash changes in 0.12.0. A tape recorded by 0.11.0 under a tuned overlay
  names the old base closure hash, which the 0.12.0 program no longer has, so re-record it with
  0.12.0.

### What you must do

- **Host API version 13.** Change a compile-time assertion on `ratio::HOST_API_VERSION` to 13. A
  host that wraps another forwards `Host::offers_scoped_context`.
- **Accept stored hashes again.** Closure, program and scorer hashes of 0.11.0 no longer match,
  because the built-in tables and the prelude changed (`context` gains five built-ins), for every
  program, including one that uses none of them. IR hashes do not change for that reason.
  Re-evaluate and re-accept every stored approval: otherwise a tuned overlay is not installed
  (`OverlayMismatch`), a candidate patch is `StaleBase`, and a pinned authored candidate is not
  admitted (`WrongCandidate`). Evaluation reports from 0.11.0 do not compare with new ones.
- **Re-record tapes that pin a hash.** A tape recorded under a tuned overlay by an earlier version
  names the old base closure hash, which the program no longer has.

### Added

- `context.scope_open`, `context.scope_close`, `context.recall`, `context.cull_candidates` and
  `context.cull`, with the `CullCandidate` record. A host opts in with
  `Host::offers_scoped_context`; on any other host each raises `Unsupported` and the host is not
  asked. Recalled text is `Untrusted<Str>`.
- `Value::host_image` builds the image a host answers `tools.browser_screenshot` with, within the
  limits of every image. A tape stores that answer, bytes included, and replays it. Other answers
  holding an image still cannot be recorded.
- `meta.harness` loads harnesses of packages the host declares when it prepares a turn
  (`prepare_with_host_packages`, at most 16 packages and 256 KiB of source). The host answers a
  record `{ package, harness }`; a tape records it with the closure hash, and a recorded answer
  without one is refused. A load follows
  the trust rules of imports for the calling package (`std` packages may load any declared one,
  and `user` packages also a declared authored one, whose results stay untrusted and which the host
  must run in the contained tier; any other load of what the caller may not import is `Denied`),
  and a labelled host answer is refused. A package written
  during a turn is available from the next one.

## 0.11.0

Spec draft 0.55, `HOST_API_VERSION` 12, `TAPE_VERSION` 10 and `IR_VERSION` 2 are unchanged.
This minor release includes a source change for test programs and changes stored hashes.

### What you must do

- **Accept stored hashes again.** Closure, program and scorer hashes of 0.10.0 no longer match,
  because the prelude changed; IR hashes do not change for that reason. Re-evaluate and re-accept
  every stored approval: otherwise a tuned overlay is not installed (`OverlayMismatch`), a
  candidate patch is `StaleBase`, and a pinned authored candidate is not admitted
  (`WrongCandidate`). Evaluation reports from 0.10.0 do not compare with new ones.
- **Treat recorded agent call text as untrusted.** `AgentCall.group` and `AgentCall.label` are
  `Untrusted<Str>?`, and `AgentCall.feedback` is `[Untrusted<Str>]`. A test that passes one to a
  `Str` parameter needs an audited `trust`. Comparisons still work directly.

### Security

- **Breaking for test programs:** `eval.agent_calls()` now exposes `AgentCall.group` and
  `AgentCall.label` as optional untrusted text and `AgentCall.feedback` as a list of
  untrusted text. Repair feedback can quote an agent's report. Comparisons still work
  directly. Passing these values to a trusted text parameter requires an audited `trust`.

### Added

- The opt-in `std:deliberation` package for answer recommendations from host-verified evidence.
- An offline, test-only reference ledger and replay fixtures for protecting required work during
  optional admission. It changes no public API.

### Fixed

- The width-two single-flight golden test uses controlled sleep completions and keeps its exact
  peak heap check.

## 0.10.0

Spec draft 0.55. `HOST_API_VERSION` goes from 9 to 12; `TAPE_VERSION` stays 10 and `IR_VERSION` 2.
This minor release includes source changes for programs and at the `Host` boundary.

### What you must do

- **Accept stored hashes again.** Closure, program and scorer hashes of earlier versions no longer
  match, because the built-in tables and the prelude changed. IR hashes also change for packages
  that call the structured `think` built-ins. Re-evaluate and re-accept every stored approval:
  otherwise a tuned overlay is not installed (`OverlayMismatch`), a candidate patch is
  `StaleBase`, and a pinned authored candidate is not admitted (`WrongCandidate`). Evaluation
  reports from 0.9.0 do not compare with new ones.
- **Move test built-ins into `test` blocks.** `eval.script_model`, `eval.script_tool`,
  `eval.script_agent` and `eval.agent_calls` anywhere else are now an error (`C0072`). A helper
  returns the replies or takes the calls as a parameter, and the `test` block makes the call.
- **Treat a recorded brief as untrusted.** `AgentCall.brief` is `Untrusted<Str>?`.
- **Field names may be reserved words.** A field may now be named by a
  reserved word, such as `test` or `type`. Existing programs need no change.
- **Update `match` and `model.loop` calls.** `LoopStop` has a new variant, `looping`, so a `match`
  on it without a `_` arm needs one. `model.loop` takes `guard` before `opts`, so pass `opts` by
  name.
- **Read the new candidate answers.** `meta.candidate_status` answers `improved` instead of the
  held-out counts, and `meta.evaluate` answers `canary_passed` and no longer `steps` or
  `wall_micros`.
- **Expect the gate to ask more often.** A candidate that changes something no group of the
  behavioral diff shows now needs a host or owner decision.
- **Hosts:** assert `HOST_API_VERSION == 12`; add `loop_watch` to a `ModelRequest` literal and
  `loop_signal` to a `ModelResponse` literal; report compactor calls through
  `EffectCtx::compactor`; pass `&Mutex<CandidateStore>` to `candidate::ops::dispatch`; handle
  `LabError::Cancelled`, `CanaryRun::cancel` and `HeldOutAggregates::baseline_passing`.

### Added

- `model.generate_watched`: structured generation with the host watching the call's hidden
  reasoning for a loop. The program receives `signal?: LoopSignal` (`n`, `repeats`), and the
  policy is `force_answer`, `resample` or `nudge`; there is no budget policy. The `nudge` text is
  a string literal or a `const` (`C0071`). A backend that does not stream reasoning raises
  `Unsupported`. Hosts (`HOST_API_VERSION` 12): feed reasoning deltas to `LoopDetector`, act on
  `ModelRequest::loop_watch`, report `ModelResponse::loop_signal` and set
  `Card::reasoning_stream`. The reasoning text does not reach the program, the tape or the
  journal. The prelude gains `LoopPolicy`, `LoopSignal` and `Watched`, so closure and program
  hashes change.
- `lower: single | two_call` and `tokens` on the structured `think` built-ins: `two_call` asks a
  free call first and then the typed call with its draft as a `data` section, so it is two model
  calls. The default stays `single`, which keeps its charge, tape entries and output. A
  `think.steps` whose answer holds a `Quote` now lowers as `two_call` and is accepted; writing
  `lower: single` there is `C0055`. The lowered IR of calls of these built-ins names the two
  new parameters, so the IR hashes of packages that call them change.
- `TaskReport.unfinished` and `Report.unfinished` (R-HL/S7): a subagent that stopped at its step
  cap or loop guard says so, and its dispatcher continues it with `agents.resume` in the same
  session. `std:default`'s `@task` entry reports it. The lint rule `respawn_unfinished` (`W0109`)
  reports a dispatcher that spawns the unfinished task's brief again.
- `model.loop(max_steps: none)` (R-HL/S7) sets no step cap. It needs a `guard` or a frame `budget`,
  which the checker requires (`C0069`) and the interpreter verifies.
- `model.loop`'s `guard: { repeats, period }` (R-HL/S7) stops a loop whose steps repeat, with
  `stopped: looping`. It detects loops and caps nothing: a loop that makes progress runs on, and
  a pending steering message starts the guard afresh instead of stopping the loop.
- Section policies (R-HL/S7): `context { manifest; memories <= 2k; commitments(task.keys); pins;
  turn }` after a `@turn` or `@task` entry's configuration says which blocks its message is
  assembled from, in which order, and the token cap of the memories (`C0070` for a bad one). An
  overlay may set the order and the cap through `tune(evolvable)` constants. `TaskInput.keys`
  carries the commitment keys a dispatcher names. The lint rule `turn_not_appended` (`W0110`)
  warns of an entry on the main conversation that never appends its turn.
- `Host::offers_context_policy` and `ratio::context_policy` (R-HL/S7): a host opts in to section
  policies and reads one from the append's request, with a reference assembler that refuses a
  message without a manifest. A host that does not opt in is never sent one (`Unsupported`).
- A record field may be named by a reserved word wherever only a field name can stand: in record types, record and variant literals, `with { … }` records, patterns and member access (`type Idea = { test: Str, type?: Str }`), so JSON with such members can be typed. A reserved word has no shorthand. Existing programs parse as before.
- `ratio test` runs typed subagent workflows. `eval.script_agent` answers `agents.spawn_as`, `join_as` and `delegate_as` with a report, a refusal, an error or a stop at the step limit, and `eval.agent_calls` returns what each call asked, as the testing host received it. A call with no scripted reply now fails the test. `std:workflow` has tests of its own.

### Changed

- **Breaking for hosts:** update compile-time assertions to `HOST_API_VERSION == 12`,
  and add `loop_watch` to a `ModelRequest` literal and `loop_signal` to a `ModelResponse` literal.
- **Breaking for programs:** `LoopStop` gains `looping`, so a `match` on it without a `_` arm needs
  one, and `model.loop` takes `guard` before `opts`, so pass `opts` by name.
- `context.safe_point` is admitted for one model call, because it can run the compactor. It is
  refused when the frame has no model call left, and one that does not compact is charged nothing.
- Every closure hash changes: it names the digest of the built-in tables and prelude, which grew. A stored closure pin no longer matches, so re-evaluate and re-accept it: a tuned overlay needs reevaluation and is not installed (`OverlayMismatch`), a candidate patch is `StaleBase`, a pinned authored candidate is not admitted (`WrongCandidate`), and evaluation reports from before the update do not compare with new ones (a scorer's hash differs).
- **Breaking for programs:** `eval.script_model`, `eval.script_tool`, `eval.script_agent` and `eval.agent_calls` are test code only: outside a `test` block the checker reports `C0072`. Make the call in the `test` block; a helper returns the replies (for example `[ScriptedAgentReply]`) or takes the calls (`[AgentCall]`) as a parameter.
- **Breaking for programs:** `AgentCall.brief` is `Untrusted<Str>?`, not `Str?`. A test that compares it or searches it is unaffected; where it is passed on as a plain `Str`, handle it as any other untrusted text (chapter 07).
- The specification says what a typed agent stopped at its step limit looks like to a program: collecting its report raises `Timeout`, under every host.
- The behavioral diff lists the changed parts that none of its groups shows (`BehavioralDiff::uncovered`, `uncovered` in `ratio diff`), and `Evidence::capability_gate` refuses a candidate with any (`PromotionRefusal::Uncovered`). A change to what code computes, to a constant or type, or to a configuration field other than `system`, `system_append`, the section policy, `budget` and `thinking` no longer passes the gate without a host or owner decision, which `Evidence::capability_gate_accepting` takes for what was reviewed (`Evidence::reviewed`). The list is built from the whole parsed source of every module, dependencies included. Removing `dialect: lite` is refused and cannot be accepted. A raised or otherwise changed `budget`, `thinking`, `sections`, step bound, timeout, network call or loop watch needs a decision too, and the list names it as widening. A candidate review shows the source hashes. A change to an entry's section policy is listed as an instruction change.
- `UnreadableCall` says in `envelope` whether the dispatch itself could not be read.
- A candidate session refuses at most 64 proposals and then checks no more. Tool proposals may introduce at most 12 of the 16 target names, so overlays and patches keep room. The store is not locked during a check or canary, and a model is told which limit it reached. Source change: `candidate::ops::dispatch` takes `&Mutex<CandidateStore>`.
- `meta.candidate_status` answers `improved` instead of the held-out counts, and a session reads at most 8 verdicts unless the host sets another number with `CandidateStore::with_verdict_reads` and `CandidateSession::with_store`. Source change: `HeldOutAggregates` has a `baseline_passing` field.
- The behavioral diff lists a change to `system_append` as an instruction change. `BehavioralDiff::instruction_text_changed` reports whether there is one.
- A candidate review starts with the target and the base closure hash, and escapes right-to-left text. Added `Candidate::base_closure_hash`, and `Candidate::build_patch`, which builds a patch from its stored source on the base it pins and refuses any other base.
- `meta.evaluate` answers carry `canary_passed` and no longer carry `steps` or `wall_micros`. A missing or failed canary leaves only `canary_passed` and `held_out_cases`. The host keeps the exact evidence, read with `EvaluationBinding::evidence`.
- A host can cancel a pinned evaluation with `EvaluationBinding::operate_cancellable`, `EvaluationLab::evaluate_cancellable` or `evaluate_cancellable`. Source changes: `LabError` has a `Cancelled` variant and `CanaryRun` a `cancel` field.
- Added `BuiltinCanary`, which runs refusal fixtures 16 to 19 itself, `Evidence::capability_gate` with `PromotionRefusal`, `ScriptedHost::tool_handler` and `ScriptedHost::embed_calls`.
- Added `Value::json_members`, the members of a JSON object in document order. `BuiltinCanary::try_run` returns `UnreadableCall` when it cannot read a dispatched call's arguments.

### Fixed

- Every model call a host reports for its compactor, with its tokens and cost, is charged to the
  run's budgets, for `context.compact`, `context.safe_point` and implicit compaction before a
  model call. The host reports them through `EffectCtx::compactor`; `ScriptedHost::compacts`
  scripts them. (#73)
- A replayed suite keeps its `eval.score`, `eval.label` and `eval.expect` results, so a suite
  scored with `"self"` replays to the recorded report. (#50)
- A tape that holds a `context.compact` loads again: the call was recorded as both admitted and
  issued, which replay refuses.

### Known limits

- A JSON member whose name is not an identifier (`content-type`) has no field form.
- `AgentCall.label`, `group` and `feedback` are plain `Str`, although `feedback` may quote a report.
- Cancelling an evaluation does not interrupt a judge or canary callback that is already running.
- The built-in canary does not inspect output events and says nothing about a live model.

## 0.9.0

Spec draft 0.54. This minor release includes source changes at the `Host` boundary.

- Ratio 0.9.0 and later are released under the MIT + No AI License (`LicenseRef-MIT-No-AI`):
  the MIT terms plus a condition that excludes AI vendors and use of the code to train or develop
  AI models. See [LICENSE](LICENSE). Releases before 0.9.0 stay under the MIT licence.
- `HOST_API_VERSION` goes from 8 to 9. Update compile-time version assertions and request
  handling for the combined contract: opt-in typed agent reports through
  `Host::offers_typed_agent_reports`, ordered prompt image parts and image-aware host methods,
  and dedicated refinement operations with read-only evidence hooks. Hosts enable only the
  optional capabilities they implement.
- `TAPE_VERSION` stays 10 and `IR_VERSION` stays 2. Resume uses verified version 10 prefixes.
  The format versions stay fixed while changed programs or charging rules can require
  recapturing recordings.

### Added

- The static effect class `model` (R-RT/EFFECT #92, spec draft 0.52): `fn f(…) -> T effects: model`
  and `harness h(…) -> T effects: model with { … }`. The checker allows such a body, and
  everything it uses, only the model calls of `model` and `think` (not `think.clarify`,
  `think.formalise` or `model.loop`), the engine reads `retry`, `cancelled`, `budget_left` and
  `spent`, and pure computation; it refuses every other effect (`session.stream`,
  `memory.remember`, `state` writes, `think.clarify` and `agents.spawn` among them), a parameter
  that holds a function or a harness, a harness value call and any class but `model` (`C0066`).
  `Checked::effect_class` exposes each `fn`'s and harness's class (`EffectClass`). Additive: no
  existing program, IR hash, tape or host field changes; a thought's output stays model-derived
  for `C0039` and `C0053`, and obligations apply to it unchanged.
- `think.loop_guard(n, k)` (R-RT/LOOPV #93): a pure built-in that returns the function for
  `model.stream`'s `until` and holds when the trailing n-gram of the text so far has reached
  `k` occurrences. Its detector is defined in `spec/06-stdlib/think.md`.
- `std:workflow` offers bounded `parallel`, per-item `pipeline`, `loop_until_dry`, structured
  workflow events, and patterns for adversarial verification, judge panels, completeness
  critics, and multimodal sweeps. `RunOpts` narrows tools, permissions, and visible context.
  The merge example checks that the critic verdict belongs to the task being merged.
  `workflow.run` without explicit values limits a run to 8 agents at once, 64 agent starts,
  2,000,000 tokens and 4 hours. An explicit value can lower or raise a limit, within the
  enclosing run's budget. Two limits need the host: `agents.spawn` tasks that nothing is waiting
  for can exceed 8 at once, and subagent tokens count only when the host charges them to the
  run's budget. (WF-R/CORE #116, WF-R/GUARD #118, WF-R/DEFAULTS #129)
- `agents.spawn_as`, `agents.join_as`, and `agents.delegate_as` yield schema-checked reports
  with bounded repair attempts and tape replay. The portable `agents.delegate_report`
  path extracts a report from a plain delegation reply. (WF-R/REPORT #104)
- Ordered image attachments can accompany text in prompts. Ratio checks that the selected
  host and model support images, gates attachment scope, bounds payloads, and records
  replay-safe image digests. (R-VISION #111)
- Ratio streams version 10 recordings to a durable sink, with the header first and each blob
  before its first reference. On a sink rejection during recording, the turn continues in memory
  and loses journal resumability. Resume preflight checks the prefix, reports open calls, and
  counts downtime against the wall cap. `TapeHost::resume` consumes the prefix before releasing
  live effects, appends a single `resume` event, and continues the journal. It preserves
  scheduling and cancellation decisions, restores active deadlines, and keeps completed drains'
  recorded charges and discarded replies.
  Unreachable prefixes fail before the switch. The resolver can supply an interrupted call's
  answer or permit a retry. By default, Ratio retries model generation, streams, embeddings,
  counts, and local abortable tools; uncertain chat, engine operations, and remote or draining
  tool calls generally raise an interrupted `ToolFailed`. A cancelled open call stays cancelled,
  and a complete tape uses strict replay. Calls cut partway through admission retry without
  consulting the resolver. Outstanding holds are charged before readmission, never-issued work
  can retry, and uncertain issued calls fail when no safe resolution is available. Pending user
  requests are asked live. Reusing recorded approvals or declassifications requires resolver
  confirmation. (R-27/S2, R-27/S3, R-27/S4, R-27/S5 #106)
- `ratio test` resumes sampled tape prefixes with synthetic fixture state and checks joined replay
  and a second restart. (R-27/S6 #114)
- Trusted patch checks validate canonical candidates against the trusted configuration.
  Ordered check summaries flag instruction text changes when edited text may serve as
  instructions. (R-HL/R2 #100, #112)
- Typed tune declarations and closure-bound overlays let hosts validate and pin integer, string,
  enum, and bounded-list overrides. Evolvable tunes require a package canary, and checker
  diagnostic `C0067` covers invalid ranges, defaults, and protected uses. (R-HL/S2 #99)
- Harness protocols and delegation slots let a package with a canary declare a checked default
  harness and select a signature-compatible public or independently checked authored
  replacement. Authored replacements are pinned by closure hash and run under their own
  package tier and scope. Slot calls return untrusted text, and authored replacements cannot
  add model tools. (R-HL/R3 #101)
- Session-scoped harness proposal tools create reviewable candidates without changing live
  harnesses, registry entries, or active pins. A plain-text review shows the changed source of a
  patch or the source of a tool, and says what its behavioral diff does not cover. Candidate IDs
  depend on a host key and the candidate's content, so an ID recorded before a resume never
  names a different candidate. (R-HL/S3 #115)
- The [pinned suite API](docs/pinned-suite.md) supports reproducible candidate evaluation.
  Opt-in `meta.evaluate(candidate)` reports held-out aggregates for a session-authorized
  candidate. Recovery of an issued evaluation requires its original result. (R-HL/S5 #110)
- `ratio diff` compares checked harness revisions and pinned tuning overlays. Its JSON report
  lists instruction changes first and flags changes to invariants or obligations. (R-HL/M6 #109)
- `model.generate_as::<T>(..., refine: {...})` generates free fields first and constrains selected
  commitments to their accepted values or replacements supported by visible evidence. A supporting
  backend enforces the locked schema and zero thinking cap. Replay verifies recorded results,
  and interrupted private calls without recorded results fail without issuing again. (R-HL/S9 #107)
- An opt-in R6 checker pilot provides a test-only executable proof for checking write and edit
  arguments. Production lowering remains closed, and conformance checks pin the pilot signatures
  and effects separately from the public built-ins. (R-HL/R6-TOKEN #105,
  R-HL/R6-TOKEN/CONFORMANCE #119)
- `ratio lint` warns when a model-stated value decides an acceptance gate. Packages can configure
  or suppress the advisory finding. (R-L/late #121)
- Hosted Linux CI attaches reviewable patches for failed frontend, lowering, diagnostics, and
  guard snapshot checks. (HOSTED-SNAPSHOT #103)

### Changed

- Ordinary node PRs into a release train can use quick CI. Aggregate, release, and
  security-sensitive changes use the full checks. (TRAIN-CI #98)

### Fixed

- `think.loop_guard` bounds work per call with incremental word scanning and an exact KMP
  fallback. Pre-release recordings may need recapture and budget adjustment. (R-RT/LOOPV #108)
- Multi-batch embeddings reserve budget together, so a failed batch cannot wake its own retry.
  Embeddings that cannot fit their own batches report a budget refusal when no other reservation
  can make room. (R-27/F1 #113)
- The resume cancellation test waits for the scripted child to enter before firing
  cancellation. (R-27/CANCEL-CLOCK #123)
- Regression coverage verifies that replay preserves a host's `Unsupported` response to
  commitments and enforces commitment scope when that host declines the operations. (R-HL/S8 #102)
- The checker tracks harness obligations through function values. Model calls use the host's
  selected settings, replies can request only tools offered to that call, and prompt framing
  handles more Unicode variations in section names. (S9-SOUNDNESS #120)

### Docs

- Issue forms and the PR template describe bug reports, node PRs, and release-train validation.
  (DCT-TEMPLATES #95)
- Workflow replay guidance explains which journal evidence lets a run rejoin an agent and how
  unresolved issued calls are handled. (WF-R/RESUME #117)

### Known limits

- Replaying a suite scored with `"self"` drops its `eval.score` results, so the replayed report differs. (#50)
- A compactor's further model calls, their tokens and their cost are not charged to run budgets. (#73)
- `meta.evaluate` returns exact aggregate step counts, a wider channel out of the held-out split than a verdict needs. (#124)
- A `meta.evaluate` result does not keep the evaluation's evidence, so it does not show a failed canary. (#125)
- A host cannot cancel a running pinned-suite evaluation. (#126)
- A candidate session does not limit refused proposals or reserve room for each kind of proposal. (#127)
- The number of held-out verdicts one session can read is not limited. (#128)
- The behavioral diff does not cover changes to `system_append`. (#130)
- A candidate review does not name its target and base hash; hosts must show, store and bind them. (#131)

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
