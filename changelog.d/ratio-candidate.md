---
section: Changed
---

- A candidate session refuses at most 64 proposals and then checks no more. Tool proposals may introduce at most 12 of the 16 target names, so overlays and patches keep room. The store is not locked during a check or canary, and a model is told which limit it reached. Source change: `candidate::ops::dispatch` takes `&Mutex<CandidateStore>`.
- `meta.candidate_status` answers `improved` instead of the held-out counts, and a session reads at most 8 verdicts unless the host sets another number with `CandidateStore::with_verdict_reads` and `CandidateSession::with_store`. Source change: `HeldOutAggregates` has a `baseline_passing` field.
- The behavioral diff lists a change to `system_append` as an instruction change. `BehavioralDiff::instruction_text_changed` reports whether there is one.
- A candidate review starts with the target and the base closure hash, and escapes right-to-left text. Added `Candidate::base_closure_hash`, and `Candidate::build_patch`, which builds a patch from its stored source on the base it pins and refuses any other base.
