The `std:workflow` fan-out helpers no longer impose a default concurrency cap of four. When a
helper's `limit` is omitted, its local bound is the number of branches or inputs; enclosing frame
and host limits still apply. An explicit helper limit narrows branch admission into the Ratio
frame. Host concurrency policy for unjoined tasks remains separate. `workflow.run` now inherits
the enclosing width when `limit` is omitted, while its total-agent and resource budgets remain in
force. `agents.map` leaves its request-local concurrency limit unset by default so the host chooses
that policy; an explicit limit still applies.

`SpawnOpts.context` remains an optional typed child-context selector. Omission preserves the
legacy eligible prefix, `Fresh` selects an empty context, and `Excerpt { transcript }` passes a
validated immutable transcript selection.
