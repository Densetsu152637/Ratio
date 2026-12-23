# Candidate proposal tools

The `meta` candidate tools create reviewable, session-scoped candidates. They never update a harness registry, active pin, or live harness. Evaluation and promotion remain separate operations and require the host's existing gates.

## Model-facing values

Overlay and patch proposals provide their hypothesis and predicted effect. The source-only tool proposal uses a host-defined hypothesis and prediction. The store tags both rationale strings as untrusted text. Render them after the source and the machine-computed behavioral diff, as [Review output](#review-output) describes. Each must be nonempty after trimming and at most 1024 UTF-8 bytes.

`CandidateId` is a positive integer below 2^53. Ratio uses the ordinary `Int` type. IDs are lookup keys, and access is authorized through the session and frame.

The session derives each ID from a secret key that the host supplies and from the candidate's content: its target, its change with the exact base, and its rationale. The host generates the key at random and stores it with the session's secrets. It keeps the key from the model and out of traces, tapes and logs, because anyone with the key can search for two proposals that share an ID. A session that resumes from a tape starts with an empty store, while the program still holds the IDs from the recorded answers. An ID from before the interruption is then either unknown, and refused, or it names the same content proposed again under the same key.

Within one store it is certain that an ID never names two candidates: if different content would get an ID that is already in use, the proposal is refused. Across a resume the store is empty and cannot see such a collision, so the guarantee is overwhelmingly likely instead of certain. An ID has 53 bits, so a given earlier ID and a given new candidate coincide with a probability of about 1 in 2^53.

An identical proposal returns the existing ID, keeps the existing evidence and counts against the proposal limit.

Only the host evaluator may record held-out counts, exactly once for a known candidate: `cases`, `passing` and `baseline_passing`, how many of the same cases the base passes. `cases` is positive and neither passing count exceeds it. The host and its reviewers read the exact counts. A program reads `{"status":"pending"}` or `{"status":"evaluated","improved":Bool}`, where `improved` is `passing > baseline_passing`.

## Tool schemas

Proposals return a `CandidateId`. The two query operations return JSON. The host binds the session and target harness. Model input cannot select a storage location or publish candidates globally.

| Tool | Input | Behavior and refusal |
| --- | --- | --- |
| `harness_knobs` | `{ name: Str }` | Returns the bounded, schema-validated knob listing for the named harness. Unknown or invalid target is refused. |
| `propose_overlay` | `{ name: Str, values: Json, hypothesis: Str, predicted_effect: Str }` | `values` is a JSON object interpreted as an overlay document against the host-resolved base version. Validate it with the existing overlay loader and schema. Store the immutable overlay and computed overlay diff as a candidate; do not activate it. |
| `propose_tool` | `{ name: Str, source: Str }` | Source is limited to 2 KiB and checked in an isolated authored registry. Store the validated candidate and closure hash. |
| `propose_patch` | `{ name: Str, ops: [{ at: Str, replace: Str }], hypothesis: Str, predicted_effect: Str }` | The host supplies the authorized base version separately. Apply R2 rules, then store the resulting source as a candidate pinned to its base closure hash. |
| `candidate_status` | `{ id: CandidateId }` | Returns `pending`, or `evaluated` with `improved`. Unknown IDs and verdicts beyond the session's limit are refused; no count or case-level detail is returned. |

The host supplies an immutable registry snapshot and expected version for R2. The ordered `ops` list carries a source anchor `at` and replacement text `replace` for each operation. R2 checks anchor uniqueness, protected regions, and patch size.

## Candidate lifecycle and limits

Candidates are immutable and scoped to one host-managed session. Proposal failure stores no candidate. A session admits at most 16 distinct target names and 32 proposals per target; exceeding either bound refuses the proposal. Tool proposals may introduce at most 12 of the names, so at least 4 stay available for overlays and patches of harnesses.

A session refuses at most 64 proposals. After that it refuses every proposal without checking it, which bounds repeated checks and host canaries. A refusal counts whatever its reason, a reached limit included. A proposal counts as refused from its start until it is stored, so checks that run at the same time or never finish count too. An operation that the session rejects before it reads the proposal, because the frame is not authorized or the operation is malformed, runs no check and does not count. The store is not locked during a check, and admission is decided again when the candidate is stored.

A model learns which limit it reached. For any other refused check it learns only that the proposal was refused.

These counts belong to the store, so a resumed session starts them again. A candidate ID does not imply approval. A candidate may be inspected and evaluated, but this interface has no promotion or live-write operation.

Tool proposals are compared against an empty package baseline, so the behavioral diff includes their declared tools, effects, prompts, and budgets. Per-case evidence remains in the evaluator's protected store.

## Held-out verdicts

A session that evaluates many proposals learns about the held-out split from their verdicts. Two rules bound this:

- A verdict is one bit: whether the candidate passes more held-out cases than its base. This is what the decision to keep a proposal needs.
- The host sets how many verdicts a session may read. The default is 8, and 0 allows none. The first read of each candidate's verdict counts. A pending answer and a repeated read tell the session nothing new and do not count.

Some exposure remains:

- A session still learns up to one bit about the split per verdict, so 8 bits by default. It can choose each proposal after it has read the verdicts before it, and a candidate it selects this way can fit the split better than it generalizes.
- Sessions add up. A resumed session has a new store, so the host passes on what the interrupted session had left. Separate sessions against the same split each have their own limit. The host bounds their number, or replaces the split.
- The limit covers `meta.candidate_status` only. `meta.evaluate` answers with counts and rates, so the host must bound those calls separately.
- A reviewer who tells the model about the exact counts, or acts on them where the model can see it, passes on more than a verdict.

## Review output

`write_candidate` writes the review that a person reads before deciding on a proposal. Its parts come in this order:

1. The target and the closure hash of the base. For a new tool, a statement that it has no base. Then the source hashes of the base and the candidate (see below).
2. For a patch, the warning `instruction text changed` when R2 raises it or the behavioral diff lists an instruction change, then every item whose source changed, base against candidate. The source is in canonical form. The candidate keeps no comments except documentation, and the review says so.
3. For a tool, its complete source.
4. The machine-computed behavioral diff.
5. For a patch or a tool, the limits of the behavioral diff: what functions, harnesses and tools compute, new uses of an effect or tool that the package already uses, constants, tunable defaults and type declarations, configuration other than `system`, `system_append`, the section policy, `budget` and `thinking`, and tests. Every changed part among these that the groups do not show is named in the diff's list of uncovered changes (below).
6. The hypothesis and the predicted effect, marked untrusted.

An empty behavioral diff never reads as an unchanged candidate. For a patch or a tool, the review says that nothing changed in the areas the diff covers. An overlay can change only declared tunables and its diff lists every value that differs from the default, so an empty one means that every proposed value equals its default.

`behavioral_diff` also lists, as `uncovered`, every changed part that no group shows. It is built from the parsed source of every module of both versions, dependencies included: the two syntax trees are compared whole, and only a value that a group reports for the same item is taken away (a prompt section's text, or a `system` or `system_append` value, that holds no call, pipe, type, pattern or block). Only whitespace and ordinary comments, which the tree does not hold, are left out; documentation comments, attributes, signatures, `meta` headers and type declarations are compared, and every kind of syntax node has to be written before the implementation compiles. Each entry names an item and either a configuration field or the item itself; an item of another package of the program is named with its package. Every field or bound that says what a program may do or spend (`budget`, `thinking`, `sections`, `permissions`, `limits`, `sees`, `tools`, `model`, `effort`, `context`, `attended`, `max_agents`, `commitments`, `max_steps`, timeouts, network calls, the loop watch of `model.generate_watched`) is listed even where a group reports it, and is named `widening`; everything else is named `may widen`, because which way a change goes is not worked out. The `widening` entries come first. `Evidence::capability_gate` refuses a candidate whose list is not empty (`PromotionRefusal::Uncovered`, which names the parts): the host or its owner then decides from the source. `Evidence::capability_gate_accepting` takes that decision: it is given what was reviewed (`Evidence::reviewed`: the baseline and candidate pins and the `sha256` of each version's whole parsed source), lifts only this refusal and only for that pair, and is never called on the proposer's own word. The review of a candidate shows its source hash. This is the binding of a decision to what was reviewed that *Host integration* asks for. An overlay changes only tunables, so its list is empty.

A change that takes `dialect: lite` away from a module, or adds a module that is not Lite to a package that has a Lite one, widens what the program may do. The diff names those modules (`lite_removed`), the gate refuses it (`PromotionRefusal::LiteDialectRemoved`), and no acceptance lifts that refusal.

Every line of model-controlled text starts with four spaces and a mark: `|` for a new line, `>` for the continuation of a long one. Long lines are broken so that no line exceeds 78 columns. Show the review on a surface at least that wide, because a narrower one would wrap lines without a mark. Control, bidirectional, zero-width, combining, private-use and unassigned characters, blank letters and every space except U+0020 are written as `\u{...}`. So is every character of the right-to-left scripts, because a terminal that reorders them could move a mark away from the start of its line. Text that already contains such a sequence looks the same as an escaped character.

## Host integration

The host attaches a `CandidateSession` to each evaluation session and routes candidate operations from `Host::operate` through it. Its `CandidateAuthority` resolves a frame against the host's live frame records and supplies the authorized checked base and patch context.

The host has three further duties:

- **Show** the complete output of `write_candidate`. A host that draws its own review also shows the target (`Candidate::name`) and the base (`Candidate::base_closure_hash`), because a decision applies only to that change on that base.
- **Store** the `SessionKey` with the session's secrets, never in a trace, tape or log. Store the number of verdicts read with the session, and pass the rest of the limit on when the session resumes.
- **Bind** evaluation and promotion of a patch to what was reviewed. `Candidate::build_patch` builds the package from the stored source on the pinned base. It refuses a registry whose base has another closure hash, even under the same version. Evaluate and promote only this build, and record its closure hash with the approval.

## Conformance cases

The test files are in `crates/ratio/tests/` unless a path is given. They share the published harness and session authority in `candidate_support/mod.rs`.

- `S3-a-patch-rules` maps to `s3_a_patch_rules_refuse_four_protected_changes` in `candidate_tools.rs`, which checks four protected-region replacements, and to `a_refused_patch_changes_nothing` in `candidate_refusals.rs`, which checks malformed syntax, a stale base, an oversized patch and a canary refusal. Each refusal stores no candidate.
- `S3-b-untrusted-render` maps to `s3_b_untrusted_render` and its neighbours in `crates/ratio/src/candidate/render.rs`, which check exact output, escaped characters and the marks on every line, and to `s3_b_untrusted_render_preserves_literal_text_and_leaves_published_pin_alone` in `candidate_tools.rs`. `text_a_terminal_may_reorder_is_escaped` checks right-to-left text.
- `S3-b-review-coverage` maps to `every_s3_tool_is_candidate_only_through_the_scripted_host` in `candidate_tools.rs`. It checks the complete review text, with target and base, of a tool and of a patch that changes only what no group shows. `an_overlay_without_effect_says_which_values_were_compared` checks the overlay wording. `every_configuration_field_is_covered_or_listed_as_not_covered` and `a_change_to_system_append_is_an_instruction_change` in `behavioral_diff.rs` check the configuration that the diff covers, `a_change_no_group_shows_is_listed`, `a_change_to_the_section_policy_alone_is_shown` and `a_covered_field_moved_between_configurations_is_not_hidden` there the uncovered list, and `the_gate_refuses_a_change_the_diff_does_not_show` in `suite/tests.rs` the refusal.
- `S3-c-aggregates-only` maps to `s3_c_the_host_reads_exact_counts_and_a_program_reads_one_bit` and `every_s3_tool_is_candidate_only_through_the_scripted_host` in `candidate_tools.rs`. The second runs all five tools through a host and checks the JSON of both states. `a_session_reads_a_limited_number_of_held_out_verdicts` and `the_host_sets_how_many_verdicts_a_session_reads` in `candidate_refusals.rs` check the limit.
- `S3-d-stable-ids` maps to `a_recorded_id_never_names_another_candidate_after_a_resume` in `candidate_resume.rs`, with the original key and with a new one, and to `two_sessions_do_not_share_candidates` in `candidate_refusals.rs`.
- `S3-e-refusals` maps to `candidate_refusals.rs`: refused patches, an unknown ID, a frame the host does not accept, another session's ID, the 33rd proposal for a target, the 13th tool name and the proposals after 64 refusals. Each of these compares the stored count, the registries, the active pin and the live harness's result before and after. `a_session_takes_at_most_16_targets` and `a_session_runs_at_most_64_checks_that_end_in_a_refusal` check the store itself, and `the_store_is_not_locked_during_a_check` in `crates/ratio/src/candidate/ops.rs` checks the lock.
- `S3-f-patch-build` maps to `a_patch_is_built_from_its_stored_source_on_the_base_it_pins` in `candidate_tools.rs`.

These are test mappings and assertion scopes. The requirements above remain normative beyond them.
