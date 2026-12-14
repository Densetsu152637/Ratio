# Design record: resume by replay (stage 27, roadmap node R-27)

Status: proposed, for review before implementation. Base: `origin/main` at `df01b4f` (0.7.0, tape
version 9, host API 5). This record is a design note, not specification: the specification
changes it calls for are listed under [Specification changes](#specification-changes) and land
with the implementation slices.

## Problem

Chapter 01 (*Daemon restart mid-turn*) says a turn cut off by a daemon restart is reported
failed, and that a later stage may instead **resume by replay**: re-run the entry with the
recorded tape until the tape runs out, which rebuilds the interpreter state, then continue live.
Chapter 10 lists it as optional stage 27, owned by both repositories. Its test: after a daemon
restart mid-turn, the resumed turn makes no duplicate tool calls.

Today's replay (`crates/ratio-eval/src/tape/mod.rs`) assumes a **complete** tape:

- `load` accepts a tape without its `end` line, but `verify` refuses one whose admissions are not
  all completed ("admitted but never completed"), whose admitted calls lack an answer or an
  outcome, whose re-parented drains lack an outcome, or whose cache producers or waits are still
  open (`control::graph::Verifier::end`).
- A recording is held in memory and written whole by `TapeHost::tape()` at the end of the turn,
  with every blob before every other line. Nothing reaches the journal while the turn runs.
- In replay, an effect without an entry is a divergence (or, in lenient mode, a live call), and
  every scheduling query whose answer the tape lacks is a divergence.
- Only model, stream, chat, embed and tool calls are admitted (`Admit` events). An operation
  (`Call::Op`: memory, session, agents, context and the other host built-ins) leaves no trace on
  the tape until it has answered.

## Requirements

1. **R1, no duplicate effects.** An effect that may have run before the cut is never run again
   unless running it again is known to be harmless (no external side effect) or the host vouches
   that it never started (or that re-running it is wanted).
2. **R2, exact state.** The interpreter state at the switch to live is one the original run could
   have reached; any divergence from the tape fails the resume, and a failed resume behaves as
   today (the turn is reported failed) without having issued any live effect.
3. **R3, limits hold across the join (T13).** Every budget cap holds for the real spend of the
   whole turn: what the prefix charged, what interrupted calls may have spent, and what the
   continuation charges. A crafted or damaged tape cannot lift a cap.
4. **R4, the user's answers are never taken from a tape** (chapter 01, *Tape storage*).
5. **R5, the joined tape is a tape.** The prefix plus the continuation is a valid tape that a
   later full replay (rewind, branch, evaluation) replays and verifies like any other, and that a
   second restart can resume again.
6. **R6, compatibility.** Tape versions 8 and 9 still read and replay; the host API does not change
   (`HOST_API_VERSION` stays 5); no language change.

Non-goals: snapshotting the interpreter heap (chapter 01 rules it out); resuming harness agents
inside a turn (they are ephemeral and not resumable, chapter 01); keeping host resources alive
across a restart (background commands, browser sessions: see [Risks](#risks-and-limitations)).

## Decision summary

| Question | Decision |
| --- | --- |
| How replay hands over to live | A **barrier**: the resumed run answers from the tape, and every effect the tape cannot answer waits, until every entry and write-ahead record of the prefix has been reached; then the run switches to live once, for good. A run that cannot reach the whole prefix diverges and issues nothing live. |
| In-flight effects at the cut | Ratio knows them exactly from **write-ahead records** (`admit`, and a new `issue` event before every taped operation). Each is resolved once, when the replay reaches it: the host's resolver may give the answer from its journal, or vouch that it may be issued again; otherwise Ratio's per-class default applies (re-issue model calls and local `abort`-class tools; fail every other with `ToolFailed`, `data.interrupted: true`). |
| Valid truncated tape vs corrupt | A **prefix** passes every per-event check `verify` makes today; only the end-of-tape completeness checks are lifted, and what they would have refused becomes the open set. Anything else (a gap, a missing blob, an entry without its write-ahead record, a `truncated` marker, a ledger mismatch) is corrupt and refused. |
| The switch API | A new constructor, `TapeHost::resume(inner, prefix, ResumeOptions, sink, resolver)`, not a `ReplayOptions` flag and not a `Host` method. |
| Appending the tape | A new `TapeSink`: in record and resumed modes every tape line reaches the sink in recorded order, and the write-ahead line of an effect is accepted by the sink before the host call starts. The continuation's lines go to the same sink, numbered after the prefix. |
| Tape version | **10**: adds the events `issue`, `resume` and `interrupted` and the cancellation outcome `interrupted`. `READS_TAPE_VERSIONS` becomes `[8, 9, 10]`; only version 10 prefixes can be resumed. |
| T13 across the join | Interrupted calls are charged **everything they held**, as `unacknowledged` cancellations are today; a re-issued call is admitted afresh against the ledgers the prefix rebuilt. `verify` checks both on the tape alone. |
| Approvals and `declassify` | Asked live again in the replayed prefix, as chapter 01 already requires of every replay; never taken from the tape or the resolver. A different answer diverges and fails the resume (fail-closed). |
| Clock | Wall-clock readings before the cut come from the tape, later ones are live (the downtime shows). Budgets and deadlines count **running time**: the `wall` budget is measured from a start shifted by the host-measured elapsed running time at the cut; `with timeout` scopes entered before the cut restart at the switch. |
| Scope | R-27 is the Ratio library half only. The journal sink, effect keys on Imperium's journal events, the resolver, the elapsed measurement, restart detection and the end-to-end restart tests are RH-16. |

## Alternatives considered

**A. Barrier replay (chosen).** Replay first, then live, with a single switch once the prefix is
exhausted. Divergence is detectable (the prefix is reachable or it is not), nothing live happens
on a diverged run, and the joined tape is a plain sequence: prefix, then `resume`, then
continuation.

**B. Per-effect fall-through** (what `ReplayOptions::lenient` does: an effect without an entry goes
live). Rejected. A replay that diverged, for instance because a re-asked approval was answered
differently, would act live on the diverged path while prefix entries stay unconsumed; the
divergence could not be told from a legitimate cut, so R2 fails, and live effects could interleave
with replayed ones in an order the original run never had.

**C. Snapshot the interpreter heap.** Rejected by chapter 01: the heap cannot be journalled
cheaply or safely; tape replay (R3 of chapter 01) is the mechanism the stage names.

**D. Re-run the turn live from the start.** Rejected: it repeats every effect, which the stage
test forbids.

For in-flight effects: **always re-issue** (rejected: duplicates writes, commands and remote
calls); **always fail** (rejected: needlessly fails model calls and read-only tools, which are the
bulk of in-flight calls); **ask the user inside Ratio** (rejected: Ratio has no user interface and
unattended sessions have no user; the resolver lets the host ask if the owner wants it, see
[OD2](#owner-decisions)).

For the switch API: a **`ReplayOptions::resume` flag** (rejected: `ReplayOptions` is `Copy` and
`Default`, has no place for a sink, resolver or elapsed time, and resume must not combine with
`lenient`); a **`Host` trait method** for interrupted effects (rejected: it would bump
`HOST_API_VERSION`, which R-1.0 freezes, for a concern that exists only at a restart).

For time: **count the downtime** (rejected as default: a machine asleep overnight would fail
every resumed turn on its `wall` budget, defeating the stage; see [OD3](#owner-decisions));
**record every timeout scope's entry time** (rejected for now: another event per scope for a soft,
program-level limit; the `wall` cap, the hard limit, stays exact without it).

## Design

### Write-ahead records and the open set

An effect is **issued** when its host call starts. For resume to know which effects may have run,
every effect that can have a side effect must leave a durable line before it is issued:

- model, stream, chat, embed and tool calls already do: their `admit` event (one per reservation,
  `key~i` for the further tool calls of one effect) is recorded at admission, before the call;
- **new:** every taped operation (`Call::Op` whose built-in is not answered by the user, that is
  every `operate` the tape records) records `{"seq":n,"ev":"issue","key":"<key>"}` immediately
  before the host call. Approvals and `session.ask` are not taped and record nothing; a program's
  `model.count_tokens` has no side effect and records nothing.

With the sink contract below, at any cut the **open set** of a prefix is computed from the tape
alone:

- an **open call**: a key with an `admit` or `issue` event and neither an entry nor an `ended`
  event (including a key whose `complete` was recorded but whose entry was not: the cut fell
  between the two lines, `driver.rs` records `complete` before the entry);
- among open calls, a **cancelled** one is a key whose branch, or an enclosing branch, has a
  `cancel` point, or whose call was re-parented as an outstanding drain; every other open call is
  **live**.

Live open calls need an answer for the program; cancelled ones need only an outcome.

### The sink

```rust
/// Where a recording's lines go as they are made (the session journal in Imperium).
pub trait TapeSink: Send + Sync {
    /// One tape line, without its newline. Returns once the line will survive a restart of
    /// the calling process; Ratio starts no host call whose write-ahead line it has not had
    /// accepted.
    ///
    /// # Errors
    ///
    /// The line could not be stored: the recording goes on in memory, sends nothing more to
    /// the sink, and the turn is no longer resumable.
    fn append(&self, line: &str) -> Result<(), TapeError>;
}

impl TapeHost {
    /// Records the turn `inner` answers, sending each line to `sink` as it is made.
    pub fn record_to(inner: Arc<dyn Host>, opts: RecordOptions, sink: Arc<dyn TapeSink>) -> TapeHost;
    /// Whether the lines sent so far form a resumable prefix: the sink accepted every line and
    /// the recording did not stop at its size limit.
    pub fn resumable(&self) -> bool;
}
```

Rules:

- The header line is sent first (at `turn_start`), then every line in the order it is recorded.
- A blob line is sent when its body is first stored, so it precedes the first entry naming it
  (`load` already accepts blobs anywhere; `tape()` keeps writing them first for whole tapes).
- `push_line` sends synchronously, so an `admit` or `issue` line is accepted before the driver
  calls the host. The driver must record the write-ahead line before it creates the host future,
  which is the order today for `admit`; `issue` is placed the same way.
- A sink error or reaching the size limit makes `resumable()` false; the turn continues exactly
  as today. A host with an unresumable turn reports a restart as today (turn failed).
- `RecordOptions` stays `Copy`; the sink is a constructor argument, so the change is additive.

Durability level is the sink's: process-crash durability (the line is in the operating system)
satisfies R1 for daemon restarts. Whether Imperium also syncs to disk, for power loss, is RH-16's
call; a lost tail after power loss would turn issued calls into never-issued ones and so risk a
duplicate.

### Version 10 tape format

Additions, all on the turn sequence (numbered `seq` like every event):

```text
{"seq":n,"ev":"issue","key":"<key>"}                       before a taped operation's host call
{"seq":n,"ev":"resume"}                                    the join: every later line is the continuation
{"seq":n,"ev":"interrupted","key":"<key>","how":"answered"|"failed"|"reissued"}
{"seq":n,"ev":"ended","key":"<key>","outcome":"interrupted"}   a cancelled open call's outcome
```

Load and verify rules (complete tapes and prefixes alike):

- `issue`: the key has the shape of an effect key of a known frame (`in_frame`), is issued at most
  once, and has no `admit`.
- **Write-ahead check (version 10 only):** every entry whose request digest is not `cache` has an
  `admit` (for its base key) or an `issue`. An entry without one was recorded without its
  write-ahead line and the tape is corrupt.
- `resume`: may occur more than once (a resumed turn can be cut again). `interrupted` and the
  `interrupted` outcome are accepted only after a `resume`, only for a key open at that `resume`
  (computed by the same open-set rule over the events before it), and at most once per key.
- **Charging:** at an `interrupted` event or an `interrupted` outcome, each reservation of the key
  still held must be completed by a `complete` event charging exactly what it held, after that
  event and before the key's entry or its second `admit` (Ratio writes them in one step, so they
  are adjacent in practice; verify does not rely on it). A reservation already completed before the cut is not charged
  again. So an interrupted call is charged all it reserved, whatever the host reported, as an
  `unacknowledged` cancellation is.
- **Re-admission:** after `interrupted ... "how":"reissued"` (and its completions), the key may be
  admitted again, once; every other second `admit` of a key is still refused.
- `how: "answered"` and `how: "failed"` require the key's entry to exist; `"failed"` requires an
  error entry of kind `ToolFailed` whose data has `interrupted: true`. `reissued` requires the
  entry to come from the re-issued call (it is the only entry for the key, so this needs no extra
  field). The `interrupted` outcome requires no entry, like `withdrawn`.

Version handling: `TAPE_VERSION` becomes 10 and `READS_TAPE_VERSIONS` `[8, 9, 10]`. A new
`RESUMES_TAPE_VERSIONS: [u32; 1] = [10]`: a version 8 or 9 prefix has no `issue` lines, so an
interrupted operation could not be told from one never issued, and `TapeHost::resume` refuses it
by its version. A version 9 reader refuses a version 10 tape by its version, as today.

### Prefix verification (valid truncated vs corrupt)

`verify` gains a mode: `Complete` (today's checks plus the version 10 rules) and `Prefix`.

A **valid prefix** is a tape text with:

- a header of a version in `RESUMES_TAPE_VERSIONS` and the library's `IR_VERSION`;
- no `{"truncated":true}` line (a recording that stopped at its size limit is missing lines in
  its middle, so it is not a prefix of the run);
- no `end` line (a tape with one is complete: `resume` replays it as a whole and the reply comes
  from the replay; nothing goes live);
- whole lines only (the host drops a torn final journal record before it hands the prefix over;
  Ratio refuses any line that does not parse);
- and every check `verify` makes per event today, unchanged: gapless numbering, ledgers rebuilt
  from frame, cap, admit, refuse and complete events, readings, fits, selects, the cache model's
  per-event rules, step totals against their caps (a running sum stays within a cap if the final
  one does), cancellation outcomes against entries, streams, blob digests, missing blobs, the
  write-ahead check.

What `Prefix` mode lifts are exactly the end-of-tape checks, which are about the turn having
finished:

| Check in `Complete` mode | In `Prefix` mode |
| --- | --- |
| no admission left held | held admissions are open calls |
| every `admit` has an entry or an outcome | such keys (and `issue` keys without an entry) are open calls |
| every re-parented drain has an outcome | such keys are cancelled open calls |
| `caches.end()`: no producer or wait still open | open producers and waits are left to the replay, which continues them |
| the `end` line's reply digest | none; recorded at the end of the continuation |

Everything else is **corrupt** and refused with `TapeError` at `TapeHost::resume`, before any
evaluation starts. The host then reports the turn failed, as today.

Property: every line prefix (cut at any line boundary after the header) of a tape a version 10
recording sent to its sink is a valid prefix. The tests check this over every recorded test tape.

### The resume API

```rust
/// How a resumed turn continues.
pub struct ResumeOptions {
    /// The session's redaction key: the continuation is recorded with it, and the prefix's
    /// keyed digests are checked with it.
    pub redaction_key: [u8; 32],
    /// The running time of the cut-off evaluation up to its last durable line, as the host
    /// measured it (its journal's timestamps). `wall` budgets are measured from a start this
    /// far before the resume.
    pub elapsed: Duration,
    /// A smaller size limit for the joined tape than `MAX_TAPE_BYTES`.
    pub limit: Option<usize>,
    /// Tests only: resolve replayed answers in an order permuted by this seed.
    pub permute: Option<u64>,
}

impl TapeHost {
    /// Loads `prefix` (the journal's tape of the cut-off turn) to resume it: replays it, then
    /// continues live on `inner`, sending the continuation's lines to `sink`.
    ///
    /// # Errors
    ///
    /// A malformed or corrupt prefix, a version outside `RESUMES_TAPE_VERSIONS`, an all-zero
    /// redaction key.
    pub fn resume(
        inner: Arc<dyn Host>,
        prefix: &str,
        opts: ResumeOptions,
        sink: Arc<dyn TapeSink>,
        resolver: Arc<dyn Resolver>,
    ) -> Result<TapeHost, TapeError>;

    /// The keys open at the cut (diagnostics; the host may show them).
    pub fn open_calls(&self) -> Vec<String>;
    /// Whether the resumed run has passed the barrier.
    pub fn live(&self) -> bool;
}

/// How the host resolves a call that was open at the cut. Every method defaults to `Unknown`.
pub trait Resolver: Send + Sync {
    fn tool(&self, frame: &FrameCtx, key: &EffectKey, call: &ToolInvocation) -> Resolution<ToolOutcome> { Resolution::Unknown }
    fn generate(&self, frame: &FrameCtx, key: &EffectKey, req: &ModelRequest) -> Resolution<ModelResponse> { Resolution::Unknown }
    fn chat(&self, frame: &FrameCtx, key: &EffectKey, conv: ConvId, req: &ChatRequest) -> Resolution<ModelResponse> { Resolution::Unknown }
    fn operation(&self, frame: &FrameCtx, key: &EffectKey, op: &Operation) -> Resolution<Value> { Resolution::Unknown }
}

pub enum Resolution<T> {
    /// The host knows how the call ended (its journal holds the result): the program gets it.
    Answer(Result<T, HostError>),
    /// Issuing the call again is safe: it never started, or the host (or its user) wants it
    /// run again.
    Reissue,
    /// The call may or may not have run: Ratio's default for its class applies.
    Unknown,
}
```

The evaluation is started as for a replay: `evaluate_with(..., host: resumed tape host)` and
`Evaluation::with_tape(resumed tape host)`. The `Tape` trait (crate-internal to the scheduler)
gains:

```rust
/// A resumed turn that has not passed the barrier (answers from the prefix, decisions not on it
/// are taken live and buffered, effects not on it wait).
fn resuming(&self) -> bool { false }
/// The resolution of an open call, asked once when the replay reaches it (before its admission).
fn interrupted(&self, frame: &FrameCtx, req: &EffectRequest, call: &Call) -> Option<Plan> { None }
/// The running time before this evaluation started (a resumed turn's elapsed time).
fn elapsed_before(&self) -> Duration { Duration::ZERO }
```

`Plan` is crate-internal: `Answer(result)`, `Fail`, `Reissue`, `Ended` (a cancelled open call).

### The resumed run, step by step

1. **Load.** `TapeHost::resume` loads the prefix, verifies it in `Prefix` mode, computes the open
   set, and seeds its continuation recording: sequence counter after the prefix's last event,
   blob names from the prefix (so a body is stored once per joined tape), the prefix's header
   values (seed, mode, headless, root caps, width). The seed is the prefix's, so `rand.*`
   replays exactly.
2. **Replay phase.** The scheduler runs in replay mode with one difference per query:
   - an effect whose key has an entry is answered from the tape (request digest checked, labels
     unioned with the replaying host's source labels), with the recorded admission and charge;
   - a scheduling query the prefix answers (`winner`, `first_failure`, `cancel_point`,
     `timeout_point`, `skipped`, `step_total`, `cache_decision`, `cache_outcome`,
     `cache_promotion`, `fold_order`, `clock`, `reading`, `fit`, `select`, `cap`, `admitted_card`,
     `state_read`) takes the recorded answer;
   - a scheduling query the prefix does not answer is **decided live** (as in record mode) and
     the decision is recorded into a buffer. This is sound: the prefix is a prefix of the turn
     sequence, so a decision missing from it was not made before the cut, and no prefix event
     depends on it;
   - an **open call** reached by the replay is resolved (next section): `Answer` and `Fail` give
     the program its result at once, `Ended` records the outcome, and `Reissue` waits at the
     barrier;
   - any other effect without an entry was never issued (its write-ahead line would be on the
     tape): it **waits at the barrier**;
   - emits (output-only effects) are suppressed; deadlines are not armed; a `sleep` returns at
     once (a sleep that spanned the cut is shortened, see risks);
   - approvals, `declassify` and `session.ask` are asked live, under the session's own rules,
     as in every replay (R4).
3. **Barrier.** The phase ends when every entry, `admit` key and `issue` key of the prefix has
   been reached (counted as the replay consumes them). Then, once: the `resume` event is
   recorded, the buffered lines are sent to the sink in order, timers are armed, emits flow, and
   the waiting effects are released into the live scheduler. If instead the scheduler becomes
   quiescent (no task runnable, every task done or waiting at the barrier) while part of the
   prefix is unreached, the run fails with a `Replay` divergence naming the first unreached key,
   **having sent nothing to the sink and issued no live effect** (R2). A prefix with nothing to
   reach (a cut right after the header) passes the barrier at once.
4. **Live phase.** The run continues as a recording on the same sink: lines numbered after the
   buffered ones, admissions against the ledgers the prefix and the interruptions left, the
   reply digest as the `end` line. Prefix decisions still answer the queries they cover (a race
   the prefix decided stays decided). Package state and session-cache writes happen at the end of
   the turn as in any live turn: the resumed turn is a live turn whose prefix was answered from
   the tape, not a replay ("a replay writes no state" does not apply to it).

The joined tape (prefix, `resume`, continuation) is a complete version 10 tape (R5). A later full
replay treats `interrupted` keys from the tape: `answered` and `failed` keys are answered from
their entries and charged their holds; `reissued` keys charge the lost hold and then admit as the
second `admit` records.

### Interrupted calls (question 1)

When the replay reaches a live open call, Ratio asks the resolver for the call's kind, then
applies:

| Call | `Answer(r)` | `Reissue` | `Unknown` (Ratio's default) |
| --- | --- | --- | --- |
| `model.generate*`, `model.stream`, `model.embed` | `r` | re-issue | re-issue |
| `model.chat` on a conversation | `r` | re-issue | re-issue |
| tool call, `abort` class, not `remote` | `r` | re-issue | re-issue |
| tool call, `abort` class, `remote` (`web_*`, MCP) | `r` | re-issue | fail |
| tool call, `drain` class (every unlisted tool) | `r` | re-issue | fail |
| `tools.dispatch`, `tools.dispatch_all` | `r` | re-issue | re-issue only if every dispatched call is `abort`, not `remote`; else fail |
| `tools.refuse` | `r` | re-issue | re-issue (it runs nothing) |
| any other taped operation (`issue` key) | `r` | re-issue | fail |

`stream` and `embed` have no resolver method: they change nothing outside the call, so they are
always re-issued. `model.chat` has one because the host may have appended the reply to the
conversation before the cut; the resolver then answers from its journal and the reply is not
appended twice.

- **Answer:** the program gets `r`; Ratio records `interrupted (answered)`, completes the
  remaining reservations at their holds, and records the entry from `r` (labels: the result's own
  plus the replaying host's source labels).
- **Fail:** the program gets `ToolFailed { data: { interrupted: true, builtin, tool? } }`, message
  "a restart interrupted this call before its outcome was known; it may have run". It is
  catchable like any `ToolFailed`. Recorded as `interrupted (failed)`, completions at their holds,
  the error entry.
- **Reissue:** recorded as `interrupted (reissued)`, completions at their holds (the lost attempt
  may have spent up to that), then the call waits at the barrier and is admitted again live. The
  fresh admission may be refused for want of budget: the program sees an ordinary `Budget`
  refusal. It keeps its key, so its entry is the key's only entry.
- **Cancelled open calls** (their scope was being cancelled, or they were outstanding drains):
  the program never sees their result. Ratio records `ended` with outcome `interrupted`, charged
  everything held, and releases any drain fence they held. Nothing is re-issued.

The tool's class comes from `inner.tool_class` on the resuming host, never from the tape.

Why this meets the stage test: a call whose entry is on the tape is answered from the tape; a
call never issued is issued once, after the barrier; a call that may have run is issued again only
when it has no side effect (model calls, local `abort`-class tools, which the host's table, not a
server's claim, makes `abort`) or when the host's resolver says it never started or should run
again. Every other may-have-run call fails instead of running twice.

### Limits across the join (question 3, T13)

- The prefix's ledgers are rebuilt from the tape alone, as replay does today.
- Every interrupted reservation is charged its full hold (checked by `verify`, not trusted to the
  host): the hold is the admission's upper bound on the call's spend, the same assumption the
  `unacknowledged` outcome rests on. So accounted spend is at least real spend for the lost
  attempt.
- A re-issued call is admitted afresh against those ledgers, so the continuation cannot exceed a
  cap the prefix and the interruptions brought close.
- `steps` are recounted exactly by the replay (pure computation is deterministic).
- `wall` is measured from a start shifted back by `ResumeOptions::elapsed` (the scheduler adds the
  offset to every elapsed computation; it does not subtract from an `Instant`, which may
  underflow). `budget_left().wall` readings after the switch agree with it.
- A second resume of a joined tape re-verifies the first resume's `interrupted` events by the same
  rules, so a crafted joined tape cannot charge an interrupted call less than its hold.

### Approvals and `declassify` (question 4)

Chapter 01 settles it: "The user's answers are never taken from a tape: an approval, a
`declassify` and every other built-in the user answers (`session.ask`) are asked live in replay,
under the replaying session's own rules". `TapeHost::approve` already forwards to the live host
in every mode, and `operate` never answers a `from_user` built-in from the tape. Resume keeps
both, and the resolver has no method for them: a host cannot answer an approval for a restarted
turn from its journal either.

Consequences, all fail-closed:

- In an attended session the user is asked again, during the replay phase, for each approval and
  declassification the prefix made. Standing grants ("allow for this session") are session rules,
  already journalled by Imperium, and apply as rules do.
- In an unattended session such a prompt is refused or answered by the host's recommendation, as
  for any replay. A different answer sends the program down another path: its next effect is not
  on the tape, so it waits at the barrier, the prefix is never exhausted, and the resume fails as a
  divergence with nothing issued live. The turn is reported failed, as today.
- A call that was waiting for its approval at the cut is an open call. Imperium's resolver knows
  it never started and answers `Reissue`; the approval is then asked again after the barrier.

### Clock and time (question 5)

- `time.now`, `time.since` and `time.today` readings before the cut answer from their `clock`
  events; readings after the switch are live. The program sees the wall clock jump by the
  downtime, which is true; `time.since` of an earlier reading includes the downtime.
- **Budgets count running time.** `wall` is measured from the shifted start above. The host
  measures `elapsed` (RH-16: from its journal's timestamps, the turn's start to the prefix's last
  line); Ratio trusts the host, which is inside the trust boundary, not the tape.
- **Deadlines.** "Replay ignores deadlines" (chapter 03) still holds in the replay phase. At the
  switch, every `with timeout` scope still open gets its timer, measured from the switch, as if
  entered then; scopes entered after the switch are measured normally. The effect deadline passed
  to the host is, as always, the earliest of the open scopes' deadlines and the end of the frame's
  `wall`, so the exact `wall` cap still bounds a restarted timeout.
- A timeout that fired before the cut fired at its recorded point (`timeout` event), as in replay.

### Scope (question 6)

R-27 is the Ratio library half: the sink, the version 10 format, prefix verification, the resumed
run, interrupted-call handling, the resolver trait and the tests below, all against the scripted
and testing hosts. RH-16 (Imperium, optional, consumes R-27) owns:

- the journal as the `TapeSink` (`ratio_effect` events), with the write-ahead guarantee;
- effect keys on the journal events of tool starts and finishes, approvals and engine-state
  changes, and a `Resolver` that answers from them;
- journalling every engine-state change a taped call makes (a conversation append, a memory
  write, a spawned agent) in order with its tape entry, so the engine state at the restart agrees
  with the prefix (the replay phase never touches engine state: every operation is answered from
  the tape);
- making sure no tool process of the old daemon outlives the restart unnoticed (a stale drain
  would race new writes, which the drain fence exists to prevent);
- measuring `elapsed`, detecting a restart mid-turn, calling `TapeHost::resume`, falling back to
  "reported failed" on any error, and the end-to-end restart tests.

## Affected interfaces

| Interface | Change | Class |
| --- | --- | --- |
| `ratio_eval::tape::TAPE_VERSION` | 9 to 10 | Version boundary (older readers refuse v10 by version, as designed) |
| `READS_TAPE_VERSIONS` | `[8, 9, 10]` | Compatible |
| `RESUMES_TAPE_VERSIONS` | new | Additive |
| `TapeSink`, `TapeHost::record_to`, `TapeHost::resumable` | new | Additive |
| `TapeHost::resume`, `ResumeOptions`, `Resolver`, `Resolution`, `open_calls`, `live` | new | Additive |
| `Tape` trait (`resuming`, `interrupted`, `elapsed_before`) | new defaulted methods | Additive (crate-internal implementors) |
| `Event` | `Issue`, `Resume`, `Interrupted` variants; `ended` outcome `interrupted` | Additive to the format; `Event` is `pub`, so an exhaustive `match` outside the crate breaks: mark `Event` `#[non_exhaustive]` in the same slice |
| `ToolFailed` | may carry `data.interrupted: true` | Compatible (data documented per kind) |
| `Host`, `HOST_API_VERSION` | unchanged | None |
| `IR_VERSION`, the language | unchanged | None |

## Specification changes

- Chapter 01: replace "A later stage may instead resume by replay" with the rule as built (the
  barrier, interrupted calls, the clock); in *The effect tape*, the `issue`, `resume` and
  `interrupted` events and the write-ahead rule; in *Tape storage*, version 10.
- Chapter 03: the `ToolFailed` row adds "or a call a restart interrupted before its outcome was
  known (`data.interrupted: true`)"; *Deadlines* adds the resumed-turn rule; *Cancellation* adds
  the `interrupted` outcome.
- Chapter 07: T13's note covers the join (interrupted calls charged their holds).
- Chapter 10: *Versions* lists version 10; stage 27's row names the slices.

## Implementation slices (dependency order)

Each slice is one pull request with its tests and its specification text.

1. **S1, format version 10.** `Event::{Issue, Resume, Interrupted}` and the `interrupted` outcome
   (parse, print, `event_fields` bounds); the driver records `issue` before every taped operation;
   `verify` (`Complete` mode) gains the write-ahead check, the `interrupted` charging and
   re-admission rules (exercised by hand-built tapes until S5 writes them); `TAPE_VERSION` 10,
   `READS_TAPE_VERSIONS`, `RESUMES_TAPE_VERSIONS`; `Event` `#[non_exhaustive]`; module docs and
   chapter 01/10 text. Needs nothing.
2. **S2, the sink.** `TapeSink`, `record_to`, `resumable`, blobs sent before their first entry,
   header first, sink failure handling. Needs nothing (can run beside S1).
3. **S3, prefix verification and loading.** `verify` `Prefix` mode and the open-set computation;
   `TapeHost::resume` loading and refusing (no driver change yet: it can be built and refused or
   accepted in tests); `open_calls`. Needs S1.
4. **S4, the resumed run.** The `Tape` trait additions; scheduler: live decisions with buffering
   when the prefix has none, effects without entries held at the barrier, consumption counting,
   quiescence divergence, the switch (flush, timers, emits), the `wall` offset, end-of-turn state
   and cache writes in resume mode. Open calls are all treated as `Reissue` in this slice.
   Needs S2, S3.
5. **S5, interrupted calls.** `Resolver`, `Resolution`, the policy table, `ToolFailed`
   interrupted, charging holds, re-admission, cancelled open calls and the drain fence,
   chapter 03/07 text. Needs S4.
6. **S6, harness and conformance.** `ratio test` resumes every test's tape at sampled cuts (all
   cuts for short tapes) and checks the properties below; `conformance/replay/` cases with
   expected resumes; full replay of joined tapes; a second resume. Needs S5.

RH-16 starts after S5 merges (it needs the resolver), and its restart tests after S6.

## Validation: tests mapped to the stage test

The stage test is "restart tests: the resumed turn makes no duplicate tool calls". Ratio cannot
restart a daemon; it simulates the cut. The **cut harness**: a recording sends lines to a sink
that, at every `append`, snapshots the scripted host's set of started calls; cutting the tape
after line *n* yields the prefix and the exact set of calls that had started by then. The resumed
run uses a fresh scripted host that knows that set (its resolver answers `Reissue` for open calls
that had not started, `Unknown` otherwise, or a configured answer).

| Test | Slice | Checks |
| --- | --- | --- |
| T1 no duplicates at any cut | S6 (S4 for model-only programs) | For every cut of every recorded test and `conformance/replay/` tape: no tool call or operation whose call had started before the cut is started again, except those the policy table re-issues; every call never started is started at most once; the reply digest equals the uncut recording's when the scripted host answers deterministically. **This is the stage test at the library level.** |
| T2 policy matrix | S5 | Each row of the interrupted-call table times `Answer`, `Reissue`, `Unknown`: answered, re-issued exactly once, or failed with `ToolFailed`, `data.interrupted: true`, caught by a `try`. |
| T3 cancelled open calls | S5 | A call cut while its scope was being cancelled, and an outstanding drain cut while running: `ended interrupted`, charged their holds, never re-issued; the drain fence is released and a later drain call proceeds. |
| T4 prefix vs corrupt | S3 | Every line prefix of a valid v10 tape verifies in `Prefix` mode (property over all test tapes). Refused: a sequence gap, a missing blob, an entry without `admit` or `issue`, a `truncated` line, a ledger mismatch, `interrupted` for a key not open, a second `admit` without `reissued`, an interrupted completion under its hold, a v8 or v9 prefix. |
| T5 caps across the join | S5 | A program at its `cost` cap with a model call open at the cut: the hold is charged, the re-issue is refused with `Budget { which: cost }`, and the scripted host's real spend never exceeds the cap. Same for `tool_calls`. |
| T6 approvals | S4 | An approval before the cut is asked again in the resume; the same answer resumes; a refusal (unattended) fails as `Replay` with nothing sent to the sink and no live host call. A `declassify` likewise. |
| T7 time | S4 | `time.now` before the cut equals the recorded reading and after it the live one; `wall` with `elapsed` near the cap runs out at the right point; a `with timeout` scope open at the cut fires its full duration after the switch. |
| T8 joined tapes | S6 | The joined tape replays (with `permute`) and verifies in `Complete` mode; cutting a joined tape and resuming again passes T1. |
| T9 barrier | S4 | No sink write and no live host call before the barrier (a scripted host that fails on any call before `live()`); an unreachable prefix entry diverges naming it. |
| T10 versions | S1 | v8 and v9 tapes still replay; a v10 tape round-trips; the v10 events' shapes are checked on load. |
| T11 sink failure | S2 | A failing sink: the turn completes, `resumable()` is false, `tape()` is whole. |
| T12 write-ahead order | S2 | A scripted host asserts, at the start of every tool call and operation, that the sink's last accepted line is that call's `admit` or `issue` (or a later line). |

RH-16's end-to-end restart tests (Imperium) kill the daemon during a tool call of each class,
during a model call, during an approval prompt and between a tool's finish and its tape entry,
restart, and count the tool's side effects (exactly once, or a `ToolFailed` interrupted with zero
or one).

## Risks and limitations

- **Host resources do not survive.** A background command, browser session or other host handle
  the prefix obtained refers to the old daemon; after the switch the host answers it `NotFound`
  or `ToolFailed`. RH-16 may refuse to resume a turn whose prefix holds such handles.
- **Sleeps spanning the cut are shortened** (the replay phase cannot tell a finished sleep from
  one cut off). Programs that rely on a sleep for correctness rather than pacing are rare; revisit
  if one appears.
- **Re-asked approvals** cost the user a prompt per approval in the prefix (see OD1).
- **Streams** re-issued after the cut start over; the client may already have shown part of the
  first attempt's deltas. Imperium's client view is RH-16's.
- **Conversation digests.** Chat request digests today cover the conversation id, not its chained
  digest. If they come to cover the chain head (chapter 01 describes it), the resuming host must
  present each conversation as it was at the start of the turn during the replay phase; revisit
  this record then.
- **Power loss** between a line's acceptance and its reaching disk can lose write-ahead lines
  unless the sink syncs (RH-16).

Revisit conditions: a measured resume share of restart recoveries too low to justify keeping the
feature (it is optional); an owner choice on OD2 or OD3 other than the recommendation; the chain
head in chat digests; R-1.0 landing before S1 (OD4).

## Owner decisions

- **OD1. Re-asking approvals and declassifications on resume.** Chapter 01 already requires
  them to be asked live in any replay. Options: (a) keep it: the user is asked again, an
  unattended turn whose prefix had one fails to resume; (b) let Imperium answer one-shot
  approvals of the prefix from its own journal (a specification and threat-model change, and a
  security review). **Recommended: (a).** `declassify` stays live under either option.
- **OD2. Calls with unknown outcome that have side effects** (`drain`-class and remote tools,
  operations). Options: (a) fail them with `ToolFailed` interrupted (the design's default, needs
  no user); (b) in attended sessions, have Imperium's resolver ask the user whether to run each
  again (answering `Reissue` or `Answer(Err)`); unattended sessions still fail. **Recommended:
  (a) for R-27 and RH-16's first version**; (b) can be added in Imperium later without a Ratio
  change.
- **OD3. Does downtime count against `wall` budgets and timeouts?** Options: (a) no: running time
  only, `wall` exact, timeouts restart at the switch (this design); (b) yes: wall-clock time since
  the turn started. **Recommended: (a)**; (b) would fail most turns resumed after a long downtime.
- **OD4. Sequencing against R-1.0's freeze of `TAPE_VERSION`.** S1 changes the tape version.
  Options: (a) land S1 before R-1.0 even though R-27 is optional, so a later R-27 needs no version
  change; (b) leave R-27 entirely to 2.0. **Recommended: (a)**: S1 is small and the `issue` line is
  what makes any later resume safe.
