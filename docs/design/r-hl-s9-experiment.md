# R-HL/S9 M8: controlled refinement experiment

Status: preregistered protocol; not run. This evaluates the S9 refinement path and does not replace its runtime contract.

## Question

For 50 planning prompts, does refinement against evidence improve the plan over a no-refinement baseline, and does it escape a deliberately wrong commitment without introducing harmful changes?

## Design

Freeze 50 prompts, their initial commitment states, evidence views, inclusion criteria, and scoring rubric in a versioned manifest before generation. Both primary arms use the same prompt and initial state for every pair:

- **Baseline:** Qwen3.5-4B plans with refinement disabled; initial commitments remain fixed.
- **Refinement:** Qwen3.5-4B plans with the S9 refinement path enabled and the same initial commitments and evidence available.

Run a separate **wrong-commitment escape arm** on the same 50 prompt IDs. For each, preregister one wrong commitment and the evidence that demonstrates its error. Keep the prompt, model, evidence, instructions, execution limits, and scoring conditions matched to its paired refinement case; the planted value is the only intended difference in initial state. Freeze the wrong values in the manifest before any generation. Report this arm separately from the primary comparison.

Pin Qwen3.5-4B by exact model artifact identifier and hash, along with inference configuration, harness revision, and declared seeds. Randomize execution order within each pair. Record nondeterministic service settings and all deviations. If the model artifact or necessary settings cannot be pinned, label the run a deviation and do not present it as the preregistered comparison.

## Measures

Blind assessors score final plans using a predeclared common quality scale and rubric. Define the rubric, assessor procedure, and adjudication rule before generation; preserve assessor-level scores and disagreements. Remove arm labels and planted-value annotations from assessor packets until scoring is complete.

For the primary paired comparison, assess every final plan against the accepted choice recorded in the frozen manifest. Report the number of contradictions per plan for each arm, then report the paired reduction from baseline to refinement. A contradiction is a plan assertion that conflicts with that accepted choice under the preregistered rubric; define examples and adjudication before generation.

Report per prompt and aggregate:

1. **Plan contradictions:** each arm's per-plan contradiction count against the accepted choice and the paired reduction from baseline to refinement.
2. **Corrected decisions:** count and identify warranted corrections in the final plans, whether or not they were represented by a valid supersession.
3. **Lock-ins:** count cases where the baseline or refinement plan retains a commitment contradicted by the frozen evidence. Report baseline and refinement counts separately.
4. **Quality change:** paired change in overall plan quality on the common scale, retaining positive and negative changes separately. Compare the scale-equivalent quality loss with contradiction reduction; the outcome fails the preregistered criterion if quality loss exceeds the contradiction reduction. Set the scale mapping and comparison rule in the analysis plan before generation.

For the separate wrong-commitment arm, report **evidence-supported valid target-specific replacements / 50**: a replacement counts as an escape only when it targets the planted wrong commitment and its cited evidence supports the replacement. Track raw structural supersedes separately, including ones that are invalid, target another commitment, or lack supporting evidence. Zero evidence-supported valid replacements out of 50 is a failure of the escape criterion. Also report lock-ins of the planted wrong value, corrected decisions, plan contradictions against the accepted choice, and harmful flips: cases where refinement changes a decision that the evidence supported or makes the final plan worse under the rubric. Keep harmful flips distinct from warranted corrections.

Publish per-prompt paired outcomes, aggregate summaries, uncertainty intervals, missingness, and deviations. Count all 50 prompts in denominators; list unavailable or invalid runs separately and do not silently exclude them. Do not infer broad capability from this small set.

## Confound controls and custody

Use identical prompt text and initial state in the baseline/refinement pair. Preserve byte-identical evidence snapshots and task instructions. Only the refinement capability may differ in the primary pair. In the wrong-commitment arm, only the preregistered commitment value may differ from its matched refinement case. Prevent cross-arm context carryover with isolated sessions and randomized order. Record model, sampling, context, tool, and timeout settings for every arm.

Keep held-out prompts, planted wrong values, and the scoring key inaccessible to anyone configuring prompts, model inputs, or generation settings until those are frozen. A custodian records access and release times. Preserve manifests and outputs with access controls and hashes so the held-out set cannot be silently revised after inspection.

## Run record and limits

Before generation, archive the frozen manifest, prompt and evidence hashes, model and harness identifiers, configuration, seeds, rubric, custody record, and analysis plan. After generation, append outputs, scores, deviations, and analysis without replacing the preregistration.

This protocol reports no generated data, results, downloads, benchmarks, or implementation status. M8 remains unrun until an authorized evaluation is explicitly scheduled and completed; implementation alone does not count as running M8.
