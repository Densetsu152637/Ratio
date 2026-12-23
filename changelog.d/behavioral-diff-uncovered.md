---
section: Changed
---

- The behavioral diff lists the changed parts that none of its groups shows (`BehavioralDiff::uncovered`, `uncovered` in `ratio diff`), and `Evidence::capability_gate` refuses a candidate with any (`PromotionRefusal::Uncovered`). A change to what code computes, to a constant or type, or to a configuration field other than `system`, `system_append`, the section policy, `budget` and `thinking` no longer passes the gate without a host or owner decision, which `Evidence::capability_gate_accepting` takes for what was reviewed (`Evidence::reviewed`). The list is built from the whole parsed source of every module, dependencies included. Removing `dialect: lite` is refused and cannot be accepted. A raised or otherwise changed `budget`, `thinking`, `sections`, step bound, timeout, network call or loop watch needs a decision too, and the list names it as widening. A candidate review shows the source hashes. A change to an entry's section policy is listed as an instruction change.
- `UnreadableCall` says in `envelope` whether the dispatch itself could not be read.
