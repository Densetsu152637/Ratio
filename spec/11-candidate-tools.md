# Candidate proposal tools

The `meta` candidate tools create reviewable, session-scoped candidates. They never update a harness registry, active pin, or live harness. Evaluation and promotion remain separate operations and require the host's existing gates.

## Model-facing values

Overlay and patch proposals provide their hypothesis and predicted effect. The source-only tool proposal uses a host-defined hypothesis and prediction. The store tags both rationale strings as untrusted text. Render them literally after the machine-computed behavioral diff. Each must be nonempty after trimming and at most 1024 UTF-8 bytes.

`CandidateId` is a positive, session-local integer issued by the host. Ratio uses the ordinary `Int` type. IDs are lookup keys, and access is authorized through the session and frame. `CandidateStatus` is either `pending` or `evaluated { cases: Int, passing: Int }`. Only the host evaluator may record aggregate counts, exactly once for a known candidate, with `cases > 0` and `passing <= cases`.

## Tool schemas

Proposals return a `CandidateId`. The two query operations return JSON. The host binds the session and target harness. Model input cannot select a storage location or publish candidates globally.

| Tool | Input | Behavior and refusal |
| --- | --- | --- |
| `harness_knobs` | `{ name: Str }` | Returns the bounded, schema-validated knob listing for the named harness. Unknown or invalid target is refused. |
| `propose_overlay` | `{ name: Str, values: Json, hypothesis: Str, predicted_effect: Str }` | `values` is a JSON object interpreted as an overlay document against the host-resolved base version. Validate it with the existing overlay loader and schema. Store the immutable overlay and computed overlay diff as a candidate; do not activate it. |
| `propose_tool` | `{ name: Str, source: Str }` | Source is limited to 2 KiB and checked in an isolated authored registry. Store the validated candidate and closure hash. |
| `propose_patch` | `{ name: Str, ops: [{ at: Str, replace: Str }], hypothesis: Str, predicted_effect: Str }` | The host supplies the authorized base version separately. Apply R2 rules, then store the resulting source as a candidate pinned to its base closure hash. |
| `candidate_status` | `{ id: CandidateId }` | Returns `pending` or held-out aggregates for that candidate. Unknown IDs are refused; no case-level detail is returned. |

The host supplies an immutable registry snapshot and expected version for R2. The ordered `ops` list carries a source anchor `at` and replacement text `replace` for each operation. R2 checks anchor uniqueness, protected regions, and patch size.

## Candidate lifecycle and limits

Candidates are immutable and scoped to one host-managed session. Proposal failure stores nothing. A session admits at most 16 distinct target names and 32 proposals per target; exceeding either bound refuses the proposal. Candidate IDs are session-local and do not imply approval. A candidate may be inspected and evaluated, but this interface has no promotion or live-write operation.

The behavioral diff is machine-computed and precedes rationale in review output. Tool proposals are reviewed as additions against an empty package baseline, so the review includes their declared tools, effects, prompts, and budgets. Held-out status exposes aggregates only. Per-case evidence remains in the evaluator's protected store.

The host attaches a `CandidateSession` to each evaluation session and routes candidate operations from `Host::operate` through it. Its `CandidateAuthority` resolves a frame against the host's live frame records and supplies the authorized checked base and patch context.

## Conformance cases

- `S3-a-patch-rules` maps to `candidate_tools::s3_a_patch_rules_refuse_four_protected_changes` in `crates/ratio/tests/candidate_tools.rs`. It uses `fixtures/candidate_base.ratio` and checks four protected-region replacements return `CandidateError::Patch` while the compiled base closure hash stays the same. This test does not cover malformed syntax, stale bases, or widening generally.
- `S3-b-untrusted-render` maps to both `candidate_render::s3_b_untrusted_render` in `crates/ratio/tests/candidate_render.rs` and `candidate_tools::s3_b_untrusted_render_preserves_literal_text_and_leaves_published_pin_alone` in `crates/ratio/tests/candidate_tools.rs`. The renderer test checks exact output: the diff precedes rationale; markup remains literal; control and bidi characters are escaped. The candidate test uses `fixtures/candidate_base.ratio` and checks both rationale fields are flagged untrusted, their literal text follows the diff, and the published closure hash and observed harness result remain unchanged.
- `S3-c-aggregates-only` maps to `candidate_tools::s3_c_candidate_status_returns_only_held_out_aggregates` in `crates/ratio/tests/candidate_tools.rs`. It checks `pending`, then records `(cases: 10, passing: 8)` and checks exactly those two aggregate values are returned. The scripted-host test `every_s3_tool_is_candidate_only_through_the_scripted_host` additionally uses `fixtures/candidate_driver.ratio` to exercise all five meta tools and assert pending/evaluated JSON projections and unchanged published state.

These are test mappings and assertion scopes, not claims that the tests were run. The tests exercise selected properties; the requirements above remain normative beyond those assertions. In particular, the scripted-host test does not establish that every possible proposal path leaves all registry entries or active pins unchanged.
