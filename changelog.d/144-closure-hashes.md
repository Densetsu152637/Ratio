---
section: Changed
---

- Every closure hash changes: it names the digest of the built-in tables and prelude, which grew. IR and overlay hashes do not change. A stored closure pin no longer matches, so re-evaluate and re-accept it: a tuned overlay needs reevaluation and is not installed (`OverlayMismatch`), a candidate patch is `StaleBase`, a pinned authored candidate is not admitted (`WrongCandidate`), and evaluation reports from before the update do not compare with new ones (a scorer's hash differs).
