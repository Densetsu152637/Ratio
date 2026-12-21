# Trusted patch candidates

`ratio_eval::trusted_patch::propose_patch` takes an explicitly named `user:` package, its
version, and a bounded list of existing entry-module item replacements. The library prints
the modified AST canonically and loads it through an in-memory registry overlay. It checks
the result and compares the R6 guarantees before asking the host for the canary verdict.
The host owns the canary and must evaluate it in the contained candidate environment. The
returned text is a proposal for review, and the host owns persistence and approval.

A candidate's `check_summary()` yields checker notices in review order. It currently emits
`InstructionTextChanged` first when changed text may serve as instructions; unchanged
instruction text produces no such notice. `instruction_warning()` exposes the same
checker-owned message, `instruction text changed`, for existing review surfaces. The
instruction-text warning also flags changed items containing strings, so ordinary string
changes can produce the warning.

The decoded UTF-8 payload is capped at 8 KiB across the name, version, selectors and
replacements. A host transporting a serialized proposal also caps its encoded size.

The checker protects the items containing or reaching a trust site and follows their
resolved declaration dependencies transitively. An edit to a separate item can proceed.
Inline frame configurations use the same field orders as declarations. The checker keeps
the surrounding item equivalent so a configuration stays attached to the same branch and
call, and resolves names through the checked side table before accepting a constant.
The validator preserves existing deny and ask rules verbatim because shrinking the match
set of a restrictive rule can grant access. It allows adding restrictions.

`conformance/R2-patch-rules/config.tsv` covers the ordered fields. The focused patch tests
cover canonical output and rechecking, the instruction warning and summary notice,
canary and size refusals, refusal to move a helper call on a trusted input path, acceptance
of an unrelated constant edit, and a caller canary that accepts a retained `verify()` call
and refuses its removal. These tests do not establish broader validation.
