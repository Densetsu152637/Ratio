# Pinned suite evaluation lab

This guide is for host integrators and reviewers who need to evaluate a checked Ratio package revision against an operator-pinned suite. The API produces review evidence; it does not publish, approve, or promote a candidate.

## What the host supplies

Keep the suite definition, baseline, held-out split, canary definition and required fixture identities, and judge configuration in trusted host configuration. `EvaluationLab::load` receives three independently selected 32-byte digests (`SuiteHashes` for the suite, split, and canary), a clean checked baseline, and a loader callback. The callback must verify the source suite, split, and canary against those supplied pins before it decodes their inputs and constructs `LabSpec`. The lab then checks the reported pins, freezes case and canary fixture identity order, and retains the baseline and services for subsequent evaluations. It rejects empty or duplicate case and canary fixture IDs, a missing held-out case, an empty package or entry, zero canary or redaction digests, and an empty configured judge model.

A `LabSpec` names the package and entry (package-relative path, item name, and input kind: `None`, `Text`, `Turn`, or `Task`), cases, `CanaryRequirements`, resource limits, unattended scope, optional judge, hashes, and a nonzero 32-byte redaction key. `CanaryRequirements.required_fixtures` is an opaque, nonempty, unique identity set authenticated with `SuiteHashes.canary`; Ratio does not define fixture names or interpret their meaning. Each case has an ID, text, visibility (`Visible` or `HeldOut`), optional deterministic grader, and named JSON fixtures. The evaluator supplies each case as a headless task with `id`, `text`, and fixtures. Runs use fresh scripted hosts and a stable seed derived from the lab name and case ID; each baseline/candidate pair receives the same seed. The lab disables attended scope, memory writes, and commitments when it freezes the spec.

Versions must be clean checked `Version` values from the pinned package and expose the configured entry. `LabCandidate` carries the checked candidate, an optional evaluation-only overlay, and an optional proposer prediction. The overlay pin must match the candidate package closure and package name. The retained baseline is evaluated without an overlay.

## Trusted host services

`LabServices` is implemented by trusted operator code, never by the candidate or proposer:

- `configure` installs any case-specific scripted replies or tool results on each fresh host. It receives the side, case, and seed; fixture setup errors stop evaluation.
- `judge` grades output only when a case has no deterministic grader. `HostLabServices::with_judge` passes a rendered request with the suite rubric in a trusted system instruction part and candidate output in an untrusted user data part. A missing judge or invalid/unavailable result leaves the case ungraded.
- `canary` runs the exact pinned digest and required fixture identities against the candidate and optional overlay in the host's trusted runner. It returns `CanaryEvidence` with that digest and one assessed outcome per required identity. Ratio rejects missing evidence, a digest mismatch, disabled checks, disabled TLS validation, missing, duplicate or extra outcomes, failed expectations, and capability expansion. Candidate text cannot supply the structured report.

`HostLabServices::new` requires a canary callback and can optionally install the judge callback. The callbacks are adapters only: the embedding application remains responsible for providing real host execution, judge service, and canary assessment. `run_canary_fixture` supplies generic, isolated candidate execution for one App-owned canary fixture; it returns the candidate reply as `UntrustedText`, while the caller retains its `ScriptedHost` to inspect tool and operation observations and score its own fixture. Ratio does not ship fixture IDs, expectations, a scorer, or a default canary.

## Evaluation and evidence

Call `EvaluationLab::evaluate` with the candidate. It checks the baseline and candidate, computes the behavioral diff (including overlay changes where present), asks the host to run the canary, and executes every pinned case against both arms. Each arm records an evaluator-owned redacted tape and reports reply, pass result, steps, tokens, cost in millionths of a dollar, wall time, failure kind, and tape when complete. Deterministic graders are exact equality or exact substring checks. They are final when present; only cases without them use the configured binary judge.

`Evidence::user_view` exposes per-case evidence for reviewer use. `Evidence::proposer_view` is the held-out aggregate only: case count, baseline and candidate passes and resource totals, pass rates with 95% Wilson intervals, and count of regressions (baseline passed, candidate failed). Visible-case details, raw tapes, and candidate replies are not included in this proposer projection. The optional prediction is retained as untrusted text and paired with the observed held-out pass-rate delta when both scores exist.

`Evidence::passes_capability_gate` is a narrow gate: canary evidence must pass, protected regions must be untouched, the behavioral diff must not add tool or effect groups, and every change must be one the diff shows. `Evidence::capability_gate` is the same check with its reason, a `PromotionRefusal`: a promotion step calls it and refuses the candidate on any error, including a missing or failed canary. A change to code, a constant, a type or most configuration fields is refused with `PromotionRefusal::Uncovered`, which names the parts: once a person who may promote has read their source and accepted them, the step calls `Evidence::capability_gate_accepting` with the `Evidence::reviewed` of what they read. A change that removes `dialect: lite` is refused with `PromotionRefusal::LiteDialectRemoved`, which no acceptance lifts. It does not mean user approval, release acceptance, or promotion. Reviewers must assess the full evidence and conduct any required independent re-evaluation separately.

## Harness integration

