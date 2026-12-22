---
section: Changed
---

`workflow.run` without explicit values now limits a run to 8 agents at once, 64 agent starts, 2,000,000 tokens and 4 hours (previously width 4, 16 starts, no token cap and 5 minutes). An explicit value can lower or raise a limit, within the enclosing run's budget. Two limits need the host: `agents.spawn` tasks that nothing is waiting for can exceed 8 at once, and subagent tokens count only when the host charges them to the run's budget.
