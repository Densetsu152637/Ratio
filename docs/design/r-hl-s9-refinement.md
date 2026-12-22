# R-HL/S9: host-attested refinement

Status: runtime contract for the S9 integration. This guide records the staged runtime path and its trust boundary; it does not claim hosted delivery, live evaluation, or completion of the remaining integration gates.

## Audience and use

Runtime and host implementers use this guide to preserve the S9 operation, model-request, and replay boundaries while completing the integration. The checked source interfaces and implementation are authoritative where a detail is more specific than this overview.

## Runtime flow

`model.generate_refined<T>` is an internal, effectful runtime path. It performs free-field generation first when there are unselected fields, then asks the trusted host to begin refinement and obtains a verified snapshot. A second, locked structured generation covers the selected fields. The runtime accepts that answer only when the host-enforced schema mechanism is `Native` or `Grammar`, the response finishes as `Finish::Done`, and there are no tool calls. The answer is decoded against the snapshot before a conditional host commit; commit success is accepted only after host receipt verification. Kept values come from the verified snapshot, while model-proposed replacements and their basis remain untrusted.

A begin is not resumed from a raw host value. The scheduler verifies the result against the exact pending operation and frame, then passes a typed `VerifiedBegin` to the machine. The machine consumes it once while the matching effect and task are parked. An out-of-order or repeated resume fails.

The refinement selector map is consumed by the runtime. It is not sent to either model stage. The runtime renderer omits prompt-authored structural auto-format sections from both stages. Instead, the free stage uses its free-field projection schema, while the locked stage uses the snapshot-specific schema. Only the locked request carries the snapshot digest, in the reserved internal model option `~refinement`; the digest binds that request and is not a new public model-request field. Ordinary generation keeps its existing request-digest behavior.

For the locked stage, `require_schema` is forced and `thinking_cap` is forced to `Some(0)`, overriding options and frame settings. The resolved model must support enforcing this cap before admission; a backend that cannot enforce it is rejected. This is a hard requirement for the locked stage, while ordinary-call thinking-cap behavior remains unchanged.

## Host and journal contract

S9 uses Host API version 9. Hosts expose dedicated, default-deny refinement operations and read-only receipt evidence. Private begin and commit operations go through `operate_refinement`; they cannot be invoked through generic host operation handling or Ratio source. The guard applies normal policy checks. On begin, it checks read and write capability for each requested key. On commit, it validates the operation wire shape and requires a nonempty write capability, but it does not derive the commit key set from the answer. The trusted host must reauthorize the exact key set from its authenticated historical snapshot before compare-and-set.

A trusted host must bind evidence to its own turn identity, the frame, the exact effect key, the operation and the full authenticated journal result. A reusable effect key by itself is not sufficient authority. The host resolves begin targets from its trusted historical snapshot and journal, and revalidates the receipt, exact keys and targets before commit compare-and-set. The atomic commit result must be durably associated with that turn and effect. A host without a durable implementation refuses the operation.

Commit revalidates the current evidence and journal authority and either applies all eligible replacements atomically or none. A replacement increments the affected key's epoch, supersedes the prior accepted decision, and records the proposed value and cited basis as untrusted. Kept keys remain untouched. Replays require historical successful receipt evidence for the exact operation; tape contents alone never establish trust. Missing or invalid receipts fail closed, including in lenient replay, with no live fallback or duplicate write.

## Durable intent for private launches

When a turn has a configured durable recorder, or staged resume has switched to a streaming sink, a private `BEGIN`, locked model generation, or `COMMIT` may launch only after its write-ahead event is accepted by that sink. If append fails or the stream is truncated at the size limit, the driver must reject a fresh private launch before invoking the host or model, even when the host has not yet invalidated the turn. After an append failure, recording may continue in memory; reaching the size limit truncates and ends recording. Ordinary activity may continue in either case, but neither condition authorizes a private launch or makes the tape resumable. Resume after sink loss still requires host rejection. Turns without a configured sink retain the existing ordinary in-memory fallback. This states the launch boundary and does not promise power-failure durability beyond the sink's own contract.

## Locked response tape record

Only a locked request identified by `~refinement` uses the stricter response record. A validated live response records the normal constrained response facts plus explicit `~finish: "stop"` and `~tool_calls: 0`. Replay requires those facts and a constrained mechanism before converting the response; it does not infer a missing finish as success. Ordinary non-S9 response records retain their existing format.

## Scope and evidence

The implementation path is represented by bridge commit `a0ae962`, task commit `c2acd3b`, and machine commit `5afe35b`. These establish digest binding and locked request construction, typed begin delivery to the model task, and one-shot machine resumption. They do not by themselves establish that every host, driver, tape, and integration gate is complete. The current gate requires the host API v9 operations, exact receipt checks, response validation on every success-to-tape path including drained cancellation, and replay refusal without fallback. Complete the R-27 cut and convergence fixtures before merge. M8 and live model evaluation remain held. No training or live-evaluation result is claimed here.

## Interrupted private operations and resume

Private `BEGIN`, locked model generation, and `COMMIT` are not safe to resolve by repeating the call after an issued or ambiguous interruption. The runtime returns a typed interrupted-refinement outcome and fails closed when it cannot prove that the private call was never issued. A call proven unissued may continue through the ordinary issue path, subject to the existing S9 gates.

Resume may replay a completed journalled result only when authoritative host journal evidence exactly matches the original operation, effect key, request digest, frame, scope, and receipt binding. A locked generation result additionally requires its exact bound historical request digest and recorded finish. A missing, incomplete, or mismatched historical result is not success: cancellation cannot supply missing evidence or cause the write to be issued again. Settlement occurs once, and volatile in-flight model state is not restored. These rules describe runtime behavior and conformance coverage; they do not promise recovery of missing responses or claim live M8 evaluation.
