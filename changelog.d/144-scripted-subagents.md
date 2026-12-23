---
section: Added
---

- `ratio test` runs typed subagent workflows. `eval.script_agent` answers `agents.spawn_as`, `join_as` and `delegate_as` with a report, a refusal, an error or a stop at the step limit, and `eval.agent_calls` returns what each call asked, as the testing host received it. A call with no scripted reply now fails the test. `std:workflow` has tests of its own. `HOST_API_VERSION` and `TAPE_VERSION` do not change.
