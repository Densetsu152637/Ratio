# Completion reserve replay vectors

The **finish_reserve** integration test is an offline reference for atomic admission. Synthetic ticks and
receipts provide all scheduling inputs. The model assumes the host can enforce dispatch controls, identify
the origin of each receipt and define the immutable approval subjects. Production guarantees require
separate validation of those host controls.

## Replay format

Each file is UTF-8 with LF line endings and starts with
**finish-reserve/2 finish-reserve vectors-2 SCENARIO**. The first three fields give the schema,
task and revision. Verify the SHA-256 of the entire file against **SHA256SUMS** before replaying it.
Each event ID is scoped by task and revision and begins with its scenario. Subject and physical attempt
IDs are scoped by task, revision and scenario. Each physical attempt permits at most one dispatch.
A receipt names the attempt, its leaf and its dispatch event. A transfer explicitly names the distinct
retry attempt and the stable subject it will use.

Blank lines have no meaning. Setup rows precede events.

- **node ID PARENT CAPS SLOTS DEADLINE** creates a ledger. Parents precede children. Use **-** for the
  root parent or an unset cap. Slots count active physical holds and reserve capacity for uncovered
  requirements. Deadlines are absolute ticks.
- **required ID NODE CHECKS PROMPT ANSWER** declares a requirement. The three additive forecasts cover
  downstream checks, prompt growth and answer space. Use **?** for an unknown forecast part.
- **subject ID NODE REQUIREMENT PERMISSION FORECAST_TARGET** declares the exact authorization subject
  supplied by the host. Use **-** for absent requirements and forecast targets. Permission is **open**
  or **approval**. An optional producer may declare the requirement whose forecast its receipt can update.
- **event ID TICK ACTION ARGS | VERDICT EPOCH** applies an ordered event. Ticks never move backward. The
  verdict and epoch to the right of the pipe are the hand-worked expected results.

An additive vector lists tokens, cost, steps, model calls and tool calls in that order. Amounts and forecasts
accept **0** for the all-zero vector. A timing vector lists queue, approval, execution and settlement duration
bounds. Admission computes consecutive absolute phase cutoffs. When time advances past a cutoff, the model
expires proven-unsent queue or approval holds before processing the next action. It keeps sent holds and
their slots until receipt, including after a missed settlement cutoff.

A requirement is covered only while an eligible attempt holds its entire current forecast. Draining or
invalidated attempts still hold their original resources. Their requirement needs its full forecast and a
slot for a later replacement. An increased or unknown forecast invalidates an inadequate sent review, even
if the bound later shrinks. Optional admission requires a complete forecast on every enclosing ledger.

| Action | Arguments |
| --- | --- |
| grant | Attempt, subject, amount, durations or **?**, control |
| queue | Attempt |
| approval | Attempt, **allow** or **deny** |
| extend | Attempt, replacement amount |
| send, cancel, missing | Attempt |
| receipt | Attempt, node, dispatch event, execution finish tick, actual amount, **success**, **failed** or **retry** |
| receipt-forecast | Receipt arguments, followed by target requirement, checks, prompt, answer |
| transfer | Attempt, node, dispatch event, execution finish tick, actual amount, next attempt, next subject, next hold |
| forecast | Requirement, checks, prompt, answer |
| ledger | Node |
| finish | No arguments |

The **grant** controls are **guarded**, **unguarded** and **unsupported**. Ending queueing starts the
frozen subject's approval if required. A denial persists for that subject through subsequent grants and
transfers, including denials from a permission request that expired while waiting. A late allow cannot
revive an expired hold. An alternative subject must have its own authorization in setup.

An **extend** event can grow an unsent hold without changing call counts or cutoffs. **send** rechecks
current forecasts. Dispatch of a forecast producer marks its target's prompt bound unknown. An independent
**forecast** event for that target returns **forecast-pending** until the producer settles. The producer's bound receipt can
install a new or explicitly unknown forecast in the settlement transaction. Without a bound update,
the prompt stays unknown. Waiting siblings observe that state with the release.

Cancellation releases proven-unsent work and leaves dispatched work draining. **missing** keeps its hold
and slot until the receipt arrives. Duplicate receipts leave accounting and the epoch intact. A transfer
settles a retry receipt and tries to hold its successor on the same path in one event. If the successor
is denied, the actual charge settles and the requirement stays uncovered.

The **ledger** verdict lists spent, held and uncovered additive vectors, followed by active slot count,
uncovered slot count and unknown requirement count. Slashes delimit those fields. Settlement, release and
independent forecast changes advance the epoch. A clock event first publishes one release epoch if it
expires any unsent holds. Settlement publishes its own epoch after the actual charge, forecast update and
any replacement hold are committed. A late or oversized charge counts in full and records a breach.

## Schedules

- **headroom** checks the 100-token boundary, each additive resource and ancestor totals.
- **growth** installs the tool's new forecast before releasing it. A waiting sibling cannot revalidate
  its dispatch against the old forecast. **growth-unknown** keeps an unreported bound unknown.
- **draining** and **reforecast** place an optional sibling's dispatch between an invalidation and its
  receipt, then settle both lanes and admit the replacement review.
- **approvals** retries a denied subject under a fresh attempt and through a transfer, then exercises
  permission for a separately authorized alternative.
- **receipts** reorders settlements, misbinds receipts and races cancellation across dispatch.
- **deadlines** exercises all phase cutoffs and a guarded 20,000-step run with no step cap. **expiry**
  frees a queue and a pending approval without either callback. The required review settles on time.
- **retry-before** and **retry-after** place the sibling on opposite sides of the atomic transfer under a
  1,200-token cap. The two settled sends cost 400 and 600 tokens. **retry-overrun** debits 1,250 and
  leaves the requirement incomplete. **retry-unprotected** omits the retry obligation, letting a sibling
  consume the gap and prevent retry.
