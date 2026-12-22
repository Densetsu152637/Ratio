---
section: Added
---

- Specified session-scoped harness proposal tools that create reviewable candidates without changing live harnesses, registry entries, or active pins.
- Added a plain-text review for those candidates. It shows the changed source of a patch or
  the source of a tool, and says what its behavioral diff does not cover.
- Made candidate IDs depend on a host key and the candidate's content, so an ID recorded
  before a resume never names a different candidate.
