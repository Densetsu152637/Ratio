# `std:deliberation`

Import `std:deliberation` on an embedded release that includes the package. Its pure
`assess(review, request?)` function recommends an answer disposition and, optionally, a
follow-up. The host retains responsibility for publishing answers, running required checks,
and authorizing or scheduling work.

## Prepare a review

1. Before receiving candidates, the host records the current task, input revision, event,
   checker identity and scope. Hash the authenticated input bytes as lowercase
   `sha256:<hex>`. Freeze the nonempty list of applicable assertions and independently
   retain `manifest_digest(manifest)` for this binding. An assertion ID is unique within
   its manifest. Its kind is `claim`, `protection`, `dependency` or `clarity`.
2. For each answer, the host assigns a candidate ID and captures the exact rendered UTF-8
   bytes, including whitespace. `rendered_digest(rendered)` hashes those bytes. Provide
   candidate text as `Untrusted<Str>`.
3. The host authenticates one side-effect-free checker receipt per expected assertion.
   Every receipt carries the frozen manifest digest, assertion ID, candidate ID, answer
   digest and outcome. `pass` and `fail` are conclusive. Missing, mismatched, duplicate,
   skipped and exceptional outcomes leave the assertion unknown. An extra assertion
   outside the frozen inventory cannot satisfy coverage.
4. A correction needs a host-verified `Repair` bound to the same manifest and both exact
   answers. It attests that the new answer resolves the named original failure and that
   all changed or added claims are supported, including shifts in certainty or modality.

Populate the review, the frozen digest, the checker receipts and any repair from the
trusted host path. Hashes bind content. The host authenticates provenance and retains the
original freeze. Model evaluations, votes and copied claims supply no receipts.

## Read the disposition

- `keep` selects the original when all required checks pass.
- `replace` selects the first offered correction with a verified repair of a failing
  original assertion and passing coverage on the corrected bytes. All original checks
  must have concluded. A different candidate ID with identical bytes leaves the
  original decision in place.
- `withdraw` signals a confirmed invalid dependency when no eligible correction resolves
  it. The verdict still identifies any outstanding original checks.
- `unresolved` reports an invalid manifest, incomplete coverage, ambiguity or lack of
  a verified correction. Treat `clarification-required` as a request for clarification,
  including when the original also has a confirmed invalid dependency.

The verdict carries a reason ID, the selected or affected answer's ID and digest, and
the original's still-unknown mandatory assertions. A manifest failure requires the host
to recover the original freeze before an assessment can resume.

## Consider an optional probe

Supply an optional `Probe` immediately before considering more work. `assess` evaluates
the original again before any optional decision. A suggestion requires a specific failed
assertion in a still-unresolved review, zero pending original checks, a new discriminator
confirmed by the host, and slack confirmed after reserving mandatory work. The check ID
identifies the proposed verification method. The host supplies a digest of the verified
material evidence behind that question and keeps it stable across receipt reorderings,
event changes or repeated statements.

Record the returned key at admission and include it in `attempted` on subsequent calls.
The key binds the task revision, authenticated input, scope, checker, rendered bytes,
obligation and material evidence. Fresh evidence can reopen the gap. A suggestion is
advice. The host accounts for concurrent work and rechecks permission and resources
at the point of admission.

The synthetic [input records](../../crates/ratio/tests/deliberation/inputs-v1.json) and
[golden verdicts](../../crates/ratio/tests/deliberation/verdicts-v1.json) pair by case ID,
task, revision, event and original candidate. They include the input text, observed
answer bytes, lineage and attempt IDs, receipts, and expected outputs. The golden
`input_case_digest` and `assessment_digest` use `hash.stable` over the corresponding
input case and expected assessment. IDs and digests remain stable within version 1.
