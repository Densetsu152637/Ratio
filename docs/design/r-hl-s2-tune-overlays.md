# Typed tune overlays

`tune STEPS: Int in 4..=60 = 12` declares a typed constant and its admissible range.
`tune(evolvable)` makes the declaration eligible for an overlay and requires a package
`meta { canary: "suite" }`. Int ranges follow Ratio's exclusive `..` and inclusive
`..=` conventions. A Str range is a list of plain string choices. The declared default
must lie in the range. The canonical closure hash covers the range and evolvable marker.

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
Evolvable string tunables have the static type `Untrusted<Str>` at use sites. They can be
rendered as prompt data. The checker follows declaration references into invariant and obligation checks and refuses
known tune-dependent configurations, deciding guards and refusal or audited trust paths.
Tapes record the closure and overlay hashes and replay checks them
against the selected overlay. Overlay cache lookups include its hash, so an approved overlay
cannot reuse a result cached under a different pin. The Aedile and Consul conversions and H2 grid experiment
are pending.
