# R-HL/S9: host-attested refinement (phase one)

Status: phase-one host contract and journal operation. This document records the implementation boundary for S9; it does not claim that source syntax, runtime wiring, or experiments are complete.

## Scope

S9 adds a typed host API for refining selected accepted decisions using visible evidence. The host supplies the bindings and evidence view. These are attestations made by trusted host code, not model-authored input. The model-facing schema and reply decoder are constrained by that snapshot. The existing S8 Store journal remains authoritative for decision identity, key, owner, kind, status, replacement history, and per-key epoch.

This phase does not add working Ratio source syntax, language checker or IR wiring, model scheduling, or measured experiment results. Those belong to a later integration phase. Existing S8 behavior and APIs remain in force.

## Host inputs and trust

Each binding names a unique field and target, associates the target with its actual journal decision key and epoch, and supplies a typed value and shape. The host must establish the correlation; text parsing cannot create typed authority. A target must be an accepted, nonsuperseded stored decision with a matching visible commitment entry. Commitment citations must likewise resolve to accepted, nonsuperseded rows. If journal taint is untrusted, the host evidence must carry explicit root acceptance; accepted status alone does not attest root acceptance.

The evidence view is prefiltered to public, visible and eligible evidence. Any untrusted item invalidates the snapshot. Evidence identifiers and keys are nonempty, control-free, and at most 128 UTF-8 bytes. A journal key may be up to 256 bytes under S8; the identifier limit does not narrow that existing key contract. Values are integer, bounded choice, ASCII identifier, or safe relative path according to their declared shape. Path atom values may be up to 4096 UTF-8 bytes; they use slash-separated nonempty components and reject `.`/`..`, controls, colon, and backslash. Limits apply to fields, values, paths, schema and reply size; errors must not expose supplied text.

Tool arguments are never lock targets. Field names and target keys must be unique, including collisions across bindings. Schema and answer validation use the same shape rules as host validation.

## Snapshot, citations, and answer

A snapshot is a read-only view of locked fields and visible evidence. It records each field's target, journal key, epoch, shape, and typed value. Its sorted citation set excludes every commitment whose key is among the snapshot's target keys. A snapshot with no eligible citation identifiers is rejected, so a replacement cannot cite evidence that the same batch changes. Choice domains require at least two distinct members so a valid replacement escape can differ from the locked value.

An answer covers exactly the locked fields. A field is either kept, preserving the snapshot's typed value, or superseded with a shape-valid replacement and a nonempty set of visible eligible citation IDs. A superseded value and its citation basis are explicitly untrusted. Replacement with the same value is rejected. No operation promotes replacement data to trusted evidence.

The schema is bounded, inline, and field-specific. It enumerates only eligible citation IDs and admits the exact scalar type for a kept field or the explicit supersession object. The decoder rejects duplicate JSON object keys at every depth, missing or extra fields, malformed types, fabricated or repeated citations, and noncanonical unsupported reply forms. Digest serialization is versioned, domain-separated, and length-delimited; it binds all fields and the complete visible evidence view, including origin and trust.

## Commit and atomicity

Commit revalidates the current host evidence view against the snapshot and rechecks journal authority, owner, accepted/nonsuperseded status, key and epoch. Any stale or changed input rejects the whole operation. All fields are validated before mutation; writes are staged so a later failure cannot partially update the journal. Each changed key receives one epoch bump, one superseded status for the prior decision, and one untrusted proposed replacement carrying the cited basis. Kept keys are untouched. The host must keep external evidence synchronized through commit and reuse the Store from which the snapshot was captured; tool evidence revisions are opaque to the Store, so synchronization is the host's responsibility.

## Deferred work and claims

This phase establishes typed contracts, schema/decode/digest behavior, and a real Store journal operation. It does not make S9 completely executable: there is no source syntax, checker/IR path, scheduler integration, or runtime model flow here. No generated data, training, benchmark, or measured quality claim is implied. The separate preregistered evaluation protocol is documentation only until run and reported with pinned artifacts and held-out custody.