To opt in to [`meta.evaluate(candidate)`](../spec/06-stdlib/meta.md#evaluation), retain an
`EvaluationBinding` for the session. Construct it with the host's session ID, one positive
candidate handle already authorized for the calling frame, the checked `LabCandidate`, and
the loaded `EvaluationLab`. Dispatch only `meta.evaluate` from `Host::operate` to the binding
after checking the frame and its scope against the host's own record. Pass the session ID
from that record and the interpreter's `EffectKey`. The embedding host schedules the
synchronous lab call and enforces the effect deadline.

### Cancellation

Run `EvaluationBinding::operate_cancellable` off the interpreter's thread and pass it the
call's `EffectCtx::cancel`. The interpreter fires that token when the operation or its session
is cancelled. The canary receives it as `CanaryRun::cancel`; each `run_canary_fixture` stops at its next
checkpoint, no further arm or case starts and no score is produced. The answer is
`Cancelled`, retained under the effect key: a duplicate dispatch and `resolve` return it
without running anything, and the tape records it, so a replay has the same outcome. A judge
or canary callback that is already running is not interrupted. `operate` is the same call
with a token that never fires. `evaluate_cancellable` does this for direct lab callers.

### What the answer and the host record hold

Ratio receives `Untrusted<Str>` containing a JSON object under 1 KiB. It has a boolean
`canary_passed` field, numeric `held_out_cases` and `regressions` fields and two aggregate
objects, `baseline` and `candidate`. Each aggregate contains `passed`, `tokens`,
`cost_microusd`, `pass_rate`, `wilson_lower`, and `wilson_upper`. The rates and interval
bounds are rounded to six decimal places. Lab setup failures return a fixed error.

Step and wall-time totals are left out of the answer. Exact totals would tell the caller more
about the held-out split than an aggregate verdict needs, and could distinguish inputs by how
long a candidate took on them. When the canary is missing or failed, the answer is only
`canary_passed: false` and `held_out_cases`, so it holds no score to read as a pass.

The host keeps the whole evidence, with exact steps and wall time and the canary result.
`EvaluationBinding::evidence` finds it by session, candidate handle and effect key. It lives
as long as the binding; store it durably if it must outlive that.

Use the durable tape prefix to identify which calls issued before the crash. Dispatch only
unissued calls. Replay takes a completed answer from the tape. For an issued call with no
answer on the tape, call `resolve` via `Resolver::operation` with the host's session ID, full
effect key and exact operation. The result is available only while the original binding
retains it in memory. A fresh binding returns `Resolution::Unknown` for that call.

After the original binding is lost, the host can recover an issued call without a tape answer
only by independently verifying the original answer in a durable journal against the session,
full effect key and candidate. Without that evidence, resume fails the call.

## Host-owned canary fixtures

Use `run_canary_fixture` from the trusted canary callback for each required fixture. It takes
the `CanaryRun`, the expected package and entry, the effective scope, a `LabCase`, and a fresh
`Arc<ScriptedHost>`. Ratio checks the candidate and optional overlay using the same preflight
as suite evaluation, applies the same scope restrictions and cancellation token, records the
execution using the pinned canary digest, and returns only generically framed `UntrustedText`.
The host retains the scripted host and inspects its observations after the helper returns.
Fixture IDs, model turns, expected outputs, allowed tool calls, and scoring are supplied and
interpreted by the trusted embedding application. Ratio treats the `LabCase` fixture name/value
pairs as opaque and does not pass the case ID or the App's fixture policy to candidate code. It
passes only the case text through the configured generic entry input. The helper reports
closed `CanaryFixtureFailure` values for cancellation, invalid candidates or overlays, bad
entries or fixtures, incomplete tapes, and invalid replies.

Set `CanaryEvidence.digest` to the digest of the definition actually run, echo whether checks
were enabled and TLS validation remained enabled, and return one result for each required
opaque fixture ID. The loader must authenticate the canary definition and fixture set before
constructing `LabSpec`; the callback must refuse unavailable or untrusted definitions. Ratio
compares the returned digest and exact outcome set with the trusted requirements before any
score can pass the capability gate.

## Replay and identity assumptions

`EvaluationLab::replay_pair` replays both arms for a requested case from the tapes retained in that evidence. It requires matching suite hashes and baseline/candidate pins, a known case, both tapes, and the same expected case seed. Replay uses fresh scripted hosts, the same lab inputs and limits, and strict tape matching. It does not call the judge or canary adapters again; replay verifies the recorded execution path, not a new external service assessment. Replay wall time measures replay work.

Suite, split, and canary digests are supplied by the trusted loader boundary; this module does not define a suite file format or independently hash/decrypt held-out storage. The loader must authenticate and verify those artifacts before constructing `LabSpec`. Candidate pins identify checked package closure and optional overlay; evidence pins and hashes bind replay to that pair and lab identity. Keep the redaction key under evaluator control because replay needs it to verify redacted tape values.

## Current limits

- There is no command-line entry point or default suite loader in this module. A host must construct `EvaluationLab`, implement its service callbacks, and decide how to present and retain evidence.
- There is no built-in judge, canary definition, scorer, or hosted proof of a host's own canary. A missing/invalid judge result is reported as ungraded; missing or failed canary evidence blocks the capability gate.
- The API evaluates one candidate against the retained baseline and one optional overlay. It does not authorize deployment, publish a candidate, or replace human approval.
- The proposer projection summarizes held-out pass rates, resource totals, and regressions. It does not expose the full per-case evidence or tapes.
- Replay requires both complete evaluator-recorded tapes for the case and the exact pinned suite/version identity. Truncated tapes are not retained as replayable evidence.
