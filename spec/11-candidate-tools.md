# Candidate proposal tools

The `meta` candidate tools create reviewable, session-scoped candidates. They never update a harness registry, active pin, or live harness. Evaluation and promotion remain separate operations and require the host's existing gates.

## Model-facing values

Overlay and patch proposals provide their hypothesis and predicted effect. The source-only tool proposal uses a host-defined hypothesis and prediction. The store tags both rationale strings as untrusted text. Render them after the source and the machine-computed behavioral diff, as [Review output](#review-output) describes. Each must be nonempty after trimming and at most 1024 UTF-8 bytes.

`CandidateId` is a positive integer below 2^53. Ratio uses the ordinary `Int` type. IDs are lookup keys, and access is authorized through the session and frame.

The session derives each ID from a secret key that the host supplies and from the candidate's content: its target, its change with the exact base, and its rationale. The host generates the key at random and keeps it from the model. A session that resumes from a tape starts with an empty store, while the program still holds the IDs from the recorded answers. An ID from before the interruption is then either unknown, and refused, or it names the same content proposed again under the same key. It never names a different candidate. If different content would get an ID that is already in use, the proposal is refused. An identical proposal returns the existing ID, keeps the existing evidence and counts against the proposal limit.

`CandidateStatus` is either `pending` or `evaluated { cases: Int, passing: Int }`. Only the host evaluator may record aggregate counts, exactly once for a known candidate, with `cases > 0` and `passing <= cases`.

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

Candidates are immutable and scoped to one host-managed session. Proposal failure stores nothing. A session admits at most 16 distinct target names and 32 proposals per target; exceeding either bound refuses the proposal. A candidate ID does not imply approval. A candidate may be inspected and evaluated, but this interface has no promotion or live-write operation.

Tool proposals are compared against an empty package baseline, so the behavioral diff includes their declared tools, effects, prompts, and budgets. Held-out status exposes aggregates only. Per-case evidence remains in the evaluator's protected store.

## Review output

`write_candidate` writes the review that a person reads before deciding on a proposal. Its parts come in this order:

1. For a patch, the warning `instruction text changed` when R2 raises it, then every item whose source changed, base against candidate. The source is in canonical form. The candidate keeps no comments except documentation, and the review says so.
2. For a tool, its complete source.
3. The machine-computed behavioral diff.
4. For a patch or a tool, what the behavioral diff does not cover: what functions, harnesses and tools compute, new uses of an effect or tool that the package already uses, constants, tunable defaults and type declarations, configuration other than `system`, `budget` and `thinking`, and tests.
5. The hypothesis and the predicted effect, marked untrusted.

An empty behavioral diff never reads as an unchanged candidate. For a patch or a tool, the review says that nothing changed in the areas the diff covers. An overlay can change only declared tunables and its diff lists every value that differs from the default, so an empty one means that every proposed value equals its default.

Every line of model-controlled text starts with four spaces and a mark: `|` for a new line, `>` for the continuation of a long one. Long lines are broken so that no line exceeds 78 columns. Show the review on a surface at least that wide, because a narrower one would wrap lines without a mark. Control, bidirectional, zero-width, combining, private-use and unassigned characters, blank letters and every space except U+0020 are written as `\u{...}`. Text that already contains such a sequence looks the same as an escaped character.

## Host integration

The host attaches a `CandidateSession` to each evaluation session and routes candidate operations from `Host::operate` through it. Its `CandidateAuthority` resolves a frame against the host's live frame records and supplies the authorized checked base and patch context.

## Conformance cases

The test files are in `crates/ratio/tests/` unless a path is given. They share the published harness and session authority in `candidate_support/mod.rs`.

- `S3-a-patch-rules` maps to `s3_a_patch_rules_refuse_four_protected_changes` in `candidate_tools.rs`, which checks four protected-region replacements, and to `a_refused_patch_changes_nothing` in `candidate_refusals.rs`, which checks malformed syntax, a stale base, an oversized patch and a canary refusal. Each refusal stores no candidate.
- `S3-b-untrusted-render` maps to `s3_b_untrusted_render` and its neighbours in `crates/ratio/src/candidate/render.rs`, which check exact output, escaped characters and the marks on every line, and to `s3_b_untrusted_render_preserves_literal_text_and_leaves_published_pin_alone` in `candidate_tools.rs`.
- `S3-b-review-coverage` maps to `every_s3_tool_is_candidate_only_through_the_scripted_host` in `candidate_tools.rs`. It checks the complete review text of a tool and of a patch whose behavioral diff is empty. `an_overlay_without_effect_says_which_values_were_compared` checks the overlay wording.
- `S3-c-aggregates-only` maps to `s3_c_candidate_status_returns_only_held_out_aggregates` and `every_s3_tool_is_candidate_only_through_the_scripted_host` in `candidate_tools.rs`. The second runs all five tools through a host and checks the JSON of both states.
- `S3-d-stable-ids` maps to `a_recorded_id_never_names_another_candidate_after_a_resume` in `candidate_resume.rs`, with the original key and with a new one, and to `two_sessions_do_not_share_candidates` in `candidate_refusals.rs`.
- `S3-e-refusals` maps to `candidate_refusals.rs`: refused patches, an unknown ID, a frame the host does not accept, another session's ID, the 33rd proposal for a target and the 17th target. Each check compares the stored count, the registries, the active pin and the live harness's result before and after.

These are test mappings and assertion scopes. The requirements above remain normative beyond them.
