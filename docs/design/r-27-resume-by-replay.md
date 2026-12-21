# Design record: resume by replay (stage 27, roadmap node R-27)

Status: proposed, revision 7, for review before implementation. Base: `origin/main` at `df01b4f`
(0.7.0, tape version 9, host API 5). This record is a design note, not specification: the
specification changes it calls for are listed under [Specification changes](#specification-changes)
and land with the implementation slices. Revision 2 closes critic round 1 and builds in the owner's
decisions OD1 to OD4 (see [Owner decisions](#owner-decisions) and [Revision 2](#revision-2-critic-round-1));
revision 3 closes critic round 2 ([Revision 3](#revision-3-critic-round-2)); revision 4 closes
critic round 3 ([Revision 4](#revision-4-critic-round-3)); revision 5 closes critic round 4
([Revision 5](#revision-5-critic-round-4)); revision 6 closes critic round 5
([Revision 6](#revision-6-critic-round-5)); revision 7 closes critic round 6
([Revision 7](#revision-7-critic-round-6)).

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
- Only model, stream, chat, embed and tool calls are admitted (`Admit` events). Every other
  input-bearing call (an operation, `Call::Op`; an approval or `declassify`, `Call::Approve`;
  `session.ask`, a `from_user` operation; a program's `model.count_tokens`, `Call::Count`) is
  admitted as nothing (`driver.rs` 1745-1752) and still gets an entry when it answers
  (`TapeHost::answered`, `tape/mod.rs` 2666, request digest from `digest_args` 2481-2524), so it
  leaves no trace on the tape until it has answered, and its entry cannot be told from an
  admitted call's by the line alone.

## Requirements

1. **R1, no duplicate effects.** An effect that may have run before the cut is never run again
   unless running it again is known to be harmless (no external side effect) or the host vouches
   that it never started (or that re-running it is wanted).
2. **R2, exact state.** The interpreter state at the switch to live is one the original run could
   have reached; any divergence from the tape fails the resume, and a failed resume behaves as
   today (the turn is reported failed) without having issued any live effect.
3. **R3, limits hold across the join (T13).** Every budget cap holds for the real spend of the
   whole turn: what the prefix charged, what interrupted calls may have spent, and what the
   continuation charges. A crafted or damaged tape cannot lift a cap. The `wall` cap counts the
   whole wall time since the turn started, downtime included (OD3).
4. **R4, the user's answers are never taken from a tape alone** (chapter 01, *Tape storage*, as
   changed here). Only in a resume, and only when the host vouches from its own approval journal
   for the same key, the same rebuilt request and rules that have not narrowed since, is a
   recorded approval or `declassify` answer of the prefix honoured instead of asked again (OD1).
   Every other replay (rewind, branch, evaluation, lenient) asks live as today; `session.ask` is
   always asked live.
5. **R5, the joined tape is a tape.** The prefix plus the continuation is a valid tape that a
   later full replay (rewind, branch, evaluation) replays and verifies like any other, and that a
   second restart can resume again.
6. **R6, compatibility.** Tape versions 8 and 9 still read and replay; the host API does not change
   (`HOST_API_VERSION` stays 5); no language change.
7. **R7, the format is settled once.** Every tape-format addition resume needs lands in S1, before
   R-1.0 freezes `TAPE_VERSION` (OD4); later slices change behaviour, not the format.

Non-goals: snapshotting the interpreter heap (chapter 01 rules it out); resuming harness agents
inside a turn (they are ephemeral and not resumable, chapter 01); keeping host resources alive
across a restart (background commands, browser sessions: see [Risks](#risks-and-limitations)).

## Decision summary

| Question | Decision |
| --- | --- |
| How replay hands over to live | A **barrier**: the resumed run answers from the tape; a query whose absence from the tape means "not (yet)" (cancel, timeout, skip, step total) answers so; every effect, and every other scheduling query, the tape cannot answer parks without its width slot (a frame open the prefix lacks included), until every line of the prefix has been consumed; a race, `par` or fold decision the prefix does not hold, and every cancellation replay skips, is deferred to the switch and taken there in a fixed order; then the run switches to live once, for good. A run that cannot reach the whole prefix diverges and issues nothing live. |
| In-flight effects at the cut | Ratio knows them exactly from **write-ahead records** (`admit`, and a new `issue` event before every input-bearing call that has no admission: operations, approvals, `declassify`, `session.ask`, counts). Each is resolved once, when the replay reaches it, and its result is delivered at the switch: the host's resolver may give the answer from its journal, or vouch that it may be issued again; otherwise Ratio's per-class default applies (re-issue calls without side effects; fail every other with `ToolFailed`, `data.interrupted: true`, `model.chat` included; OD2). |
| Valid truncated tape vs corrupt | A **prefix** passes every per-event check `verify` makes today; only the end-of-tape completeness checks are lifted, and what they would have refused becomes the open set. Anything else (a gap, a missing blob, an entry without its write-ahead record, a `truncated` marker, a ledger mismatch, a headless or wrong-mode prefix) is refused. |
| The switch API | A new constructor, `TapeHost::resume(inner, prefix, ResumeOptions, sink, resolver)`, not a `ReplayOptions` flag and not a `Host` method. |
| Appending the tape | A new `TapeSink`: in record and resumed modes every tape line reaches the sink in recorded order, and the write-ahead line of an effect is accepted by the sink before the host call starts. The continuation's lines go to the same sink: the `resume` event takes the sequence number right after the prefix's last, the rest follow it. |
| Tape version | **10**, settled whole in S1: events `issue`, `resume`, `interrupted`, `honoured`, `timer`, `sleep`, and the cancellation outcome `interrupted`. `READS_TAPE_VERSIONS` becomes `[8, 9, 10]`; only version 10 prefixes can be resumed. R-1.0 depends on R-27/S1. |
| T13 across the join | Interrupted calls are charged **everything they held**, as `unacknowledged` cancellations are today; a re-issued call is admitted afresh against the ledgers the prefix rebuilt. `verify` checks both on the tape alone. |
| Approvals and `declassify` | **Honoured on resume** (OD1), in the smallest safe form: only in `TapeHost::resume` before the barrier, only for an answered entry of the prefix, bound to its effect key and its rebuilt request digest, and only when the host's `Resolver::approval` says `Honour` (default `AskLive`). Otherwise asked live; a different live answer diverges. Never honoured in any other replay; `session.ask` always live. |
| Clock | Wall-clock readings before the cut come from the tape, later ones are live. **Downtime counts** (OD3): the `wall` budget and every `with timeout` scope are measured in wall time since the turn (or the scope, or the sleep) started, the host measuring the turn's start; a turn whose root `wall` ran out during the downtime is refused before anything replays. |
| Scope | R-27 is the Ratio library half only. The journal sink, effect keys on Imperium's journal events, the resolver (approvals journal and rules epoch included), the turn-start time, restart detection and the end-to-end restart tests are RH-16. |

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

For the barrier itself: **deciding queries live before the barrier and delivering open-call
resolutions at once** (revision 1). Rejected: a live `first_failure` or `winner`, or a `Fail`
delivered into a race, can cancel branches whose prefix entries the replay has not yet reached,
so whether the resume diverges would depend on the order the replay happens to run (`permute`).
Waiting at the barrier removes the order dependence.

For race, `par` and fold decisions the prefix does not hold (revision 5, D1): **take them in
replay order, as a full replay does** (rejected: the winner depends on `permute`, and replay
never cancels the losers, which then run live); **take them in replay order but cancel at once**
(rejected: cancels branches whose prefix lines are unreached, the revision 1 defect); **re-derive
the winner at the join only** (rejected: the decision and the cancellation happen at branch
completion, not at the join, and the join runs after the losers have already gone live).
Chosen: defer every such decision and skipped cancellation to the switch and take them there in
a fixed order, the prefix's `steps` order first (exact for decisions made before the cut), then
task order and branch index.

For in-flight effects: **always re-issue** (rejected: duplicates writes, commands and remote
calls); **always fail** (rejected: needlessly fails model calls and read-only tools, which are the
bulk of in-flight calls); **ask the user inside Ratio** (rejected: Ratio has no user interface and
unattended sessions have no user; the resolver lets the host ask if the owner later wants it, see
[OD2](#owner-decisions)).

For the switch API: a **`ReplayOptions::resume` flag** (rejected: `ReplayOptions` is `Copy` and
`Default`, has no place for a sink, resolver or start time, and resume must not combine with
`lenient`); a **`Host` trait method** for interrupted effects (rejected: it would bump
`HOST_API_VERSION`, which R-1.0 freezes, for a concern that exists only at a restart).

For approvals: **re-ask every approval** (revision 1's recommendation; rejected by the owner, OD1:
an unattended turn whose prefix held an approval could never resume); **honour from the tape**
(rejected: a crafted or damaged tape would approve; chapter 07 T13); **honour in every replay**
(rejected: rewind, branch and evaluation run under other sessions' rules, and a tape file can
travel).

For time: **count running time only** (revision 1; rejected by the owner, OD3: a turn's `wall`
budget is a promise about wall time, and a long downtime must not extend it); **fire every `with
timeout` scope open at the cut at the switch** (rejected: it fails every such scope although most
have time left; one `timer` event per scope entry is cheap, and the format is settled once, R7).

## Design

### Write-ahead records and the open set

An effect is **issued** when its host call starts. For resume to know which calls may have run,
every input-bearing call must leave a durable line before it is issued:

- model, stream, chat, embed and tool calls already do: their `admit` event (one per reservation,
  `key~i` for the further tool calls of one effect) is recorded at admission, before the call;
- **new:** every other input-bearing call, that is every call `answered` records an entry for
  without an admission (`Call::Op`, `session.ask` included; `Call::Approve` for approvals and
  `declassify`; `Call::Count`), records `{"seq":n,"ev":"issue","key":"<key>","b":"<builtin>"}`
  immediately before the host call. `b` is the built-in's name as `digest_args` names it
  (`declassify`, `session.request_approval`, `model.count_tokens`, the operation's name), so the
  tape alone says what each open call was. Output-only effects (`Call::Event`) record nothing,
  as today.

With the sink contract below, at any cut the **open set** of a prefix is computed from the tape
alone:

- an **open call** (the one definition, used alike by `open_calls`, by `verify`'s
  `interrupted`, charging and re-admission rules, and by the replay; E1): a key (its base key,
  its `key~i` reservations included) with neither an entry nor an `ended` event, and either
  - an `issue` line, or
  - an `admit` line after which the prefix holds no `refuse` and no `wait` of the key. This
    covers a reservation still held (verify's `held` map, `tape/mod.rs` 3682), and a key whose
    reservations were all completed with no entry after them: the cut fell between the call's
    `complete` lines and its entry (`driver.rs` records `complete`, 1842-1856, before the
    entry), so the call ran and its result is unknown.

  A key whose admission ended in a `refuse` (a refused call records no entry and was never
  issued, 1349-1351; the give-back `complete` lines follow the `refuse`, 1628-1636 and
  1682-1683) or in a give-back followed by `wait` (an admission that waited: the zero
  `complete` lines, then `wait`, 1655-1663, 1677-1679 and 1331) is **never open**, a refusal
  even when the cut fell before its give-back lines. Neither is a key with only `cap` or `wait`
  lines.

  The tape alone cannot tell how many reservations a call needs, so among open calls the
  replay, which knows the count when it reaches the call, tells **issued** ones (all `n`
  admitted) from **never issued** ones (fewer; both counts take only the distinct reservations
  `key`, `key~1`, … admitted after the key's last `wait` line, since an admission that waited
  gave back everything it held before, `driver.rs` 1677-1679: a part-way admission, or an embed's give-back
  cut before its `wait` line, which the tape cannot tell from a call cut before its entry);
  both kinds are open and get an `interrupted` line (step 2 of
  [the resumed run](#the-resumed-run-step-by-step));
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
    /// Whether the lines sent so far form a resumable prefix: the sink accepted every line, the
    /// recording did not stop at its size limit, and it is not headless.
    pub fn resumable(&self) -> bool;
}
```

Rules:

- The header line is sent first (at `turn_start`), then every line in the order it is recorded.
- A blob line is sent when its body is first stored, so it precedes the first entry naming it
  (`load` already accepts blobs anywhere; `tape()` keeps writing them first for whole tapes).
- `push_line` sends synchronously, so an `admit` or `issue` line is accepted before the driver
  calls the host. The driver must record the write-ahead line before it creates the host future,
  which is the order today for `admit`; `issue` is placed the same way, for approvals and counts
  as for operations.
- A sink append error makes `resumable()` false, stops further sink writes, and lets recording
  continue in memory. Reaching the size limit makes `resumable()` false and truncates and ends
  the recording. In either case, ordinary activity may continue. If a durable recorder was
  configured, or a staged resume has switched to a streaming sink, the driver must refuse any
  fresh private `BEGIN`, locked model generation, or `COMMIT` after sink durability is lost or
  the tape is truncated, before invoking its host or model. This remains required if the host
  has not yet invalidated the turn. A host still rejects resume after sink loss; an in-memory
  tape does not restore resumability.
- `RecordOptions` stays `Copy`; the sink is a constructor argument, so the change is additive.

Durability level is the sink's: process-crash durability (the line is in the operating system)
satisfies R1 for daemon restarts. Whether Imperium also syncs to disk, for power loss, is RH-16's
call; a lost tail after power loss would turn issued calls into never-issued ones and so risk a
duplicate.

### Version 10 tape format

Every addition resume needs, settled in S1 (R7). All are on the turn sequence (numbered `seq`
like every event):

```text
{"seq":n,"ev":"issue","key":"<key>","b":"<builtin>"}       before a non-admitted input-bearing call
{"seq":n,"ev":"timer","branch":"<path>","scope":k,"us":t}  a `with timeout` scope entered, t µs after the turn started
{"seq":n,"ev":"sleep","branch":"<path>","effects":e,"steps":s,"us":t}   a sleep or retry backoff started at that point of its branch
{"seq":n,"ev":"resume","us":t}                              the join, t µs of wall time after the turn started
{"seq":n,"ev":"interrupted","key":"<key>","how":"answered"|"failed"|"reissued"}
{"seq":n,"ev":"honoured","key":"<key>"}                     a prefix approval honoured, not asked again
{"seq":n,"ev":"ended","key":"<key>","outcome":"interrupted"}   a cancelled open call's outcome
```

Load and verify rules (complete tapes and prefixes alike):

- `issue`: the key has the shape of an effect key of a known frame (`in_frame`), is issued at most
  once, has no `admit`, and `b` is a built-in name of at most 256 bytes.
- **Write-ahead check (version 10 only):** every entry whose request digest is not `cache` has an
  `admit` (for its base key) or an `issue`. An entry without one was recorded without its
  write-ahead line and the tape is corrupt. This covers approval, `declassify`, `session.ask`
  and count entries through their `issue` lines.
- `timer`: `(branch, scope)` named at most once; `us` not smaller than the `us` of any earlier
  `timer`, `sleep` or `resume` (the recording's clock is monotonic). A `timeout` (`TimeoutFired`) event
  for a scope needs its `timer` event earlier.
- `sleep`: `(branch, effects, steps)` named at most once (the point, as `timeout` events name
  it); `us` not smaller than the `us` of any earlier `timer`, `sleep` or `resume`. Its duration
  is the program's, recomputed by replay, never taken from the tape.
- `resume`: may occur more than once (a resumed turn can be cut again); `us` not smaller than any
  earlier `timer`, `sleep` or `resume`. Its `seq` is exactly one more than the last event before it: the
  resumed run reserves that number at load (below), so every continuation line, buffered or not,
  follows it.
- `interrupted` and the `interrupted` outcome are accepted only after a `resume`, only for a key
  open at that `resume` (computed by the same open-set rule over the events before it), and at
  most once per key for each `resume` (a key re-issued at one resume and cut again before its
  entry is open at the next, which records its own `interrupted` for it).
- `honoured`: only after a `resume`, only for a key with an `issue` whose `b` is `declassify` or
  `session.request_approval` and whose entry precedes that `resume`, holds a boolean and has no
  `ended` outcome; at most once per key. (Verify cannot check that the host vouched; the line is
  the audit record that the user was not asked again in that run.)
- **Charging:** at an `interrupted` event or an `interrupted` outcome, each reservation of the key
  still held must be completed by a `complete` event charging exactly what it held, after that
  event and before the key's entry or its second `admit` (Ratio writes them in one step, so they
  are adjacent in practice; verify does not rely on it). A reservation already completed before
  the cut is not charged again. So an interrupted call is charged all it reserved, whatever the
  host reported, as an `unacknowledged` cancellation is.
- **Re-admission:** before any `resume`, today's rule stands: an `admit` of a key whose reservation
  is still held is refused (`tape/mod.rs` 3682-3684), and a key whose reservations were given back
  without an entry (an admission that waited or was refused part-way: the zero `complete` lines of
  `driver.rs` 1628-1636 and 1655-1663) may be admitted again, as recordings do today. After a
  `resume` the same held-based rule applies to every key that was not open at it (by the
  open-call definition above: a give-back followed by `wait`, a finished refusal), so its live
  re-admission needs no `interrupted` line. A key open at a `resume` may be admitted (or, for
  an `issue` key, issued) again only after `interrupted ... "how":"reissued"` (and its
  completions). From that line on its admissions follow the same held-based rule: "once" means
  **one issued attempt**, not one `admit` line, so a re-issued embed whose live admission waits
  part-way gives back and admits again (`driver.rs` 1677-1680, then 1331) as any recording does
  (F1). The single attempt is bounded by what `verify` already checks: the key has at most one
  entry, every `admit` is completed before the end, and a second `interrupted` for the key is
  refused unless a later `resume` finds it open again (the per-`resume` `interrupted` rule).
  An `issue` key may be issued again once after each `reissued` line (an `issue` never waits);
  any other second `issue` of a key is refused.
- `how: "answered"` and `how: "failed"` require the key's entry to exist; `"failed"` requires an
  error entry of kind `ToolFailed` whose data has `interrupted: true`. `reissued` requires the
  entry to come from the re-issued call (it is the only entry for the key, so this needs no extra
  field). The `interrupted` outcome requires no entry, like `withdrawn`.

`resume.us`, `timer.us` and `sleep.us` are not replayed values: a full replay ignores them (it
ignores deadlines and never waits). Only a resume reads them.

Version handling: `TAPE_VERSION` becomes 10 and `READS_TAPE_VERSIONS` `[8, 9, 10]`. A new
`RESUMES_TAPE_VERSIONS: [u32; 1] = [10]`: a version 8 or 9 prefix has no `issue` lines, so an
interrupted operation could not be told from one never issued, and `TapeHost::resume` refuses it
by its version. A version 9 reader refuses a version 10 tape by its version, as today.

### Prefix verification (valid truncated vs corrupt)

`verify` gains a mode: `Complete` (today's checks plus the version 10 rules) and `Prefix`.

A **valid prefix** is a tape text with:

- a header of a version in `RESUMES_TAPE_VERSIONS` and the library's `IR_VERSION`;
- `"headless": false` (a headless tape names labelled bodies only by digest, so its redacted
  entries cannot answer the replay; a journal prefix is never headless, a headless tape is an
  exported file);
- the record mode the resuming host asks for (`ResumeOptions::mode`; the continuation records in
  the prefix's mode, so a `default` prefix cannot continue as `full` or the reverse);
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
  write-ahead check and the other version 10 rules.

What `Prefix` mode lifts are exactly the end-of-tape checks, which are about the turn having
finished:

| Check in `Complete` mode | In `Prefix` mode |
| --- | --- |
| no admission left held | held admissions are open calls |
| every `admit` has an entry or an outcome | such keys (and `issue` keys without an entry) are open calls |
| every re-parented drain has an outcome | such keys are cancelled open calls |
| `caches.end()`: no producer or wait still open | open producers and waits are left to the replay, which continues them |
| the `end` line's reply digest | none; recorded at the end of the continuation |

Everything else is **corrupt** and refused with `ResumeError` at `TapeHost::resume`, before any
evaluation starts. The host then reports the turn failed, as today.

Property: every line prefix (cut at any line boundary after the header) of a tape a version 10
recording sent to its sink is a valid prefix. The tests check this over every recorded test tape.

### The resume API

```rust
/// How a resumed turn continues.
pub struct ResumeOptions {
    /// The session's redaction key: the continuation is recorded with it, and the prefix's
    /// keyed digests (a `declassify`'s `x` among them) are rebuilt and checked with it.
    pub redaction_key: [u8; 32],
    /// The record mode the session records in; a prefix of another mode is refused.
    pub mode: RecordMode,
    /// The wall time since the cut-off turn started, as the host measured it now (its
    /// journal's turn-start time to the call), downtime included. `wall` budgets and timeout
    /// scopes are measured from a start this far before the resume.
    pub since_start: Duration,
    /// A smaller size limit for the joined tape than `MAX_TAPE_BYTES`.
    pub limit: Option<usize>,
    /// Tests only: resolve replayed answers in an order permuted by this seed.
    pub permute: Option<u64>,
}

/// Why a prefix cannot be resumed. The host reports the turn failed in every case.
#[non_exhaustive]
pub enum ResumeError {
    /// Malformed or corrupt (a `verify` refusal in `Prefix` mode).
    Tape(TapeError),
    /// Valid, but not resumable: a version outside `RESUMES_TAPE_VERSIONS`, a headless prefix,
    /// another record mode, an all-zero redaction key.
    Unresumable(String),
    /// The root frame's `wall` cap ran out while the daemon was down: nothing replays and
    /// nothing goes live. Shown as "the turn's time limit ran out while the daemon was down".
    TimeRanOut { wall: Duration, origin: Duration },
}

impl TapeHost {
    /// Loads `prefix` (the journal's tape of the cut-off turn) to resume it: replays it, then
    /// continues live on `inner`, sending the continuation's lines to `sink`.
    ///
    /// # Errors
    ///
    /// See [`ResumeError`].
    pub fn resume(
        inner: Arc<dyn Host>,
        prefix: &str,
        opts: ResumeOptions,
        sink: Arc<dyn TapeSink>,
        resolver: Arc<dyn Resolver>,
    ) -> Result<TapeHost, ResumeError>;

    /// The keys open at the cut (diagnostics; the host may show them).
    pub fn open_calls(&self) -> Vec<String>;
    /// Whether the resumed run has passed the barrier.
    pub fn live(&self) -> bool;
}

/// How the host resolves what the cut left behind. Every method defaults to the fail-closed
/// answer (`Unknown`, `AskLive`).
pub trait Resolver: Send + Sync {
    fn tool(&self, frame: &FrameCtx, key: &EffectKey, call: &ToolInvocation) -> Resolution<ToolOutcome> { Resolution::Unknown }
    fn generate(&self, frame: &FrameCtx, key: &EffectKey, req: &ModelRequest) -> Resolution<ModelResponse> { Resolution::Unknown }
    fn chat(&self, frame: &FrameCtx, key: &EffectKey, conv: ConvId, req: &ChatRequest) -> Resolution<ModelResponse> { Resolution::Unknown }
    fn operation(&self, frame: &FrameCtx, key: &EffectKey, op: &Operation) -> Resolution<Value> { Resolution::Unknown }
    /// An approval or `declassify` the prefix answered `recorded`, reached again by the replay
    /// with the same key and the same rebuilt request. `Honour` only if the host's own journal
    /// holds that decision under that key and the session's rules have not narrowed since.
    /// `q` is the request digest Ratio rebuilt from the live `EffectRequest` (for `declassify`
    /// it covers the keyed digest of the value declassified, which `req` does not carry).
    fn approval(&self, frame: &FrameCtx, key: &EffectKey, req: &ApprovalRequest, q: &str, recorded: bool) -> ApprovalResolution { ApprovalResolution::AskLive }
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

pub enum ApprovalResolution {
    /// The program gets the recorded answer; the user is not asked again.
    Honour,
    /// Asked live, under the session's own rules; an answer other than the recorded one
    /// diverges.
    AskLive,
}
```

The evaluation is started as for a replay: `evaluate_with(..., host: resumed tape host)` and
`Evaluation::with_tape(resumed tape host)`. The `Tape` trait (`pub`, `tape/mod.rs` 1334, the
scheduler's side of the tape) gains defaulted methods:

```rust
/// A resumed turn that has not passed the barrier (answers from the prefix; queries and
/// effects not on it wait).
fn resuming(&self) -> bool { false }
/// The resolution of an open call, asked once when the replay reaches it (before its admission).
fn interrupted(&self, frame: &FrameCtx, req: &EffectRequest, call: &Call) -> Option<Plan> { None }
/// The wall time between the turn's start and this evaluation's start (a resumed turn's
/// origin `e`, max(`since_start`, the prefix's largest `us`)).
fn elapsed_before(&self) -> Duration { Duration::ZERO }
/// When the `with timeout` scope `(branch, scope)` was entered, from its `timer` event
/// (a resumed turn).
fn timer_entered(&self, branch: &str, scope: u32) -> Option<Duration> { None }
/// When the sleep at `point` of `branch` started, from its `sleep` event (a resumed turn).
fn sleep_started(&self, branch: &str, point: (u64, u64)) -> Option<Duration> { None }
/// An approval or `declassify` the scheduler is about to start (`start_call`, before
/// `host.approve`): `Some(answer)` when a resumed turn before its barrier honours the
/// prefix's answer (see Approvals); `None` asks live, which every other tape does.
fn honour(&self, frame: &FrameCtx, req: &EffectRequest) -> Option<bool> { None }
```

`Plan` (`Answer(result)`, `Fail`, `Reissue`, `AskLive`, `Ended`) appears in a `pub` trait's
signature, so it is `pub` and `#[non_exhaustive]` beside `Decision`, documented as the
scheduler's type. Honouring an approval is `Tape::honour`, called by the scheduler, because only
the `EffectRequest` carries the declassified value its digest binds (`TapeHost::approve` gets an
`ApprovalRequest`, whose `declassify` form holds only `because`, `host/bridge.rs` 364-385).

### The resumed run, step by step

1. **Load.** `TapeHost::resume` checks the redaction key, loads the prefix, verifies it in
   `Prefix` mode (version, headless, mode included), then computes the **resume origin** `e` =
   max(`since_start`, the largest `us` of any `timer`, `sleep` or `resume` event on the prefix)
   and checks the root `wall` cap from the header against `e`: if `e` is at or past it, it
   returns `ResumeError::TimeRanOut` and nothing replays. (`us` values count from the recording
   scheduler's start `Instant`, `since_start` from the host's journalled turn start on a wall
   clock that can step; taking the larger keeps `resume.us` monotonic and is the conservative
   reading under OD3.) It computes the open set and seeds the
   continuation recording: blob names from the prefix (so a body is stored once per joined
   tape), the prefix's header values (seed, mode, root caps, width), and the sequence counter
   with **`p + 1` reserved for the `resume` event**, `p` being the prefix's last event number;
   every continuation line, buffered or live, is numbered from `p + 2`. The seed is the
   prefix's, so `rand.*` replays exactly.
2. **Replay phase.** The scheduler runs in replay mode with these differences:
   - an effect whose key has an entry is answered from the tape (request digest checked, labels
     unioned with the replaying host's source labels), with the recorded admission and charge;
   - every prefix line is **consumed** exactly once, by the replay step that reads it; the
     table under [Prefix consumption](#prefix-consumption-by-line-kind) lists every line kind,
     its consuming step, and what happens when the replay meets that step with no line;
   - a scheduling query the prefix answers (`winner`, `first_failure`, `cancel_point`,
     `timeout_point`, `skipped`, `step_total`, `cache_decision`, `cache_outcome`,
     `cache_promotion`, `fold_order`, `clock`, `reading`, `fit`, `select`, `cap`, `admitted_card`,
     `state_read`) takes the recorded answer;
   - a scheduling query the prefix does not answer is handled by its kind:
     - **absence means "not (yet)"**: `cancel_point`, `step_total` (asked at every branch
       start, `driver.rs` 905-915, `driver/control.rs` 1160-1164), `timeout_point` (every
       suspension, `driver.rs` 1061) and `skipped` (every branch start, 2117) answer as replay
       does today when the tape has no event: not cancelled, uncapped by a recorded total, not
       fired, not skipped. This is sound: any such event made before the cut is on the prefix,
       and before the barrier nothing cancels, fires or skips. A branch that ends before the
       barrier without a recorded `steps` total (its remaining work was pure computation) does
       not diverge in `check_steps`: its total is recorded into the continuation buffer, checked
       against its live cap as in record mode;
     - **recorded when made**: `winner`, `first_failure`, `cache_decision`, `cache_outcome`,
       `cache_promotion`, `clock`, `reading`, `fit`, `select`, `cap`, `admitted_card`,
       `state_read`, and `fold_order` past its recorded deliveries (`driver/control.rs` 1077
       defaults it to an empty order) **wait at the barrier**, their task with them. This is
       sound and order-independent: the prefix is a prefix of the turn sequence, so a decision
       missing from it was made after the cut, no prefix event depends on it, and no live
       decision can cancel a branch whose prefix entries are still unreached. S4 audits that each
       such query's event is recorded no later than every event that depends on it; one that is
       not would show as a divergence (fail-closed), never as a wrong state;
   - a **frame open** whose path has a `frame` event is checked against it as in replay; one
     whose path has none was opened after the cut in the original run (frame events are
     recorded when the frame opens). `TapeHost::open_frame` (`tape/mod.rs` 2244-2262) today
     diverges ("the tape has no frame"). In a resume before the barrier the machine instead
     suspends at the **start** of `Machine::open_frame` (`machine/frame.rs` `open_frame`), before it charges
     `open_work` and before `self.frames.open`, which computes the room
     through the rooms closure and, with no recorded room, falls back to
     `ledgers.remaining` (`frame/stack.rs` 390-397) and pushes the frame. The decision is made
     on the would-be path, the same computation as `frame/stack.rs` 390-396 (`frame_path` with
     `peek_occ(site)`, which does not advance the occurrence): if the rooms closure (installed
     by `with_tape`, `driver.rs` 358-368) has no room for it, the prefix has no `frame` line;
     if moreover the tape is `resuming()` (asked through the same closure, so a full replay
     still diverges at the host check as today), the machine yields a new suspension with its
     state untouched, and the task parks. After the switch the machine re-enters `open_frame` from its start and opens the frame normally:
     the closure, still installed, returns `None` for the new path, so the room is the live
     ledgers' remaining room at that point, `open_work` is charged once, and the `frame` event
     is recorded once (D3). So neither divergence nor a post-cut frame's room depends on replay
     order;
   - a task waiting at the barrier **parks and releases its width slot** (as a task parked on a
     cache lookup does), and takes one back at the switch in the scheduler's usual order. So
     branches the original run started only after the cut cannot hold the slots prefix
     branches need, and the barrier is reached whatever the order;
   - a `with timeout` scope entered in the replay phase whose `timer` event is not on the
     prefix was entered after the cut in the original run: its `timer` event is recorded into
     the buffer with `us` equal to the coming `resume` event's `us` (so `timer` times stay
     monotonic), and it is measured from the switch;
   - an **admission** the replay reaches consumes every admission-stage line of its key on the
     prefix, whether or not the call then proceeds (D2): its `wait` lines (any number; replay
     never waits, and `verify` ignores them, `tape/mod.rs` 3410 and 3798), its `cap` line (the
     replay opens the cascade node from it as today, `driver.rs` 1505-1533, so
     `CapNode::opened` holds the node's name and ledger node), its `admit` and `refuse` lines
     (held or refused as recorded, 1534-1614) and the zero `complete` lines of a part-way give
     back. Then, with `n` the reservations the call needs (known only now: `Call::Tool(_, n)`,
     `embed_calls`), the call falls in exactly one class, each matching the
     [open-call definition](#write-ahead-records-and-the-open-set) (E1):
     - **refused** (not open: a `refuse` follows its last `admit`, or it has a `refuse` and no
       `admit`): as in replay today, the refusal is replayed and the program gets its `Budget`
       error; no `interrupted` line. Give-back `complete` lines the cut left off the prefix are
       charged zero, as `charged` (1875-1880) already falls back to, and written into the
       buffer, as the live path writes them;
     - **absent** (not open: no `admit` or `refuse`, the cut fell while the call waited for a
       release, after its `wait` lines, or between its `cap` and its `admit`, `driver.rs` 1331
       and 1809; or its last `admit` is followed by a give-back and a `wait`, an embed that
       waited, 1677-1679): the call was never issued and holds nothing. Instead of today's
       divergence ("the tape has no admission", 1606) the call parks at the barrier with its
       request; after the switch its admission runs live: `open_cap` finds the node already
       opened and returns it without recording a second `cap` (1802-1804), so `verify`'s
       "named twice" (3637) cannot trigger; it may record further `wait` lines, which are
       allowed; its re-admission is the held-based case of the re-admission rule, with no
       `interrupted` line;
     - **issued** (open, all `n` reservations admitted after the key's last `wait`): an open
       call, below;
     - **never issued** (open, fewer than `n` admitted after the key's last `wait`, none
       refused after them: a part-way
       admission with reservations still held, or an embed's give-back cut before its `wait`
       line): the call never reached the host (every admission loop is synchronous and
       `start_call` creates the host future only after `admission` returns `Ok`). It is
       resolved `Reissue` without asking the resolver (see
       [Interrupted calls](#interrupted-calls-question-1)): an `interrupted ... reissued`
       line, completions of the reservations still held at their holds (none for a give-back),
       then a live re-admission, so `verify`'s re-admission and charging rules hold unchanged;
       the overcharge is at most the holds the part-admission took;
   - an **open call** reached by the replay is resolved (next section) at once: the resolver is
     asked then, and only then. Its resolution is **recorded and delivered at the switch**,
     after the deferred construct decisions (below), because one of them may cancel its task:
     `Answer`, `Fail` and `Reissue` wait at the barrier; `Ended` (an open call already
     cancelled on the prefix) records its outcome into the buffer and releases any drain fence
     at once, since the program never sees it;
   - a **construct decision** the prefix does not hold is **deferred** (D1). Today a branch
     completion in replay sets a race's `winner` or a `par`'s (or race's) `failed` with
     `cancel_rest = !replaying` (`driver.rs` 2206-2216), and every cancellation of siblings
     returns early while replaying (`cancel_children`, 2255), because a full replay cancels
     at recorded points only. In a resume that leaves losers uncancelled past the switch and
     takes the winner in replay order. So, while `resuming()`:
     - a branch completion that would set `winner` or `failed` (the arms at 2199-2219, the fatal arm
       included; a `Replay` divergence still aborts the run at once through `self.abort`) of a race or `par` whose `race_won` or `par_failed` line is
       not on the prefix stores its result in `f.results` and ends the branch as `Done`, but
       sets neither, calls neither `cancel_children` nor `queue_next`, and is appended, with
       its `was_cancelled` flag, to the **deferred list**; `maybe_join` (2285) does not join a
       construct with deferred completions. A completion that decides nothing (a `par` branch
       that returned, a race branch that failed catchably, a `par_settled` branch) proceeds as
       today. A construct whose decision line is on the prefix joined before the cut, so its
       branches all ended before it and the replay takes the recorded winner or failure as
       today;
     - every other cancellation replay skips (the 2255 early return: a fold's propagating
       failure, `driver/control.rs` 1333-1345, a fold `step`'s `Stop` or raise, 1205-1224, and
       a recorded cancellation's own children, `deliver_replay`, `driver.rs` 1075) is appended
       to the deferred list as a **pending cancellation** of that construct. Before the switch
       it does not close the construct either (`cancel_children` sets `f.closed` before its
       replay return, 2247-2254, `task_done` before calling it, 2232-2235, and the fold `step`
       path, control 1220-1222; a resume leaves all three for the switch), so a branch the
       original started
       before the decision still starts in any replay order; one with a `skipped` line on the
       prefix still does not start (2116), and one the original never started runs only pure
       computation before parking at its first effect, and is cancelled at the switch;
     - no deferred item acts before the switch, so no branch that still has prefix lines is
       cancelled or kept from starting in an order-dependent way, and no construct joins on a
       decision the replay order chose;
   - in `default` mode the drop rule for held emits (below) counts a prefix line as later than
     an emit only when it is consumed after the emit's `start_call`, at a later suspension of
     its task or in a task it started after the emit; the lines consumed at the emit's own
     suspension (`sync_scopes`' `timer`, `driver.rs` 943 and 1008; the recorded `cancel` and
     `timeout` points `effect` checks first, 1094-1096) precede the emit in the original run as
     in the resume, and never drop it (C3 ordering);
   - any other effect without an entry was never issued (its write-ahead line would be on the
     tape): it **waits at the barrier**;
   - an approval or `declassify` with an entry is honoured or asked live (see
     [Approvals](#approvals-and-declassify-question-4)); `session.ask` is asked live;
   - a `time.sleep` or retry backoff (`driver/control.rs` 190-196, which today returns at once
     in replay): one with no `sleep` event on the prefix started after the cut and waits at the
     barrier, starting its full duration at the switch (its `sleep` event recorded then). One
     with a `sleep` event parks without its slot. When the scheduler would otherwise be
     quiescent with prefix items unreached, the parked recorded sleeps whose branch has a later
     prefix event (a `sleep`, `timer`, `cancel`, `timeout` or `steps` naming that branch after
     the sleep's `seq`) are released first, since they surely ended before the cut; only if the
     run is still quiescent are the other parked recorded sleeps released. A recorded sleep
     still parked at the barrier was open at the cut and ends at the origin plus
     min(its `us`, `e`) plus its duration (at once if that is not after the switch point `e`),
     bounded by its deadline; so its remaining time never exceeds its duration;
   - **output-only effects** (`session.emit`, `session.notify`, `log.*`, `trace.event`; the
     `Call::Event` arm, `driver.rs` 1217-1224) are **at most once repeated** (owner decision,
     no format line):
     - `full` mode: an output whose `out` line is on the prefix is checked
       (`TapeHost::output`, `tape/mod.rs` 2639-2652) and suppressed; one with no `out` line,
       which `output` diverges on today, is held and, at the switch, recorded and emitted;
     - `default` mode (no `out` lines): every emit is held in its task's queue; when that task,
       or a task it started after the emit, consumes a later prefix line, the emits it holds
       from before that point are dropped (they happened before the cut); at the switch the
       rest are emitted in order. An emit made just before the cut, with no later prefix line in
       its branch, is emitted a second time;
   - deadlines are not armed.
3. **Barrier.** The phase ends when **every line of the prefix has been consumed**: every
   event of the turn sequence, every entry and every `out` line (blobs are consumed with the
   entries naming them; header and earlier `resume` lines at load). Nothing of the prefix
   remains to answer anything after the switch. Then, once, in this order (the **switch**):
   1. the `resume` event is recorded as `p + 1` with `us` = `e` plus the replay's own running
      time, and sent; the buffered lines (`p + 2` on: honoured markers, ended outcomes of
      cancelled open calls, give-back completions, `steps` totals of branches that ended,
      `timer` events of scopes entered after the cut) are sent in order;
   2. the tape host leaves replay (`replaying()` turns false);
   3. the **deferred list** is processed on the live paths, with `cancel_rest` live (D1):
      first the deferred completions whose branch's `steps` line is on the prefix, in the
      order of those lines' `seq` (these completions, and so their decisions, happened before
      the cut, in that order); then the other deferred completions, in the scheduler's task
      order (`order`) of their construct and then branch index (completions after the cut,
      in one fixed order a live schedule could have taken); then the pending cancellations,
      in task order. Each completion runs `task_done`'s decision step (2199-2244) with its
      stored `was_cancelled`: the first that decides sets `winner` or `failed` and cancels the
      rest (`cancel_children` records `skipped` for branches never started and cancels the
      others at the suspension where they wait, recording their `cancel` points); later ones
      decide nothing, as in a live run. A branch cancelled here while parked at the barrier
      drops its parked effect, frame open or query unissued; one parked on an open call makes
      it a cancelled open call (step 4). The constructs then join live, so `race_won` and
      `par_failed` are recorded once, by the live join (2332, 2366), from the decision taken
      here;
   4. the open calls' resolutions are recorded and their results delivered: a call whose
      task step 3 cancelled is recorded as a cancelled open call (`ended` with outcome
      `interrupted`, holds charged, never re-issued, answered or failed into); every other as
      its plan says (`interrupted` with `answered`, `failed` or `reissued`, completions, entry);
   5. timers are armed; held emits flow, except those of a task step 3 cancelled by a decision
      whose deciding line is on the prefix (a `steps` line of the deciding branch, or the
      `cancel` line of the cancelled parent): in the original run that task was stopped at its
      first suspension after the decision, so an emit it holds was made before the cut or
      never; parked frame opens, queries and effects are released into the live scheduler.

   If instead the scheduler becomes quiescent (no task runnable, every task done or waiting at
   the barrier, a task parked on a construct with deferred completions counting as waiting)
   while part of the prefix is unreached, the run fails with a `Replay` divergence naming the
   first unreached key, **having sent nothing to the sink and issued no live effect**
   (R2). A prefix with nothing to reach (a cut right after the header) passes the barrier at once.
   A cut of the resumed run before its barrier leaves the journal holding the original prefix,
   which resumes again.
4. **Live phase.** The run continues as a plain recording on the same sink: admissions against
   the ledgers the prefix and the interruptions left, the reply digest as the `end` line. Every
   `replaying()`-gated site takes its record-mode path, and no query consults the prefix (it is
   all consumed), so no prefix event is recorded twice: `verify`'s duplicate checks ("the fit
   … is recorded twice", "the select … recorded twice", `tape/mod.rs` 3552-3560; "the cascade
   node … named twice", 3637; "admitted twice", 3683) hold on the joined tape. Package state and session-cache writes happen at the end of the turn as in any live turn: the
   resumed turn is a live turn whose prefix was answered from the tape, not a replay ("a replay
   writes no state" does not apply to it).

The joined tape (prefix, `resume`, continuation) is a complete version 10 tape (R5). A later full
replay treats `interrupted` keys from the tape: `answered` and `failed` keys are answered from
their entries and charged their holds; `reissued` keys charge the lost hold and then admit as the
second `admit` records. A full replay asks every approval live, `honoured` lines included: they
are an audit record, never an answer.

### Prefix consumption, by line kind

Every line kind a version 10 prefix can hold, the replay step that consumes it, and the
resume's rule when the replay reaches that step and the prefix has no such line ("park" = the
task parks without its slot until the switch, then does it live and records it; "not (yet)" =
answer as if no event, record nothing).

| Line | Consumed when | Absent before the barrier |
| --- | --- | --- |
| header, `resume` (an earlier resume's) | at load | — |
| `blob` | with the first entry naming it | — |
| `frame` | the frame opens (`Machine::open_frame`, `machine/frame.rs` `open_frame`) | park: the machine suspends at the start of `open_frame`, before `open_work` and `frames.open`, and opens live after the switch (C1, D3) |
| `state` | the package's state is read at turn start | park |
| `admit`, `wait`, `refuse`, `cap`, give-back `complete` | all of the key's, when its call reaches admission (`admission` 1495-1615, `admitted_card` 1256), whether it then proceeds or parks (D2) | classes of step 2, by the one open-call definition (E1). Refused (not open): replayed, no `interrupted`. Absent, no `admit` or a give-back followed by `wait` (not open): park, never issued; after the switch the admission runs live, `open_cap` reuses the node a consumed `cap` opened (no second `cap`), further `wait` lines allowed, no `interrupted`. Open with fewer than `n` admitted after the key's last `wait`: never issued, resolved `Reissue` with an `interrupted` line |
| `issue` | the call starts | park, as above |
| entry (`e`) | the call is answered (`answer`) | open call if the key is open by the [definition](#write-ahead-records-and-the-open-set) and, for an `admit` key, all its reservations were admitted (resolved when reached; recorded and delivered at the switch, after the deferred decisions), else park |
| `complete` | the call completes and is charged (`charged` 1876) | written for open calls by their resolution |
| `ended` | the cancelled call's outcome | `interrupted` outcome for cancelled open calls |
| `reparent` | the drain moves at its frame's close | park the closing task |
| `cancel` | the branch reaches its recorded point (905-915, 2160) | not (yet) |
| `steps` | the branch ends (`check_steps`, 2176; control 1307) | the total is buffered; a prefix `steps` line also orders its branch's deferred completion at the switch (D1) |
| `timeout` | the scope fires at its point (1053) | not (yet) |
| `skipped` | the construct's branch would start (2116) | not (yet) |
| `race_won`, `par_failed` | the construct joins (`maybe_join`, 2332, 2366) | the deciding completion is deferred to the switch (D1): no winner or failure is taken, no sibling cancelled or started, no join, until the switch processes the deferred list in its fixed order; the live join then records the line once. A `par` that joins with no failure records no line and joins in replay as today |
| `fold` | `par_fold` delivers (control 1077) | park past the recorded deliveries (1275 does not fault in a resume) |
| `cache_miss`, `cache_wait`, `cache_hit`, `cache_cycle` | the lookup (control 378) | park |
| `cache_done`, `cache_promote`, `cache_leave` | the producer ends or the waiter leaves (control 728, 839) | the producer's cache bookkeeping is deferred to the switch; waiters stay parked |
| `clock` | the reading (control 169) | park |
| `reading` | `budget_left()`/`spent()` (control 263) | park |
| `fit`, `select` | the decision (control 215, 242) | park |
| `timer` | the scope is entered (`sync_scopes` 1013) | buffered `timer` with the `resume` event's `us` |
| `sleep` | the sleep starts (control 191) | park; full duration from the switch |
| `interrupted`, `honoured` (an earlier resume's) | with the key they name (its call reached) | — |
| `out` (`full` mode) | the output is emitted (`output`) | held to the switch |
| `truncated`, `end` | never: refused at load | — |

The other `replaying()`-gated sites follow the same split: the stall check (603, 653) becomes
the barrier's quiescence rule; `record` (686) writes only the buffered kinds above before the
switch; live input counting (1286) and the rated-model check (1383) apply only to calls on the
prefix, since the others park before admission; replay-only cancellation (2255) and
`replay_cancel_after` (control 134) act only on recorded points before the switch, every
cancellation the 2255 return skips being deferred to the switch (D1); the decision arms
(2206-2216) defer as step 2 says; cache entry expiry (control 825)
for entries stored before the switch counts from the switch; `commit` (control 986) runs, as in
any live turn; the stream abort grace (`stream.rs` 200) is armed only after the switch. S4's
review checks this table against every `replaying()` site and every `Tape` query in the code
at the time, and a site the table does not cover is a defect of S4.

### Interrupted calls (question 1)

When the replay reaches a live open call, Ratio asks the resolver for the call's kind, then
applies (results delivered at the switch):

| Call | `Answer(r)` | `Reissue` | `Unknown` (Ratio's default, OD2) |
| --- | --- | --- | --- |
| `model.generate*`, `model.stream`, `model.embed` | `r` | re-issue | re-issue |
| `model.chat` on a conversation | `r` | re-issue | **fail** (the host may already have appended the reply) |
| `model.count_tokens` (`issue` key) | (no resolver method) | | re-issue (no side effect) |
| tool call, `abort` class, not `remote` | `r` | re-issue | re-issue |
| tool call, `abort` class, `remote` (`web_*`, MCP) | `r` | re-issue | fail |
| tool call, `drain` class (every unlisted tool) | `r` | re-issue | fail |
| `tools.dispatch`, `tools.dispatch_all` | `r` | re-issue | re-issue only if every dispatched call is `abort`, not `remote`; else fail |
| `tools.refuse` | `r` | re-issue | re-issue (it runs nothing) |
| any open call **never issued**: fewer reservations admitted after the key's last `wait` than the call needs, none refused after them (a part-way admission, or an embed's give-back cut before its `wait`; D2, E1) | (resolver not asked) | | re-issue: it was never issued, since a host call starts only after its whole admission |
| approval, `declassify`, `session.ask` (`issue` key, no entry: pending at the cut) | (no resolver method) | | asked live after the barrier, never honoured (it was never answered) |
| any other taped operation (`issue` key) | `r` | re-issue | fail |

`stream`, `embed` and counts have no resolver method: they change nothing outside the call, so
they are always re-issued. `model.chat` has one because the host may have appended the reply to
the conversation before the cut: the resolver answers from its journal (`Answer`), or vouches
that nothing was appended (`Reissue`); without either the call fails rather than risk a second
append to engine state.

- **Answer:** the program gets `r` at the switch; Ratio records `interrupted (answered)`,
  completes the remaining reservations at their holds, and records the entry from `r` (labels:
  the result's own plus the replaying host's source labels).
- **Fail:** at the switch the program gets `ToolFailed { data: { interrupted: true, builtin,
  tool? } }`, message "a restart interrupted this call before its outcome was known; it may have
  run". It is catchable like any `ToolFailed`. Recorded as `interrupted (failed)`, completions at
  their holds, the error entry.
- **Reissue:** recorded as `interrupted (reissued)`, completions at their holds (the lost attempt
  may have spent up to that), then the call waits at the barrier and is admitted (or issued)
  again live. The fresh admission may be refused for want of budget: the program sees an
  ordinary `Budget` refusal. It keeps its key, so its entry is the key's only entry.
- **Pending user calls** (an approval, `declassify` or `session.ask` with `issue` and no entry):
  never resolved by the resolver and never honoured; recorded as `interrupted (reissued)` and
  asked live after the barrier, like any first-time prompt.
- **Open calls cancelled at the switch** (their task is cancelled by a deferred construct
  decision or pending cancellation, step 3 of the switch; D1): recorded as cancelled open calls,
  below, whatever their plan was; their plan's answer is never delivered and a `Reissue` is
  never issued.
- **Cancelled open calls** (their scope was being cancelled, or they were outstanding drains):
  the program never sees their result. Ratio records `ended` with outcome `interrupted`, charged
  everything held, and releases any drain fence they held. Nothing is re-issued. A pending
  approval among them stays withdrawn (chapter 03): its outcome is `interrupted`, never consent.

The tool's class comes from `inner.tool_class` on the resuming host, never from the tape.

Why this meets the stage test: a call whose entry is on the tape is answered from the tape; a
call never issued is issued once, after the barrier; a call that may have run is issued again only
when it has no side effect (model calls other than `model.chat`, counts, local `abort`-class
tools, which the host's table, not a server's claim, makes `abort`) or when the host's resolver
says it never started or should run again. Every other may-have-run call fails instead of running
twice.

### Limits across the join (question 3, T13)

- The prefix's ledgers are rebuilt from the tape alone, as replay does today.
- Every interrupted reservation is charged its full hold (checked by `verify`, not trusted to the
  host): the hold is the admission's upper bound on the call's spend, the same assumption the
  `unacknowledged` outcome rests on. So accounted spend is at least real spend for the lost
  attempt.
- A re-issued call is admitted afresh against those ledgers, so the continuation cannot exceed a
  cap the prefix and the interruptions brought close.
- `steps` are recounted exactly by the replay (pure computation is deterministic).
- `wall`: every frame's `wall` deadline is already measured from the scheduler's start, the turn's
  (`driver.rs` `deadline`, `self.started + wall`, an `Instant`). A resumed scheduler measures from
  a start `e` before the resume (the origin of step 1, at least `since_start`). Implementation
  note: `started` is then `resume_instant.checked_sub(e)`; where that is `None` (the start would
  precede what `Instant` can represent in this process), deadlines are computed as
  `resume_instant + limit.saturating_sub(e)` instead, and a zero remainder is a deadline already
  past. The same applies to timeout scopes and sleeps measured from `us`. The offset is at least
  the host's measurement; the tape can only make it larger (earlier deadlines), so a crafted
  tape cannot lift a `wall` cap. `budget_left().wall` readings after the
  switch agree with it.
- A second resume of a joined tape re-verifies the first resume's `interrupted` events by the same
  rules, so a crafted joined tape cannot charge an interrupted call less than its hold.

### Approvals and `declassify` (question 4)

The owner's decision OD1 is to **honour** a recorded approval or declassification on resume rather
than ask again. Today `TapeHost::approve` (`tape/mod.rs` 2300-2310) forwards to the live host in
every mode with the invariant "a tape can never approve anything", and `operate` never answers a
`from_user` built-in from the tape (2285-2297). This design narrows that invariant, in the
smallest form that keeps a tape from approving anything on its own.

**Where.** At `start_call` (`driver.rs`, the `Call::Approve` arm near 1457), before
`host.approve`: the scheduler asks `Tape::honour(frame, req)`, and on `Some(answer)` the call is
answered at once without reaching the host. Only a `TapeHost` built by `TapeHost::resume`, and
only before its barrier (`resuming()`), returns `Some`; the trait default and `TapeHost::replay`
(rewind, branch, evaluation, lenient) return `None`, and `TapeHost::approve` is unchanged. After
the barrier every approval is a live prompt. The mode is a distinct `Mode::Resume`, so no
`ReplayOptions` value reaches the honour path.

**What may be honoured.** An approval or `declassify` the replay reaches whose key has, in the
prefix:

- an `issue` line with `b` `session.request_approval` or `declassify` and an entry holding a
  boolean (`Ok(bool)`); an error entry, an `ended` outcome (a withdrawn prompt) or no entry (a
  pending prompt) is never honoured;
- a request digest equal to `q`, the digest `honour` rebuilds now from the live `EffectRequest`
  by `digest_args` (`tape/mod.rs` 2481-2524: the kind, the summary and detail, and for
  `declassify` the keyed digest `x` of the value declassified, built from the request's first
  argument at 2509-2519, with `ResumeOptions::redaction_key`). So the answer is bound to the
  effect key (frame path, site, occurrence) and to exactly what was asked;
- and a replay that has not diverged: the `turn_start` checks of root path, root caps and root
  width (`tape/mod.rs` 2575-2590) passed, and the approval's frame opened with the room the
  verified prefix gives it (`frame_room`).

**Who decides.** Ratio then asks `Resolver::approval(frame, key, req, q, recorded)`. The default
is `AskLive`. RH-16's resolver answers `Honour` only if Imperium's own approval journal (written
by its approval path, not by tape lines) holds the same decision under that effect key, bound to
the same `q` (RH-16 journals the entry's `q`, which the sink hands it with the entry line, beside
the decision, and compares the rebuilt `q` with that, independently of the prefix text), and the
session's **rules epoch** (a counter Imperium bumps whenever the session's rules, grants or
permission mode narrow, or it becomes unattended) is the one recorded with that decision. The
tape supplies the candidate; the host's journal is the authority.

**Then.**

- `Honour`: `honour` returns the recorded answer, the call is answered without a prompt, and a
  `honoured` line is buffered. A recorded denial is honoured as a denial.
- `AskLive`, or any condition above unmet: asked live under the session's own rules (unattended:
  refused or the host's recommendation). If the live answer differs from the recorded one the
  run diverges at once, naming the key, with nothing sent or issued (the program would otherwise
  take a path the prefix does not hold).
- `session.ask` is never honoured: its answer is free text the user may phrase differently, and
  chapter 01's guarantee that a tape cannot speak for the user stands. It is asked live during
  the replay phase; a different answer usually diverges (see risks).

**Security analysis** (chapter 07 threat model; actors A1 to A5):

| Threat | Mitigation | Residual risk |
| --- | --- | --- |
| A crafted or damaged prefix approves or declassifies (T13) | A tape line is only a candidate: `Honour` needs the host's approval journal to hold the same decision under the same key; the default is `AskLive` | A host resolver that vouches carelessly; RH-16's is reviewed with chapter 07 |
| An approval given for one request is applied to another | Bound to the effect key and the rebuilt request digest, `declassify`'s keyed value digest included; a different request asks live | Two requests with identical summary, detail and key are by construction the same prompt |
| The user narrowed rules, revoked a grant or left the session unattended during the downtime | The rules epoch: a narrowing since the decision makes RH-16 answer `AskLive` | A change of mind the user did not express as a rule; accepted by the owner (OD1) |
| A withdrawn or pending prompt turns into consent (T17) | Only `Ok(bool)` entries without an `ended` outcome; pending prompts are asked live after the barrier | — |
| Honour leaks into rewind, branch, evaluation or lenient replay | Only `TapeHost::resume`, only before its barrier; full replays of joined tapes ask live, `honoured` lines are audit records | — |
| More prompts than the per-turn cap (T9) | RH-16 counts approval prompts per effect key across the join, restored from its journal, so an honoured or re-asked prompt is not counted twice and the joined turn stays within 3 | — |

### Clock and time (question 5)

The owner's decision OD3 is to **count the downtime**: a turn's `wall` budget and its timeouts are
wall time since they started, whether the daemon was running or not.

- `time.now`, `time.since` and `time.today` readings before the cut answer from their `clock`
  events; readings after the switch are live. The program sees the wall clock jump by the
  downtime, which is true.
- **The start.** The host measures `since_start`: wall time from the turn's start, which RH-16
  journals when the turn begins, to the `resume` call (G6). Ratio trusts the host, which is inside
  the trust boundary, not the tape.
- **The origin.** Ratio uses `e` = max(`since_start`, the prefix's largest `us`) for the `resume`
  line, every deadline and the refusal below, so `resume.us` stays monotonic even when the
  host's clock stepped back or the two origins differ.
- **Refusal before replay.** If `e` has reached the root frame's `wall` cap,
  `TapeHost::resume` returns `ResumeError::TimeRanOut` and the host reports the turn failed with
  "the turn's time limit ran out while the daemon was down"; nothing replays and nothing goes
  live.
- **`wall` budgets.** Every frame's deadline is the turn's start plus its `wall`, so it is
  measured from the shifted start; a frame whose `wall` ran out during the downtime fails at the
  switch with its ordinary `Budget { which: wall }`.
- **Deadlines.** "Replay ignores deadlines" (chapter 03) still holds in the replay phase. At the
  switch, every `with timeout` scope still open gets its timer at its true deadline, the shifted
  start plus its `timer` event's `us` plus its duration (remaining time
  `us + duration - e`, never more than the duration since `us` ≤ `e`); one already past fires at the switch,
  at the point its branch has reached. Scopes entered after the switch are measured normally
  (and record their `timer` event). The effect deadline passed to the host is, as always, the
  earliest of the open scopes' deadlines and the end of the frame's `wall`.
- **Crafted `us` values.** `verify` keeps `timer` and `sleep` times monotonic, and every `us` is
  at most `e` by construction, so a scope or sleep open at the cut never gets more remaining time
  than its duration; a crafted large `us` only raises `e`, which shortens every limit (fail-closed,
  possibly `TimeRanOut`) and never lifts a `wall` cap.
- **Sleeps.** A sleep or retry backoff open at the cut ends at its true end, the shifted turn
  start plus its `sleep` event's `us` plus its duration (never more than its duration from the
  switch); one that ended during the downtime ends at
  the switch (step 2 of [the resumed run](#the-resumed-run-step-by-step)).
- A timeout that fired before the cut fired at its recorded point (`timeout` event), as in replay.

### Scope (question 6)

R-27 is the Ratio library half: the sink, the version 10 format, prefix verification, the resumed
run, interrupted-call handling, approval honouring, the resolver trait and the tests below, all
against the scripted and testing hosts. RH-16 (Imperium, optional, consumes R-27) owns:

- the journal as the `TapeSink` (`ratio_effect` events), with the write-ahead guarantee;
- effect keys on the journal events of tool starts and finishes, approvals and engine-state
  changes, and a `Resolver` that answers from them;
- **the approval journal and rules epoch** (OD1): each approval or declassification decision
  journalled under its effect key with its answer and the session's rules epoch at the time, the
  epoch bumped on every narrowing of rules, grants or permission mode and on becoming
  unattended, `Resolver::approval` answering `Honour` only on a match, and the per-turn prompt
  count kept per key across the join;
- journalling every engine-state change a taped call makes (a conversation append, a memory
  write, a spawned agent) in order with its tape entry, so the engine state at the restart agrees
  with the prefix (the replay phase never touches engine state: every operation is answered from
  the tape), and answering `model.chat` from it when the append happened;
- making sure no tool process of the old daemon outlives the restart unnoticed (a stale drain
  would race new writes, which the drain fence exists to prevent);
- **the turn-start time** (OD3): journalled when the turn starts, and `since_start` measured from
  it at resume; showing `TimeRanOut` as its own failure reason;
- detecting a restart mid-turn, calling `TapeHost::resume`, falling back to "reported failed" on
  any error, and the end-to-end restart tests.

## Affected interfaces

| Interface | Change | Class |
| --- | --- | --- |
| `ratio_eval::tape::TAPE_VERSION` | 9 to 10 | Version boundary (older readers refuse v10 by version, as designed) |
| `READS_TAPE_VERSIONS` | `[8, 9, 10]` | Compatible |
| `RESUMES_TAPE_VERSIONS` | new | Additive |
| `TapeSink`, `TapeHost::record_to`, `TapeHost::resumable` | new | Additive |
| `TapeHost::resume`, `ResumeOptions`, `ResumeError`, `Resolver`, `Resolution`, `ApprovalResolution`, `open_calls`, `live` | new | Additive |
| `Tape` trait (`pub`): `resuming`, `interrupted`, `elapsed_before`, `timer_entered`, `sleep_started`, `honour` | new defaulted methods | Compatible: an outside implementor keeps compiling and gets the non-resuming defaults |
| `Plan` | new `pub`, `#[non_exhaustive]` (it is in `Tape::interrupted`'s signature) | Additive |
| `Event` | `Issue`, `Timer`, `Sleep`, `Resume`, `Interrupted`, `Honoured` variants; `ended` outcome `interrupted` | Additive to the format; `Event` is `pub`, so an exhaustive `match` outside the crate breaks: mark `Event` `#[non_exhaustive]` in the same slice |
| `crates/ratio/src/lib.rs` (line 98) | add `RESUMES_TAPE_VERSIONS`, `TapeSink`, `ResumeOptions`, `ResumeError`, `Resolver`, `Resolution`, `ApprovalResolution` to `pub use ratio_eval::tape::{…}` beside `TAPE_VERSION` and `TapeHost` (the module itself is already re-exported) | Additive |
| `TapeHost::approve` invariant (`tape/mod.rs` 2300-2310) | `approve` itself unchanged; its comment "a tape can never approve anything" gains "alone: a resume before its barrier may honour a prefix answer its resolver vouches for, through `Tape::honour` at `start_call`" | Behaviour, resume only |
| `ToolFailed` | may carry `data.interrupted: true` | Compatible (data documented per kind) |
| `Host`, `HOST_API_VERSION` | unchanged | None |
| `IR_VERSION`, the language | unchanged | None |

## Specification changes

- Chapter 01: replace "A later stage may instead resume by replay" with the rule as built (the
  barrier, interrupted calls, the clock with downtime counted, approval honouring); in *The
  effect tape*, the `issue`, `timer`, `sleep`, `resume`, `interrupted` and `honoured` events and the
  write-ahead rule; in *Tape storage*, version 10, and **R4's bullet** ("The user's answers are
  never taken from a tape") becomes: never taken from a tape alone; a resume, before its barrier,
  honours a recorded approval or `declassify` answer only when the host vouches from its own
  approval journal for the same key, the same rebuilt request digest and unnarrowed rules;
  `session.ask` and every other replay ask live.
- Chapter 03: the `ToolFailed` row adds "or a call a restart interrupted before its outcome was
  known (`data.interrupted: true`)"; *Deadlines* adds the resumed-turn rule (downtime counts,
  scopes keep their entry time); *Cancellation* adds the `interrupted` outcome.
- Chapter 07: T13's note covers the join (interrupted calls charged their holds; `wall` measured
  from the host's turn start; a tape line alone never approves); the **threat model** gains the
  resume-honour row (crafted prefix, request binding, rules epoch, withdrawn prompts, other
  replays; the table under [Approvals](#approvals-and-declassify-question-4)) and T9's note the
  per-key prompt count across the join; *Permissions* notes the resume exception.
- Chapter 10: *Versions* lists version 10; stage 27's row names the slices and the R-27/S1 →
  R-1.0 edge.

## Implementation slices (dependency order)

Each slice is one pull request with its tests and its specification text.

1. **S1, format version 10, settled whole (R7).** `Event::{Issue, Timer, Sleep, Resume,
   Interrupted, Honoured}` and the `interrupted` outcome (parse, print, `event_fields` bounds); the driver
   records `issue` before every non-admitted input-bearing call (operations, approvals,
   `declassify`, `session.ask`, counts) `timer` at every `with timeout` scope entry
   (`sync_scopes`, record mode) and `sleep` at every sleep or retry backoff start
   (`driver/control.rs` `ControlReq::Sleep`, record mode); `verify` (`Complete` mode) gains the write-ahead check and every
   version 10 rule (`timer`, `sleep`, `resume` numbering, `interrupted` charging and re-admission,
   `honoured`), with the one open-call definition (E1) as a shared function that S3's
   `open_calls` and S4's replay classes call too; and a fix to today's end-of-tape check
   (`tape/mod.rs` 3872-3880, "has neither an answer nor an outcome"), which refuses a complete
   tape holding a part-way refusal (`admit k`, `refuse k~1`, no entry: a refused call records
   none, `driver.rs` 1349-1351): an `admit` followed by a `refuse` of the same key needs no
   entry or outcome; `TAPE_VERSION` 10, `READS_TAPE_VERSIONS`, `RESUMES_TAPE_VERSIONS`; `Event`
   `#[non_exhaustive]`; module docs and chapter 01/10 text. **Format acceptance:** hand-built
   joined tapes for every scenario of T2, T3, T6, T7 and T14 (one per row) verify in `Complete` mode,
   so S3 to S5 can be built without a format change. Needs nothing. **R-1.0 depends on this
   slice** (OD4): the roadmap gains the edge R-27/S1 → R-1.0.
2. **S2, the sink.** `TapeSink`, `record_to`, `resumable`, blobs sent before their first entry,
   header first, sink failure handling. Needs nothing (can run beside S1).
3. **S3, prefix verification and loading.** `verify` `Prefix` mode and the open-set computation;
   `TapeHost::resume` loading and refusing (`ResumeError`: corrupt, version, headless, mode,
   `TimeRanOut` against the origin `e`), the reserved `p + 1`; `open_calls`; the `Resolver` trait
   with all its defaulted methods (`Unknown`, `AskLive`), `Resolution` and `ApprovalResolution`,
   since `resume` takes an `Arc<dyn Resolver>` (S4 and S5 only consult it); the `lib.rs`
   re-exports. Needs S1.
4. **S4, the resumed run.** The `Tape` trait additions and `Plan`; machine: a suspension at the
   start of `Machine::open_frame`, before `open_work` and `frames.open`, decided on the
   would-be path; scheduler: the deferred list (construct decisions and skipped cancellations,
   processed at the switch in the fixed order); admission-stage lines consumed whether the
   call proceeds or parks, and parked admissions reusing a consumed `cap`; consumption of every prefix line kind per the
   [consumption table](#prefix-consumption-by-line-kind) (absence-means-no queries answered
   "not (yet)"; frame opens, recorded-when-made queries and effects not on the prefix parked
   without their slots; buffered `steps` and `timer` events; parked recorded sleeps with the
   two-tier release), quiescence divergence, the switch (the `resume` line, flush, leaving
   replay, timers from `timer` events, sleep ends from `sleep` events, held emits by the
   at-most-one-repeat rule, delivery), the origin `e` and `wall` offset (`checked_sub`),
   end-of-turn state and cache writes in resume mode; approval honouring (`Tape::honour` at
   `start_call`) and `Resolver::approval`.
   Open calls are all treated as `Reissue` in this slice, recorded at the switch after the
   deferred decisions. Needs S2, S3.
5. **S5, interrupted calls.** `Resolver`'s call methods, `Resolution`, the policy table
   (never-issued open calls re-issued without the resolver),
   `ToolFailed` interrupted, charging holds, re-admission, pending user calls, cancelled open
   calls and the drain fence, chapter 03/07 text. Needs S4.
6. **S6, harness and conformance.** `ratio test` resumes every test's tape at sampled cuts (all
   cuts for short tapes) and checks the properties below; `conformance/replay/` cases with
   expected resumes; full replay of joined tapes; a second resume. Needs S5.

RH-16 starts after S5 merges (it needs the resolver), and its restart tests after S6. If S3 to S5
find the format insufficient after R-1.0 has frozen it, the fix is a format change at 2.0, not an
R-27 slice; the S1 format acceptance exists to make that unlikely.

## Validation: tests mapped to the stage test

The stage test is "restart tests: the resumed turn makes no duplicate tool calls". Ratio cannot
restart a daemon; it simulates the cut. The **cut harness**: a recording sends lines to a sink
that, at every `append`, snapshots the scripted host's set of started calls; cutting the tape
after line *n* yields the prefix and the exact set of calls that had started by then. The resumed
run uses a fresh scripted host that knows that set (its resolver answers `Reissue` for open calls
that had not started, `Unknown` otherwise, or a configured answer; `approval` answers a
configured `Honour` or `AskLive`).

| Test | Slice | Checks |
| --- | --- | --- |
| T1 no duplicates at any cut | S6 (S4 for model-only programs without `model.chat`, since S4 re-issues every open call) | For every cut of every recorded test and `conformance/replay/` tape: no tool call or operation whose call had started before the cut is started again, except those the policy table re-issues; every call never started is started at most once; the reply digest equals the uncut recording's when the scripted host answers deterministically. **This is the stage test at the library level.** |
| T2 policy matrix | S5 | Each row of the interrupted-call table times `Answer`, `Reissue`, `Unknown`: answered, re-issued exactly once, or failed with `ToolFailed`, `data.interrupted: true`, caught by a `try`. Includes `model.chat` under `Unknown`: failed, the scripted conversation not appended again; a pending approval and a pending `session.ask`: asked live after the barrier; an open count: re-issued; a two-reservation tool call of the `drain` class cut after its first `admit` (never issued) under `Unknown`: re-issued, not failed, the resolver not asked, its first hold charged, and the joined tape verifies. Results reach the program only after `live()`. |
| T3 cancelled open calls | S5 | A call cut while its scope was being cancelled, and an outstanding drain cut while running: `ended interrupted`, charged their holds, never re-issued; the drain fence is released and a later drain call proceeds; a withdrawn approval stays withdrawn. |
| T4 prefix vs corrupt | S3 | Every line prefix of a valid v10 tape verifies in `Prefix` mode (property over all test tapes). Refused: a sequence gap, a missing blob, an entry without `admit` or `issue` (an approval, `declassify`, `session.ask` and count entry each), a `truncated` line, a ledger mismatch, `interrupted` for a key not open, a second `admit` or `issue` without `reissued`, an interrupted completion under its hold, `honoured` for a non-approval or after-cut key, a `resume` not numbered right after its predecessor, a non-monotonic `timer` or `sleep`, a `sleep` point named twice, a v8 or v9 prefix, a headless prefix, a prefix of another mode. Open-call definition (E1): `open_calls` and verify agree on every prefix; not open: an embed's give-back followed by `wait`, a part-way `refuse` (with and without its give-back `complete` lines), a key with only `cap` or `wait`; open: a held reservation, an `issue` without entry, a key whose `complete` lines precede a missing entry, an embed's give-back cut before its `wait`; `interrupted` for a not-open key is refused. A complete tape with a part-way refusal and no entry verifies in `Complete` mode (S1). |
| T5 caps across the join | S5 | A program at its `cost` cap with a model call open at the cut: the hold is charged, the re-issue is refused with `Budget { which: cost }`, and the scripted host's real spend never exceeds the cap. Same for `tool_calls`. |
| T6 approvals | S4 | Honoured when every condition holds and the resolver says `Honour`: no prompt reaches the scripted host, the program gets the recorded answer, a `honoured` line follows `resume`. The honour check runs at `start_call` through `Tape::honour` and the scripted resolver receives the rebuilt `q`. Asked live (and the same answer resumes) when the resolver says `AskLive` (the default), the rebuilt digest differs (a changed summary; a `declassify` of a **different value under the same `because`**, which `ApprovalRequest` alone cannot tell apart), the resolver's journalled `q` differs from the rebuilt one, the root caps or width differ, or the entry is an error or withdrawn; a different live answer fails as `Replay` with nothing sent and no live call. Never honoured by `TapeHost::replay` in any `ReplayOptions` (rewind, branch, evaluation, lenient), nor in a full replay of a joined tape with `honoured` lines; `session.ask` never honoured. A `declassify` likewise. |
| T7 time | S3, S4 | `time.now` before the cut equals the recorded reading and after it the live one; `since_start` at or past the root `wall` cap: `ResumeError::TimeRanOut`, nothing replayed, nothing sent; `since_start` below the prefix's largest `us` (a clock stepped back, or skewed origins): `resume.us` is at least that `us`, the joined tape verifies, and `TimeRanOut` and deadlines use `e`; a crafted `us` beyond `since_start` raises `e` (earlier limits, never later); `since_start` near the cap: `wall` runs out at the right point after the switch; a nested frame whose `wall` passed during the downtime fails at the switch; a `with timeout` scope open at the cut fires at its entry time plus its duration (at the switch if already past), a crafted `timer.us` or `sleep.us` never gives a scope or sleep more remaining time than its duration; a scope entered in the replay phase without a prefix `timer` event gets a buffered `timer` with the `resume` event's `us`, and the joined tape (with a later `timeout` for it) verifies in `Complete` mode; a sleep open at the cut ends at its `sleep` event's `us` plus its duration (at the switch if past), a sleep that finished before the cut does not wait (a sleep whose branch has a later prefix event is released before any other at quiescence), a sleep started after the cut runs its full duration from the switch; `since_start` larger than the process's `Instant` range (`checked_sub` fails) still yields correct deadlines. |
| T8 joined tapes | S6 | The joined tape replays (with `permute`) and verifies in `Complete` mode; cutting a joined tape and resuming again passes T1. Over every cut, and in particular a cut right after each non-entry line kind of the [consumption table](#prefix-consumption-by-line-kind) (`frame`, `cap`, `refuse`, `wait`, `clock`, `reading`, `fit`, `select`, `cache_*`, `race_won`, `par_failed`, `fold`, `timeout`, `cancel`, `skipped`, `steps`, `state`, `timer`, `sleep`, `out`), including sequential programs: the joined tape holds no keyed event twice and verifies; a race decided on the prefix is never decided again live. Admission stage (D2): a cut right after a model call's `wait` (the call waiting for a ledger release, no `admit`), right after an embed's give-back and `wait`, right after a cascade attempt's `cap` (no `admit`), and right after a refusal's `refuse` before its give-back `complete`: the barrier is reached for every `permute` seed, the call is admitted live once after the switch, the joined tape has the `cap` line once (no "named twice", `tape/mod.rs` 3637) and verifies in `Complete` mode, and a second resume of it passes T1. E1: a cut right after an embed's give-back and `wait`, and right after a two-reservation tool call's part-way `refuse` (before and after its give-back `complete`): the joined tape has no `interrupted` line for either key, the embed is re-admitted live once and the refusal is replayed, and the joined tape verifies in `Complete` mode; a cut after the give-back but before the `wait` yields `interrupted ... reissued` and also verifies. F1: a re-issued two-batch embed (17 or more texts) whose live admission after the switch admits its first batch, waits on the second, gives back and admits both again: one entry, the joined tape verifies in `Complete` mode, and a cut of it after the second-round first `admit` resumes as never issued (only the admits after the last `wait` counted). G1: an operation re-issued at one `resume`, cut again before its entry and re-issued at a second `resume` has two `reissued` lines and three `issue` lines; the joined tape verifies in `Complete` mode. |
| T15 frames after the cut | S4 | A `with budget` block (and an agent call) that opens after the cut in one `par` branch while another branch still has prefix items: no divergence for 16 `permute` seeds, the frame opens after the switch with the room the live ledgers give it, and the joined tape has its `frame` event once. For every seed the frame's caps equal the live ledgers' remaining room at the switch (not a room computed mid-replay), and its `open_work` is charged once (the branch's `steps` total equals the uncut recording's when the scripted host answers deterministically) (D3). |
| T16 emits | S4 | `full` mode: an output on the prefix is not emitted again; a post-cut output reached before the barrier does not diverge and is emitted and recorded once after the switch. `default` mode: an emit followed by a later prefix line in its branch is not emitted again; an emit with no later prefix line is emitted at most twice in all (once before the cut, once after the switch); a post-cut emit is emitted once. An emit whose own suspension consumes a prefix `timer` line (a `with timeout` scope entered just before it, the `timer` recorded by `sync_scopes` at that suspension) and that has no later prefix line in its branch is not dropped: it is emitted after the switch (C3 ordering). An emit held by a loser that a deferred decision made before the cut cancels at the switch is dropped (D1). No emit reaches the host before `live()`. |
| T9 barrier | S4 | Before `live()`: no sink write, and no `generate`, `call_tool`, non-user `operate`, `emit` or other output effect reaches the host (approvals asked live and `session.ask` may); an unreachable prefix entry diverges naming it. |
| T10 versions | S1 | v8 and v9 tapes still replay; a v10 tape round-trips; the v10 events' shapes (`issue` with `b`, `timer`, `sleep`, `resume` with `us`, `interrupted`, `honoured`) are checked on load; a recorded v10 tape has an `issue` for every approval, `declassify`, `session.ask`, count and operation entry. |
| T11 sink failure | S2 | A failing sink: the turn completes, `resumable()` is false, `tape()` is whole. |
| T12 write-ahead order | S2 | A scripted host asserts, at the start of every tool call, operation, approval and count, that the sink's last accepted line is that call's `admit` or `issue` (or a later line). |
| T14 order independence and progress | S4, S6 | For prefixes cut inside races, `par` with failures and open calls resolved `Fail` or `Answer`, inside `par_fold` with `order: completion`, and with branches that started only after the cut: the resume passes the barrier (no branch start stalls on `cancel_point`, `step_total`, `skipped` or `timeout_point`) and yields the same joined tape for every `permute` seed tried (at least 16). With `width` 1 and 2 and more post-cut branches than slots, prefix branches still reach every prefix entry (barrier waiters hold no slot). A branch ending before the barrier without a recorded total records its `steps` into the buffer. Deferred decisions (D1): a race and a `par` (with a catchable failure) whose deciding completion happens in the replay phase while another branch still has prefix items, once with the deciding branch's `steps` line on the prefix (decided before the cut, joined after) and once without (decided after the cut); a race where a loser also returns in the replay phase before the winner in some `permute` orders; a fold whose `step` returns `Stop` on a recorded delivery; a branch cancelled at a recorded point whose child construct's branches have no `cancel` lines: for at least 16 seeds the barrier is reached, the winner (or failure) is the same and is the prefix-ordered one when its `steps` line is on the prefix, every loser and every child of a cancelled branch is cancelled at the switch with no call, operation or emit reaching the scripted host from it after `live()` (a loser parked on an open call is recorded `ended interrupted`, not re-issued), `race_won`/`par_failed` appear once, and the joined tape is identical across seeds and verifies. |

RH-16's end-to-end restart tests (Imperium) kill the daemon during a tool call of each class,
during a model call, during a `model.chat` append, during an approval prompt, after an approval
and before its gated call, and between a tool's finish and its tape entry; restart; count the
tool's side effects (exactly once, or a `ToolFailed` interrupted with zero or one); check that a
journalled approval is honoured and that one whose rules epoch moved is asked again; and check
that a downtime past the `wall` cap fails with the time-ran-out reason.

## Risks and limitations

- **Host resources do not survive.** A background command, browser session or other host handle
  the prefix obtained refers to the old daemon; after the switch the host answers it `NotFound`
  or `ToolFailed`. RH-16 may refuse to resume a turn whose prefix holds such handles.
- **A sleep open at the cut may end early** (narrowed by the two-tier release: only sleeps with no
  later prefix event in their branch remain at risk) when the replay releases parked recorded sleeps at
  quiescence to reach an unreached prefix item that does not in fact depend on it (the release
  cannot tell which sleep the prefix needs). It is then at most shortened, never lengthened, and
  nothing live runs before the barrier; revisit if a program relies on a sleep for correctness.
- **`session.ask` in the prefix** is asked again; the user (or, unattended, the host's
  recommendation) must answer it the same way or the resume diverges and the turn fails as today.
  Turns that ask the user for free text before a restart will often not resume.
- **Honoured approvals** apply consent given before the downtime to the continuation after it.
  The rules epoch catches narrowed rules, not an unexpressed change of mind (OD1 accepts this).
- **Downtime counts**, so a turn resumed after a long downtime often fails at once with
  `TimeRanOut`, or fails at the switch on a nested `wall` or a timeout (OD3 accepts this).
- **Emits may repeat once** (owner decision, C3): in `default` mode an emit made just before the
  cut with no later prefix line in its branch is emitted again after the switch; in `full` mode an
  output whose `out` line was written but whose emit the cut stopped is not emitted at all (the
  line precedes the emit). Exactly-once emits would need a new line before R-1.0 freezes the
  format.
- **A loser of a decision made before the cut is cancelled late.** When the deciding branch's
  `steps` line is on the prefix but a loser's `cancel` line is not, the original stopped the
  loser at its first suspension after the decision, which the prefix cannot locate; the resume
  cancels it at the switch, at its first suspension the prefix does not cover. Between the two
  lies only pure computation (any effect is on the prefix or parked unissued), so the joined
  tape's `cancel` point for it and its `steps` total may be larger than the original's would
  have been, and its held emits are dropped (step 3 of the switch). Fail-closed: more steps
  charged, never an extra effect.
- **Streams** re-issued after the cut start over; the client may already have shown part of the
  first attempt's deltas. Imperium's client view is RH-16's.
- **Conversation digests.** Chat request digests today cover the conversation id, not its chained
  digest. If they come to cover the chain head (chapter 01 describes it), the resuming host must
  present each conversation as it was at the start of the turn during the replay phase; revisit
  this record then.
- **Power loss** between a line's acceptance and its reaching disk can lose write-ahead lines
  unless the sink syncs (RH-16).
- **Format frozen early.** S1 settles the format before S3 to S5 exercise it on recorded runs;
  the hand-built tape acceptance reduces, not removes, the chance of a gap.

Revisit conditions: a measured resume share of restart recoveries too low to justify keeping the
feature (it is optional); `session.ask` divergence making resume rarely succeed in attended
sessions; the chain head in chat digests; a security review of RH-16's resolver finding the rules
epoch insufficient; R-1.0 scheduled before S1 merges (OD4).

## Owner decisions

All four are decided (final).

- **OD1. Approvals and declassifications on resume: honour** (overrides revision 1's
  recommendation). Implemented in the smallest safe form: resume only, before the barrier, bound
  to key and rebuilt request digest, `Resolver::approval` defaulting to `AskLive`, RH-16's
  approval journal and rules epoch; `session.ask` stays live. Needs the chapter 01 R4 and chapter
  07 threat-model changes above.
- **OD2. Calls with unknown outcome that have side effects: fail** them with `ToolFailed`
  interrupted, `model.chat` included. Asking the user (attended) can be added in Imperium's
  resolver later without a Ratio change.
- **OD3. Downtime counts** against `wall` budgets and timeouts (overrides revision 1's
  recommendation): wall time since the turn (scope) started; a root `wall` exhausted during the
  downtime refuses the resume before anything replays.
- **OD4. S1 lands before R-1.0** freezes `TAPE_VERSION`, with every format addition settled in it;
  roadmap edge R-27/S1 → R-1.0.

## Revision 2 (critic round 1)

| Finding | Closed in |
| --- | --- |
| F1 approval, `declassify`, `session.ask` and count entries without write-ahead lines | [Problem](#problem); [Write-ahead records](#write-ahead-records-and-the-open-set) (`issue` with `b` for every non-admitted input-bearing call); format rules; T4, T10, T12 |
| F2 order-dependent divergence before the barrier | [The resumed run](#the-resumed-run-step-by-step) step 2 (unanswered queries wait; open-call results delivered at the switch; `Ended` recorded at once); [Alternatives](#alternatives-considered); T14 |
| F3 `resume` numbered after buffered lines | Step 1 (`p + 1` reserved); format rule for `resume`; T4 |
| F4 `model.chat` re-issued under `Unknown` | [Interrupted calls](#interrupted-calls-question-1) table and note; T2 |
| F5 / OD1 honour approvals | R4; [Approvals](#approvals-and-declassify-question-4); `Resolver::approval`, `ApprovalResolution`; `honoured` event; [Affected interfaces](#affected-interfaces) (invariant); [Specification changes](#specification-changes) (ch.01 R4, ch.07); T6 |
| F6 / OD3 count downtime | R3; `ResumeOptions::since_start`, `ResumeError::TimeRanOut`; `timer` event; [Clock](#clock-and-time-question-5); [Limits](#limits-across-the-join-question-3-t13); T7 |
| F8 / OD4 format settled in S1 | R7; [Version 10 format](#version-10-tape-format); S1 format acceptance and R-1.0 edge; risks |
| F9 T9 contradicts pre-barrier prompts | T9 restated |
| F10 re-exports; headless and mode | [Affected interfaces](#affected-interfaces) (`lib.rs`, `Tape` is `pub`, `Plan`); [Prefix verification](#prefix-verification-valid-truncated-vs-corrupt) (headless, mode); `ResumeError::Unresumable`; T4 |
| G6 RH-16 obligations | [Scope](#scope-question-6) (approval journal and rules epoch, prompt count, turn-start time, `model.chat` answers) |

## Revision 3 (critic round 2)

| Finding | Closed in |
| --- | --- |
| N1 absence-means-no queries stalled at the barrier; waiters starved prefix branches of width | [The resumed run](#the-resumed-run-step-by-step) step 2 (`cancel_point`, `step_total`, `timeout_point`, `skipped` answer "not (yet)"; only recorded-when-made queries wait; buffered `steps` totals; barrier waiters park without their slot); Decision summary; S4; T14 |
| N2 declassify's value digest unreachable from `TapeHost::approve` | `Tape::honour(&FrameCtx, &EffectRequest)` at `start_call`; `Resolver::approval` receives the rebuilt `q`; [Approvals](#approvals-and-declassify-question-4) *Where*, *What*, *Who*; Affected interfaces; T6 |
| N3 scopes entered in the replay phase lacked `timer` events | Step 2 (buffered `timer` with the `resume` event's `us`); step 3 buffer list; T7 |
| N4 sleeps spanning the cut (root decision: record sleep starts in v10) | `sleep` event in [Version 10 format](#version-10-tape-format) and its rules; step 2 sleep handling; `Tape::sleep_started`; S1, S4; T4, T7, T10; Risks |
| N5 `wall` offset on an `Instant` | [Limits](#limits-across-the-join-question-3-t13) implementation note (`checked_sub`, saturating remainder); T7 |

The version 10 event set to freeze in S1 is: `issue`, `timer`, `sleep`, `resume`, `interrupted`,
`honoured`, and the `ended` outcome `interrupted`. Buffered `steps` totals use the existing
`steps` event.

## Revision 4 (critic round 3)

| Finding | Closed in |
| --- | --- |
| C1 a frame opened after the cut diverged in `open_frame` (`tape/mod.rs` 2244-2262), order-dependent | Step 2 frame-open bullet (machine suspension before `open_frame`, task parks, opens live after the switch); [consumption table](#prefix-consumption-by-line-kind) `frame` row; S4; T15 |
| C2 the barrier counted only entries and write-ahead keys; trailing prefix events were re-recorded live and refused by `verify` (3552-3560, 3637, 3683) | Step 3 (barrier = every prefix line consumed); step 4 (plain recording, no prefix lookups, `replaying()` false); [consumption table](#prefix-consumption-by-line-kind) covering every line kind and every `replaying()`-gated site; Decision summary; S4; T8 |
| C3 output-only effects (`TapeHost::output` 2639-2652; `driver.rs` 1217-1224) | Owner decision, at most one repeat, no format line: step 2 output bullet (`full`: suppress on prefix, hold others to the switch and record; `default`: drop held emits once a later prefix line in the branch is consumed, emit the rest at the switch); T16; Risks |
| C4 `resume.us` monotonicity and unclamped `sleep.us` | Step 1 origin `e` = max(`since_start`, largest prefix `us`); `TimeRanOut`, deadlines, `resume.us` from `e`; sleep and timer remaining time ≤ duration; [Clock](#clock-and-time-question-5); [Limits](#limits-across-the-join-question-3-t13); T7 |
| C5 slices and tests | S3 defines `Resolver` with its defaults; T1 in S4 excludes `model.chat`; tests T7, T8, T14, T15, T16 cover C1-C4 |
| Improvement: two-tier sleep release | Step 2 sleep bullet; T7 |

The version 10 event set is unchanged and complete for freezing: `issue`, `timer`, `sleep`,
`resume`, `interrupted`, `honoured`, and the `ended` outcome `interrupted`. C1 to C4 needed no
new line: post-cut frames record the existing `frame` event after the switch, the barrier
consumes existing lines, emits use the existing `out` line (`full` mode) or none (the owner
accepted at most one repeat), and the origin `e` is computed from existing `us` fields.

## Revision 5 (critic round 4)

| Finding | Closed in |
| --- | --- |
| D1 (high) race and `par` decisions taken in the replay phase never cancel their siblings (`driver.rs` 2206-2216 `cancel_rest = !replaying`; 2255) and the join takes the replay-order `f.winner` after the switch (2354-2361) | Step 2 *construct decision* bullet (deciding completions and every skipped cancellation deferred, no join, no `queue_next`); step 3 switch order (deferred list processed live: prefix `steps` order, then task order and branch index, then pending cancellations; barrier-parked losers dropped unissued; open-call resolutions recorded after it, a cancelled one as `ended interrupted`; emits of pre-cut losers dropped); quiescence counts deferred joins as waiting; [consumption table](#prefix-consumption-by-line-kind) `race_won`/`par_failed` and `steps` rows and the `replaying()` sites paragraph; [Interrupted calls](#interrupted-calls-question-1) *Open calls cancelled at the switch*; [Alternatives](#alternatives-considered); S4; T14, T16; Risks (late cancel of a pre-cut loser) |
| D2 (medium) `wait` or `cap` on the prefix with no `admit`: barrier unreachable, or `cap` recorded twice (`tape/mod.rs` 3637) | Step 2 *admission* bullet (every admission-stage line of the key consumed when its call reaches admission; absent admission parks and runs live after the switch, `open_cap` reusing the node the consumed `cap` opened, 1802-1804; repeated `wait` allowed; unfinished part-admission resolved `Reissue` without the resolver; missing give-back completions buffered at zero); format *Re-admission* rule corrected to today's held-based rule before a `resume` (3682-3684); consumption table admission row; interrupted-call table row; S4, S5; T2, T8 |
| D3 (medium) C1's suspension at `machine/frame.rs` came after `open_work` and `frames.open` | Step 2 frame-open bullet (suspend at the start of `Machine::open_frame`, decided on the would-be path as `frame/stack.rs` 390-396 computes it, only while `resuming()`; re-entered from its start after the switch); consumption table `frame` row; S4; T15 (caps equal the live room at the switch for every seed, `open_work` charged once) |
| C3 minor: ordering of a line consumed at the emit's own suspension | Step 2 drop-rule bullet (only lines consumed after the emit's `start_call` drop it; `sync_scopes`' `timer`, 943 and 1008, and the `cancel`/`timeout` points `effect` checks first, 1094-1096, precede it); T16 case |

The version 10 line set is unchanged and complete for freezing: `issue`, `timer`, `sleep`,
`resume`, `interrupted`, `honoured`, and the `ended` outcome `interrupted`. D1 to D3 need no new
line: deferred decisions are ordered by existing `steps` lines and recorded by the existing
`race_won`, `par_failed`, `skipped` and `cancel` events at the switch; admission-stage lines are
existing ones consumed differently; the frame suspension is a scheduler change. The only format
text that changes is the re-admission rule, which now states the existing pre-resume behaviour
instead of refusing it.

## Revision 6 (critic round 5)

| Finding | Closed in |
| --- | --- |
| E1 (medium) the tape-only open-set rule ("an `admit` and no entry") disagreed with the replay's admission classes: an embed that gave back and waited parked with no `interrupted` line, so its live re-admission was refused; a part-way `refuse` counted as an open call though never issued | [Write-ahead records](#write-ahead-records-and-the-open-set): one open-call definition (no entry or `ended`, and an `issue`, or an `admit` with no `refuse` or `wait` of the key after it) used by `open_calls`, `verify` and the replay; format *Re-admission* rule (keys not open at a `resume` use the held-based rule); step 2 admission classes (refused, absent, issued, never issued), each mapped to the definition; consumption table admission and entry rows; interrupted-call table row; S1 (shared function, end-check fix), S5; T2, T4, T8 |
| Critic's side observation: today's `Complete`-mode end check (`tape/mod.rs` 3872-3880) refuses a complete tape with a part-way refusal | Confirmed by reading (not run): a refused call records no entry (`driver.rs` 1349-1351), and the check requires every `admit` key to have an entry or an outcome. Pre-existing; fixed in S1 (an `admit` followed by a `refuse` of the key needs neither); T4 |

The definition deliberately differs from the narrower "a reservation still held, or an `issue`
without an entry". That form would call a key whose `complete` lines were recorded but whose
entry was not (the cut between a call's finish and its entry, an RH-16 restart case) not open,
and the replay would then re-issue a call that ran: a duplicate effect against R1. The chosen
form keeps that key open and excludes exactly the two admissions that never reached the host
and say so on the tape (`refuse`, give-back then `wait`). The one case the tape cannot tell
apart, an embed's give-back cut before its `wait` line, stays open and is resolved as never
issued by the replay, which knows the reservation count.

The version 10 line set is unchanged: `issue`, `timer`, `sleep`, `resume`, `interrupted`,
`honoured`, and the `ended` outcome `interrupted`. E1 is a definition change.

## Revision 7 (critic round 6)

| Finding | Closed in |
| --- | --- |
| F1 (low-medium) after `reissued` a key could be admitted again only once, so a re-issued embed of 17 or more texts whose live admission waits part-way (gives back and admits again, `driver.rs` 1677-1680) made `verify` refuse the joined tape | Format *Re-admission* rule: after `reissued` the key's admissions follow the held-based rule, "once" meaning one issued attempt (at most one entry, every `admit` completed), an `issue` still at most once more; `interrupted` at most once per key for each `resume`, so a key re-issued and cut again resumes again; T8 case (re-issued two-batch embed that waits once live, joined tape verifies) |
| Precision: "fewer than `n` admitted" must count only the admits after the key's last `wait` | [Write-ahead records](#write-ahead-records-and-the-open-set) issued / never-issued split; step 2 *issued* and *never issued* classes; consumption-table admission row; interrupted-call table row; T8 (a cut after a second-round first `admit` resumes as never issued) |

The version 10 line set is unchanged: `issue`, `timer`, `sleep`, `resume`, `interrupted`,
`honoured`, and the `ended` outcome `interrupted`. F1 changes a `verify` rule's text only.
