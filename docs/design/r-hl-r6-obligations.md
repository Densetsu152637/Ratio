# R-HL/R6: obligations and invariants (design record)

Status: implemented in spec draft 0.51. Date: 2026-12-20. The design is R6 of the
harness-language programme (Imperium-Research `docs/ratio/design/harness-language.md`, section
3.2); the normative text is chapter 07, *Obligations and invariants*. It is an **obligation
check**, never a verification: it enforces that declared checks run, unswallowed, on pinned
values, before declared effects, and says nothing about what a check computes.

## Decision

| Question | Choice | Why |
| --- | --- | --- |
| Syntax | `obligation before(k \| …) requires check(args)` and `obligation dominates(effects: [k, …]) requires check(args)`, `obligation` contextual at an item's head | No new reserved word; `before`, `dominates`, `effects` and `requires` are read by their text |
| Scope | Every module and item of the declaring package, except `test` blocks and items that opt out with `@exempt(check)` | A package-level default with explicit opt-outs is cheaper than per-effect declarations; opt-outs fall under set inclusion |
| Effect kinds | A built-in's path, an engine tool's name, or an effect class | Matches the effect taxonomy the analysis already has (`Effects`, `@tool`) |
| Sites | Built-ins of the kinds, every built-in that runs a model-chosen tool, other packages' declarations that may make the kinds, harness-value calls | A model-chosen tool may be any kind; same-package declarations are checked in their own bodies |
| Dominance | A condition gate (`if`/`while` with the gate as a conjunct) or an early exit (`if not G { return / raise / break / continue }`) on the structured tree | Decidable and linear; anything else fails closed, including prompt bodies |
| Pinned arguments | Positional names, field paths of one, literals; matched by canonical text; roots `let` or parameters | Defeats the empty-diff, truncated-diff and `var` bypasses (A3) |
| Roles (fix rounds 4 and 5) | A kind may name roles on its deciding parameters (`write_file(path: file, content: change)`); otherwise, only when the counts match, the callee's deciding parameters take the pinned arguments in order (else `C0061` for a built-in or tool kind, and a fail-closed site elsewhere); each operand with a role must be its own pinned argument, a deciding operand with no role must hold no text, a non-deciding parameter (`edit_file`'s `old`) takes anything | A checked value in another role (a swap, the same value twice, `edit_file(file, change, file)`) is undominated (critic N4, N5, N6) |
| Operands (fix round 1) | Every operand of the effect is rooted at the same local as a pinned root (or is a pinned literal), unless its type holds no text | Ties the effect to the checked values: a fresh name, another parameter or literal, a loop over other calls or an escaping closure is undominated (critic D1) |
| No swallowing | A gate inside a `try` body is reported and gates nothing; a `Bool` that goes nowhere gates nothing | A4 |
| Hashes | An obligation is keyed by its module's path and canonical text (critic D3) and hashed with its check's region; an opt-out is hashed with its item's region (critic D2); an invariant is hashed by its region (the span-free tree of the declaration and every same-package declaration it reaches), ordered by text | Editing a check's helper is a weakening too; adding an unrelated item moves no hash |
| Versioning | An additive `guarantee` line per guarantee in the canonical IR | Each guarantee is in the IR and closure hash, so a changed one is a new, separately approved version; no `IR_VERSION` bump |
| Set inclusion | `ratio_check::weakenings(base, patched, package)`: every base obligation, invariant and canary kept with an identical hash; no opt-out added | RR6-O5 and the opt-out rule |
| Guard lint | `C0063` (warning, `obligation_guard`) in packages with an obligation or invariant: gates decided by a constant, a closure capturing one, or a model call (with the derived bit from the `C0039` walk) | The lint is heuristic; the canary is the backstop |
| Verdict | `Checked::verdicts`: discharged, assumed (model-call checks, model-decided gates, the canary), uncovered (undominated sites, opt-outs, unnamed watched effects) | A printed trust list, so a promotion diff can show `assumed` changes first (`assumed_changes`) |

## Rejected

- **Dataflow for the lint.** Ratio's taint tracks no implicit flow (chapter 03); control
  dependence is what decides a skip.
- **Unpinned checks** (any call of the check counts). A patch could check an empty diff.
- **Index-ordered regions.** Inserting an unrelated item would move every region's hash.
- **A typed `Checked<Args>` token** as the gate. A separate spike: whether an author can mint it
  trivially, and how it meets the guarded-effect analysis.

## Checked-token compiler pilot (R-HL/R6-TOKEN)

The `ratio-check/r6-token-pilot` feature adds checker contracts in the experimental `r6_token`
namespace. A write check returns an optional `Checked<(Untrusted<Str>, Untrusted<Str>)>`.
An edit check uses a separate token type containing three operands. Each check's signature models
a trusted issuer returning a token only on success. The corresponding effect takes only that
token, with no argument position for replacement operands. In source, a check's optional token
can be narrowed with `if let`. Neither tuples nor tokens for other effect shapes satisfy the
effect signature.

The four declarations in `ratio-check/r6-token-pilot` remain compiler contracts and
signatures. The standard tools retain their existing signatures and R6 rules. The separate
`ratio-eval/r6-token-pilot` feature provides a test-only executable proof. Test bodies can
lower the four pilot symbols while ordinary production lowering and non-test bodies continue
to refuse them. The hosted Linux workflow runs
`cargo test --locked -p ratio-eval --features r6-token-pilot --lib checked_token_tests` for
the runtime fixtures.
A trusted synthetic fixture accepts only the exact `("notes.txt", "new")` write operands or
`("notes.txt", "old", "new")` edit operands. Check calls return opaque tokens bound to their
original labelled tuple. Matching effects pass the exact operands through the ordinary
write/edit tool path. Mismatches return `None` from the check and cause no host call.

This fixture-scoped proof does not provide a general issuer, policy update, or runtime rule
for ordinary tools. It does not establish complete historical coverage. The feature is opt-in
and test-gated, with no change to production lowering or APIs.

## Experiment (RR6-O8)

`crates/ratio-check/tests/obligations.rs` marks Apparitor's refusal path (`tools.dispatch` only
when `allowed(c.name, named)`) as an obligation and applies 23 weakening patches (the critic's three
operand redirections added in fix rounds 1 and 2: dispatching every call under one gate, dispatching
another call, and `model.loop` inside the gate): deleting,
constant-folding, disjoining, negating the guard, a literal, truncating or redirecting its
arguments, dispatching in the other branch, before the loop, through a closure, through
`tools.call_tool` or `model.loop`, ignoring the result, wrapping it in a handler, rebinding the
call, a `var` list, weakening the check's body, deleting the obligation, changing its pinned
arguments, and opting the harness out. All 23 are caught by the checker or by set inclusion; the
canary does not exist yet, so none relies on it.

## Not in this node

The rule that a package with an evolvable knob or a slot must declare a canary needs those
constructs (R-HL/S2's `tune(evolvable)`, R-HL/R3's `slot`); `C0064` covers the `canary` field
itself until then. The promotion dialog and diff (HL-AI/PROMOTE, R-HL/M6) and patch rules
(R-HL/R2) consume `weakenings` and the verdict.
