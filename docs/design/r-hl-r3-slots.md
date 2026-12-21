# Harness protocols and delegation slots

A protocol declares one named harness method. Declare a slot and call it like a harness.

```ratio
meta { canary: "verifiers" }

protocol Verifier { harness verify(input: Untrusted<Str>) -> Untrusted<Str> }
harness std_verify(input: Untrusted<Str>) -> Untrusted<Str> { input }
slot verify: protocol Verifier = std_verify

fn review(input: Untrusted<Str>) -> Untrusted<Str> { verify(input) }
```

A harness implements the method structurally when its parameter names, types and order,
and its result type match the declaration exactly. Slots require parameters without
defaults and a result whose deep untrusted type is `Untrusted<Str>`. This prevents numbers
and flags from crossing the boundary as trusted values where Ratio's existing untrusted
type conversion preserves their type. Structured verdicts need a separate taint rule.
For a slot with an authored replacement, declare text parameters as `Untrusted<Str>`
because the checker requires public authored harnesses to accept untrusted arguments.

The package must declare a non-empty canary suite in `meta`. Give the default as a local
or selectively imported harness name, or as `module.harness`. Import public protocols
by name to use them from another module.

The evaluator uses the default unless the host changes the selection before starting
a run. Call `Prepared::select_slot` on the unique prepared program with the slot and
replacement identified by package, module path and item name. The replacement must be
a public harness from the checked closure with the same signature as the default.
The selected harness runs in the normal child harness frame, using its own package
origin for the host's tier and scope checks. The caller sees an untrusted text result
regardless of which implementation runs. Use an audited conversion in user code to
admit the result to a trusted text position.

To select an authored harness, the host loads the user and authored packages
independently and calls `ratio::prepare_with_authored_slot` with the authored closure
hash the user chose. Preparation checks each load, combines their module tables,
checks again and verifies the original fingerprints. The user and authored packages
retain their source import restrictions. An authored candidate can share unchanged
dependencies with the user closure, and admission refuses candidate-only Ratio tools
that would otherwise enter the prepared program's model tool table.

The Aedile pilot, its three authored alternatives and S5 latency and quality measurements
belong to HL-PILOT/2. The experiment outcome is pending.
