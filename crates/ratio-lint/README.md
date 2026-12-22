# Ratio lint

`ratio lint <path>` reports checker diagnostics and adds findings about style,
unused names, suspicious patterns, and trust hygiene for packages that pass checking.
Use `ratio lint --explain W0004` for a rule’s rationale and example, or
`ratio lint --help` for the available options.

Use `@allow(lint_name)` on an item to suppress a finding there. To set levels for
a package or particular paths, put `ratio-lint.json` at the package root.
Command-line overrides (`--allow`, `--warn`, `--deny`) take precedence and accept
names or codes.

- `allow` silences the finding.
- `info` displays the finding without counting it toward `--max-warnings`.
- `warn` displays the finding and counts it toward `--max-warnings`.
- `deny` reports the finding as an error and makes lint exit with status 1.

Use `--fix --dry-run` to preview fixes when running lint on a path. `--fix` applies
safe fixes, and adding `--fix-suggested` includes suggested fixes. Review any
reported package IR hash changes if your approvals are pinned to a hash.

The table follows `ratio lint --list` in code, name, default level, analysis, fix
kind, and summary order. Rows marked `checker` are configurable checker warnings.

## Rule table

```text
W0001  naming_case           info  syntax   none  an identifier that does not follow the naming convention
W0002  missing_doc           info  syntax   none  a `pub` item with no documentation comment
W0003  needless_return       warn  syntax   safe  `return e` as the last statement of a function or harness body
W0004  bool_literal_compare  warn  syntax   safe  a comparison of a `Bool` with `true` or `false`
W0005  deep_nesting          info  syntax   none  blocks nested more than the configured depth
W0006  redundant_else        info  syntax   none  an `else` after a branch that always leaves
W0010  unused_import         warn  names    safe  an import whose name is never used
W0011  unused_binding        warn  names    none  a binding that is never read
W0012  unused_param          info  names    none  a parameter of a private function that is never read
W0013  unused_item           warn  names    none  a private item that nothing names
W0014  var_never_assigned     info  names    none  a `var` that is never assigned after its declaration
W0101  unreachable_code      warn  syntax   none  a statement after `return`, `break`, `continue` or `raise`
W0102  constant_condition    warn  syntax   none  an `if` or `while` whose condition is a constant, or a `match` on a literal
W0103  identical_branches    warn  syntax   none  both branches of an `if` are the same, or a name is compared with itself
W0105  empty_catch           warn  syntax   none  a `catch` whose handler does nothing
W0107  unbounded_loop        warn  syntax   none  a `loop` with no way out
W0109  respawn_unfinished    warn  syntax   none  an agent started again on the brief of a task that stopped unfinished
W0110  turn_not_appended     warn  types    none  an entry on the main conversation that never appends its turn
W0201  model_stated_gate     warn  derived  none  a model-stated value decides an acceptance gate
W0202  trust_reason_trivial  warn  syntax   none  a `because:` that gives no reason
W0203  unpinned_import       info  syntax   none  a `plugin:` or `user:` import with no version range
W0901  unused_suppression    warn  syntax   safe  an `@allow` argument that silenced nothing
W0902  too_many_findings     info  syntax   none  the per-file finding cap was reached
W0903  budget_spent          warn  syntax   none  the per-file work budget ran out
C0031  shadowed_binding      warn  checker  none  a `let` that shadows an earlier binding
C0039  model_guard           warn  checker  none  a condition derived from model or tool output is the only guard on an effect
C0053  model_guard           warn  checker  none  a trust site guarded only by conditions derived from model or tool output
C0063  obligation_guard      warn  checker  none  in a package with an obligation, a gate decided by a constant, a closure capturing one, or a model call
```

## Model-stated acceptance gates

`W0201` reports model-stated data that decides an acceptance gate. A computed
value can drive a gate on its own. A model-stated tiebreaker can still trigger the
rule when it helps decide the same gate.

- For returned records, the rule follows Boolean `ok`, `pass`, `passed`, and
  `accepted` fields through local `let` aliases and record spreads. It stops
  tracing a record at mutable bindings and helper-call results. It also checks
  direct reads of the scorer's `RunRecord.ok`.
- For branches, the rule recognizes direct `Accept` or `Accepted` versus `Retry`
  or `Escalate` variants of the same resolved enum, including their lowercase
  forms. A branch can choose the returned result through a local `let` alias,
  while each outcome must be a direct variant expression. A two-arm match can
  also branch on a model-stated guard with an unguarded catch-all fallback.
- For recognized built-ins, the rule checks the gate callback's result. It can
  resolve callbacks and supported containers through immutable aliases. The
  fallback to the checker's usual callback analysis treats unknown callback
  results as model-stated. For `think.best_of`, the score is an acceptance gate
  only when early stopping may take effect. An omitted `early_stop` or
  `good_enough`, literal `false` or `none` respectively, or a literal sample
  count of one or less rules it out. Other expressions may enable the gate.
  In stopping callbacks, a direct read of `Round.round` is treated as computed,
  including through a simple immutable alias of the round record. Nested
  helpers may use a summary of the whole record, including the score.

`W0903` means some lint checks for the file were incomplete. When callback
analysis exhausts its budget, lint omits `W0201` for unresolved callbacks and
keeps findings from other callbacks and decision paths in the same file. A
general lint work limit can stop later checks while retaining findings already
produced.

## Refreshing the table

When the [registry](src/registry.rs) changes, copy the updated rows from
`ratio lint --list` using a binary built from the same revision. Keep the row and
column order, including the checker entries. CI compares the table with the CLI
output in the `lint_registry` integration test.
