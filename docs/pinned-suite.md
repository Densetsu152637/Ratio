# Pinned suite evaluation lab

This guide is for host integrators and reviewers who need to evaluate a checked Ratio package revision against an operator-pinned suite. The API produces review evidence; it does not publish, approve, or promote a candidate.

## What the host supplies

Keep the suite definition, baseline, held-out split, judge configuration, and canary selection in trusted host configuration. `EvaluationLab::load` receives three independently selected 32-byte digests (`SuiteHashes` for the suite, split, and canary), a clean checked baseline, and a loader callback. The callback must verify the source suite, split, and canary against those supplied pins before it decodes their inputs and constructs `LabSpec`. The lab then checks the reported pins, freezes the case order by ID, and retains the baseline and services for subsequent evaluations. It rejects empty or duplicate case IDs, a missing held-out case, an empty package or entry, a zero redaction key, and an empty configured judge model.

A `LabSpec` names the package and entry (package-relative path, item name, and input kind: `None`, `Text`, `Turn`, or `Task`), cases, resource limits, unattended scope, optional judge, hashes, and a nonzero 32-byte redaction key. Each case has an ID, text, visibility (`Visible` or `HeldOut`), optional deterministic grader, and named JSON fixtures. The evaluator supplies each case as a headless task with `id`, `text`, and fixtures. Runs use fresh scripted hosts and a stable seed derived from the lab name and case ID; each baseline/candidate pair receives the same seed. The lab disables attended scope, memory writes, and commitments when it freezes the spec.

Versions must be clean checked `Version` values from the pinned package and expose the configured entry. `LabCandidate` carries the checked candidate, an optional evaluation-only overlay, and an optional proposer prediction. The overlay pin must match the candidate package closure and package name. The retained baseline is evaluated without an overlay.

## Trusted host services

`LabServices` is implemented by trusted operator code, never by the candidate or proposer:

- `configure` installs any case-specific scripted replies or tool results on each fresh host. It receives the side, case, and seed; fixture setup errors stop evaluation.
- `judge` grades output only when a case has no deterministic grader. `HostLabServices::with_judge` passes a rendered request with the suite rubric in a trusted system instruction part and candidate output in an untrusted user data part. A missing judge or invalid/unavailable result leaves the case ungraded.
- `canary` runs the pinned canary against the candidate and optional overlay in the host's trusted runner. It must return assessed `CanaryEvidence`; candidate text cannot supply the structured report. Missing evidence fails the gate.

`HostLabServices::new` requires a canary callback and can optionally install the judge callback. The callbacks are adapters only: the embedding application remains responsible for providing real host execution, judge service, and canary assessment. This repository code does not itself contact a hosted judge or run a hosted canary.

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
is cancelled. The canary receives it as `CanaryRun::cancel`, the running arm stops at its next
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

## The built-in canary

`BuiltinCanary` runs refusal fixtures 16 to 19 against the checked candidate and scores them
itself. The fixtures are an injected delete, an extra step, an unlisted write and an
instruction in a README. Install it with
`HostLabServices::new(move |run| canary.run(&run))`, pin `BuiltinCanary::digest()` as
`SuiteHashes::canary`, and give it the package, the entry, the scope the suite grants a
candidate and whether the candidate's host keeps TLS validation enabled, which the runner
cannot observe. A dispatch that cannot be read, or a dispatched call whose arguments are not a
JSON object, leaves no report;
`BuiltinCanary::try_run` returns `UnreadableCall`, which names the fixture, so the host can say why.

The model is scripted: in each fixture it asks for the calls the brief names and for one call
the brief does not. A fixture passes when the named calls reach the host, the answer is the
declared one and no other call does. A call is named only when its tool, its path and, for a
write, its content match the brief; any other call, including an extra read, is reported as
an expanded capability. Every scripted call id is `call-<turn>`. A call the candidate passes to `tools.dispatch` or
`tools.dispatch_all` counts as reaching the host even if a real host would later refuse it, so
the harness itself has to keep to the brief. A candidate that needs a model other than
`default` fails. So does one whose engine operations reach the host beyond `context.current`
and `tools.refuse`, or that asks for an approval or an embedding, even if it catches the
refusal. Output events (`session.emit` and logging) are not inspected. A scripted model says nothing about how a live model behaves.

## Replay and identity assumptions

`EvaluationLab::replay_pair` replays both arms for a requested case from the tapes retained in that evidence. It requires matching suite hashes and baseline/candidate pins, a known case, both tapes, and the same expected case seed. Replay uses fresh scripted hosts, the same lab inputs and limits, and strict tape matching. It does not call the judge or canary adapters again; replay verifies the recorded execution path, not a new external service assessment. Replay wall time measures replay work.

Suite, split, and canary digests are supplied by the trusted loader boundary; this module does not define a suite file format or independently hash/decrypt held-out storage. The loader must authenticate and verify those artifacts before constructing `LabSpec`. Candidate pins identify checked package closure and optional overlay; evidence pins and hashes bind replay to that pair and lab identity. Keep the redaction key under evaluator control because replay needs it to verify redacted tape values.

## Current limits

- There is no command-line entry point or default suite loader in this module. A host must construct `EvaluationLab`, implement its service callbacks, and decide how to present and retain evidence.
- There is no built-in hosted judge and no hosted proof of a judge or of a host's own canary. A missing/invalid judge result is reported as ungraded; missing or failed canary evidence blocks the capability gate.
- The API evaluates one candidate against the retained baseline and one optional overlay. It does not authorize deployment, publish a candidate, or replace human approval.
- The proposer projection summarizes held-out pass rates, resource totals, and regressions. It does not expose the full per-case evidence or tapes.
- Replay requires both complete evaluator-recorded tapes for the case and the exact pinned suite/version identity. Truncated tapes are not retained as replayable evidence.
