---
section: Security
---

- **Breaking for test programs:** `eval.agent_calls()` now exposes `AgentCall.group` and
  `AgentCall.label` as optional untrusted text and `AgentCall.feedback` as a list of
  untrusted text. Repair feedback can quote an agent's report. Comparisons still work
  directly. Passing these values to a trusted text parameter requires an audited `trust`.
