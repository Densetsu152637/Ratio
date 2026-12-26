# Completion reserve replay vectors

The **finish_reserve** integration test is an offline reference for atomic admission. Synthetic ticks and
receipts provide all scheduling inputs. The model assumes the host can enforce dispatch controls and identify
the origin of each receipt. Production guarantees require separate validation of those host controls.

## Replay format

Each file is UTF-8 with LF line endings and starts with
**finish-reserve/1 finish-reserve vectors-1 SCENARIO**. The first three fields give the schema,
task and revision. Verify the SHA-256 of the entire file against **SHA256SUMS** before replaying it.
The digest identifies content and the header binds it to the intended scenario.
Each event ID is scoped by task and revision and begins with its scenario. A physical attempt ID is
scoped by task, revision and scenario. Each attempt owns one immutable path and permits at most one
dispatch. A receipt names the attempt, its leaf and its dispatch event. A transfer explicitly names
the distinct retry attempt and the requirement it takes over.

Blank lines have no meaning. Setup rows precede events.

- **node ID PARENT CAPS SLOTS DEADLINE** creates a ledger. Parents precede children. Use **-** for the
  root parent or an unset cap. Slots count concurrent holds and the slot reserved for each uncovered
  requirement. Deadlines are absolute ticks.
- **required ID NODE CHECKS PROMPT ANSWER** declares a requirement. The three additive forecasts cover
  downstream checks, prompt growth and answer space. Use **?** for an unknown forecast part.
- **event ID TICK ACTION ARGS | VERDICT EPOCH** applies one atomic event. Ticks never move backward. The
  checked-in verdict and epoch to the right of the pipe are the hand-worked expected results.

An additive vector lists tokens, cost, steps, model calls and tool calls in that order. Amounts and forecasts
accept **0** for the all-zero vector. A timing vector lists queue, approval, execution and settlement duration
bounds. The reference computes consecutive absolute phase cutoffs at admission. A complete forecast is
needed for optional work across every enclosing ledger. Each requirement without a hold keeps one capacity slot.
Holding a requirement converts its forecast once. New forecast above the hold stays uncovered. A receipt
cannot satisfy a requirement when its current forecast is unknown or exceeds its hold. Failed, denied,
cancelled or overrun work cannot satisfy it.

| Action | Arguments |
| --- | --- |
| grant | Attempt, node, requirement or **-**, amount, durations or **?**, control, permission |
| queue | Attempt |
| approval | Attempt, **allow** or **deny** |
| extend | Attempt, replacement amount |
| send, cancel, missing | Attempt |
| receipt | Attempt, node, dispatch event, execution finish tick, actual amount, **success**, **failed** or **retry** |
| transfer | Attempt, node, dispatch event, execution finish tick, actual amount, next attempt, requirement, next hold |
| forecast | Requirement, checks, prompt, answer |
| ledger | Node |
| finish | No arguments |

The **grant** controls are **guarded**, **unguarded** and **unsupported**. Permission is **open** or
**approval**. The **queue** action marks the end of queueing. **extend** can grow an unsent hold without
changing its call counts or cutoffs. **send** rechecks current forecasts before dispatch. **cancel** releases
work proven unsent and leaves dispatched work draining. **missing** retains the hold and slot until the
receipt arrives. Duplicate receipts leave all accounting and the epoch intact. A transfer settles a retry
receipt and tries to hold its successor on the same path in one event. If the successor is denied, the
actual charge still settles and the requirement stays uncovered.

The **ledger** verdict lists spent, held and uncovered additive vectors, followed by active slot count,
uncovered slot count and unknown requirement count. Slashes delimit those fields. The release epoch changes
after settlement, release or a forecast change. A transfer updates the epoch once after both account changes,
so a sibling cannot observe a gap. A late or oversized charge still counts in full and records a breach.

## Schedules

- **headroom** checks the 100-token boundary and each additive resource. The root and intermediate
  balances reconcile independently through a required review.
- **growth** shows a tool result changing the forecast during pending approval. It covers a denied extension,
  an unknown prompt bound, dispatch revalidation, an approval denial and a cancelled mandatory review.
- **reforecast** grows a requirement while its review is in flight. The hold covers its original bound and
  extra forecast stays protected.
- **receipts** reorders sibling settlements, misbinds receipts, repeats valid receipts and races cancellation
  on both sides of dispatch.
- **deadlines** exercises all phase cutoffs and a guarded 20,000-step run with no step cap.
- **retry-before** and **retry-after** place the sibling on opposite sides of the atomic transfer under a
  1,200-token cap. The two settled sends cost 400 and 600 tokens.
- **retry-overrun** records a 1,250-token actual total and leaves the requirement incomplete.
- **retry-unprotected** omits the retry obligation. A sibling can take the gap and prevent the retry, so the
  two positive schedules distinguish a protected reserve from ordinary settlement.
