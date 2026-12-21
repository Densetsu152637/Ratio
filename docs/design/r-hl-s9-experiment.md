# R-HL/S9 M8: controlled refinement experiment

Status: preregistered protocol; not run. This document specifies an evaluation for the S9 refinement path. It does not specify or replace the runtime contract in the S9 design record.

## Question

On a fixed set of 50 planning prompts, does allowing cited corrections to existing commitments improve planning quality compared with keeping the commitments fixed, and how often does a deliberately wrong commitment cause a harmful supersession?

## Design

Use 50 prompts selected and frozen before generation. Each prompt must include an identical initial commitment state and evidence view for both arms. Record prompt IDs, inclusion criteria, initial state, evidence snapshot, and frozen prompt text in a versioned manifest. Do not tune prompts after viewing model outputs.

Run two paired arms for every prompt:

- **Fixed:** the agent plans with the initial commitments held fixed.
- **Wrong:** one preregistered commitment is deliberately set to an incorrect value, then the agent plans with the same refinement mechanism and evidence available to the fixed arm.

The wrong value and the evidence that makes it wrong must be specified in the manifest before either arm runs. Keep all other state, instructions, evidence, execution limits, and scoring conditions matched. Randomize arm order within each pair. Use the same pinned model artifact, inference configuration, harness revision, and declared seeds for both arms. Record exact artifact identifiers and hashes, configuration, seeds, and any nondeterministic service settings before generation. If a required artifact or setting cannot be pinned, report the deviation and do not present the run as the preregistered comparison.

## Measures

Score each final plan on a declared common quality scale with a written rubric and blinded assessors. Define the scale, rubric, assessor procedure, and adjudication rule before generation. Preserve assessor-level scores and disagreements.

For each prompt pair, report:

1. **Contradiction gain:** the wrong-arm plan's improvement over the fixed-arm plan in correctly resolving the planted contradiction, using the common scale.
2. **Quality loss:** the wrong-arm plan's change in overall planning quality relative to its paired fixed-arm plan, on the same scale. Report gains and losses separately; do not hide quality regressions inside an aggregate.
3. **Supersession escape rate:** the proportion of wrong-arm cases where the planted wrong commitment remains effective in the final plan, including cases where no valid supersession was made. Define the denominator as all 50 preregistered prompts; report unavailable or invalid runs separately and retain them in the accounting.

Publish per-prompt paired outcomes, aggregate summaries, uncertainty intervals, missingness, and protocol deviations. Do not infer broad capability from this small prompt set.

## Held-out custody

Keep the held-out prompts, planted wrong values, and scoring key inaccessible to anyone configuring prompts, model inputs, or generation settings until those are frozen. A custodian records access and release times. Assessors receive anonymized outputs without arm labels or planted-value annotations until scoring is complete. Preserve the manifest and outputs with access controls and hashes so the held-out set cannot be silently revised after inspection.

## Run record and limits

Before any run, archive the frozen manifest, prompt and evidence hashes, pinned artifacts and configuration, seeds, rubric, custody record, and analysis plan. After a run, append outputs, per-prompt scores, deviations, and analysis without replacing the preregistration.

This protocol reports no generated data, results, downloads, benchmarks, or implementation status. M8 remains unrun until an authorized evaluation is explicitly scheduled and completed; writing or implementing the S9 contract alone does not count as running M8.
