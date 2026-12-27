# Typed tune overlays

`tune STEPS: Int in 4..=60 = 12` declares a typed constant and its admissible range.
`tune(evolvable)` makes the declaration eligible for an overlay and requires a package
`meta { canary: "suite" }`. Int ranges follow Ratio's exclusive `..` and inclusive
`..=` conventions. A Str range is a list of plain string choices. A unit enum uses
a list of declared variants, such as `tune METHOD: Method in [quick, thorough] = quick`.
An overlay writes the enum variant using its JSON name. An enum range admits up to 64 choices.

A list range enumerates complete, ordered choices, such as
`tune ORDER: [Method] in [[quick], [thorough, quick]] = [quick]`. List items may be
Int, Str or unit enum variants. A list range admits up to 64 alternatives of up to 64
items apiece. A JSON array must exactly match an alternative, including item order and
multiplicity. The declared default must lie in the range. The canonical closure hash
includes the range, nominal enum identity and evolvable marker.

The host can pass a JSON document with exactly `package`, `base_closure_hash` and
`values` to `ratio::overlay::Overlay::load` with a lowered program. The loader checks the
package's closure hash, refuses duplicate keys, and checks each value against a declared
evolvable knob. `Overlay::pin` returns the closure hash and the canonical overlay hash.
Comparing pins treats a changed value as a different identity. `Overlay::rebase` reports
whether an existing overlay needs re-evaluation on the new closure or must be dropped.
The validated overlay continues to identify its original closure.

A host supplies the exact approved pin to `ApprovedOverlay::new` and runs the prepared
entry with `evaluate_with_overlay`. The evaluator binds the overlay to the entry's package
and closure, seeds the chosen constant values, and leaves metadata settings untouched.
Evolvable strings have the static type `Untrusted<Str>`, including elements of string list tunables. They can be
rendered as prompt data. The checker follows declaration references into invariant and obligation checks and refuses
known tune-dependent configurations, deciding guards and refusal or audited trust paths.

Hosts can select a compatible delegation-slot replacement before evaluation. Selection also
checks its dependencies using every effective slot target. A replacement that would put an
evolvable tune on a protected path returns `IncompatibleHarness` and leaves the previous
selection in place.

Tapes record the closure and overlay hashes and replay checks them
against the selected overlay. Overlay cache lookups include its hash, so an approved overlay
cannot reuse a result cached under a different pin. The Aedile and Consul conversions and H2 grid experiment
are pending.
