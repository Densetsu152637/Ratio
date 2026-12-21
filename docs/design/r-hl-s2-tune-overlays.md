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

This implementation exposes validation and identity. Runtime installation, prompt data
rendering, approval enforcement and tape integration are pending. The Aedile and Consul
conversions and H2 grid experiment are pending.
