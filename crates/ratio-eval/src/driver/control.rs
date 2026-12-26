//! The scheduler's side of stage 11b (see [`crate::control`]): single-flight caches, clock and
//! budget readings, waits, `par_fold`'s deliveries, and the session store's writes at the end
//! of the turn.
//!
//! **Single flight.** The table holds, per key, the stored value (`turn` and `frame` scopes, in
//! memory, a heap slot each), or the **flight** computing it: its producer and its waiters,
//! parked without a slot. A producer that succeeds stores the value and answers every waiter
//! (a hit); one that fails or is cancelled promotes the first waiter in branch-path order, which
//! computes in its turn. A lookup whose wait would close a wait-for cycle
//! ([`crate::control::graph`]) computes without becoming a producer; a branch that looks up the
//! key it is computing raises `Invalid`. Every decision is an event on the turn sequence.
//!
//! **Replay** takes every decision from the tape (verified when it loaded): a recorded wait waits
//! for the recorded producer's end in this run (or takes its value at once if it has ended), a
//! recorded promotion promotes the recorded waiter, and a producer that ends otherwise than
//! recorded is a divergence. A session-store hit takes its value from the tape, unless the
//! value's type holds trusted text: then it must come from this session's own (sealed) store,
//! so a crafted tape cannot forge trusted text through a cache.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::task::Context;
use std::time::Duration;

use ratio_ir::Loc;

use super::{ForkRun, Scheduler, State, TaskId};
use crate::control::graph::{KeyDigest, OrderKey, Reach, WaitGraph, normalise, order_key};
use crate::control::{
    CacheAnswer, Changed, ClockKind, ControlReq, ControlRequest, Lookup, LookupKind, Note,
    ReadingKind, Scope, digest,
};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::fork::ForkKind;
use crate::heap::Charge;
use crate::host::EffectKey;
use crate::host::Host as _;
use crate::machine::{Outcome, Reading, Suspend};
use crate::tape::{CacheDecision, Event, Tape};
use crate::value::Value;

#[cfg(test)]
#[path = "../../tests/p2_golden/mod.rs"]
mod p2_golden;

/// A fold's answer: its accumulator, the outcomes delivered, whether `Stop` ended it, and
/// the labels of what decided the last two.
pub(crate) type FoldAnswer = Result<(Value, u32, bool, crate::labels::Labels), RtError>;

/// Where a cache lookup was made: the names the tape records it under.
struct Site {
    at: String,
    label: Arc<str>,
    name: String,
}

/// A budget reading from the caps a ledger or the tape holds.
fn reading_of(c: &crate::frame::Caps) -> Reading {
    Reading {
        tokens: c.tokens,
        cost: c.cost,
        wall: c.wall,
        steps: c.steps,
        model_calls: c.model_calls,
        tool_calls: c.tool_calls,
    }
}

/// What a parked task resumes with once it has a slot again.
#[derive(Debug)]
pub(super) enum Resumption {
    /// Its construct's branches are done.
    Joined(crate::fork::Joined),
    /// Its cache lookup is answered.
    Cache(CacheAnswer),
    /// Its `par_fold` is done.
    Fold(FoldAnswer),
}

/// A stored value.
#[derive(Debug)]
struct Entry {
    value: Value,
    /// The producer's lookup, as the tape names it.
    producer: String,
    expires: Option<i64>,
    resume_ttl: Option<i64>,
    _charge: Charge,
}

/// A key being computed.
#[derive(Debug)]
struct Flight {
    producer: TaskId,
    at: String,
    lookup: Box<Lookup>,
    /// The waiters, in branch-path order: their task and lookup.
    waiters: BTreeMap<OrderKey, (TaskId, Box<Lookup>)>,
}

/// A persistent entry to write at the end of the turn.
#[derive(Debug)]
struct Persist {
    package: Arc<str>,
    /// Its name in the store (keyed).
    key: String,
    /// Its type digest, hex.
    ty: String,
    expires: Option<i64>,
    resume_ttl: Option<i64>,
    /// Its labelled JSON.
    value: String,
}

#[derive(Debug)]
struct DeferredCacheEnd {
    id: TaskId,
    at: String,
    value: Option<(Value, Option<Value>)>,
    cancelled: bool,
    write_done: bool,
}

#[derive(Debug)]
struct RecordedSleep {
    point: (u64, u64),
    started: Duration,
    preferred: bool,
}

/// The turn's caches.
#[derive(Debug, Default)]
pub(super) struct Caches {
    entries: HashMap<KeyDigest, Entry>,
    flights: HashMap<KeyDigest, Flight>,
    graph: WaitGraph,
    /// `frame`-scoped keys by their frame, dropped when it closes.
    by_frame: HashMap<Arc<str>, Vec<KeyDigest>>,
    /// Waiting tasks: their key and lookup's `at`.
    waiting: HashMap<TaskId, (KeyDigest, String)>,
    /// Persistent entries to write at the end of the turn: package, key (hex), type digest,
    /// expiry and labelled JSON.
    /// One pending record per store key (a later one replaces it), with its sequence number.
    to_store: HashMap<String, (u64, Persist)>,
    /// The pending records' keys in the order they were written, oldest first (an entry whose
    /// sequence number no longer matches was replaced; the queue is compacted as it grows).
    to_store_order: std::collections::VecDeque<(u64, String)>,
    to_store_seq: u64,
    // ---- replay ----
    /// How each producer ended in this run (its `at`): the value, or none for a failure.
    replayed: HashMap<String, Option<Value>>,
    /// Tasks parked on a producer (by its `at`) in this run.
    parked_on: HashMap<String, Vec<(TaskId, Box<Lookup>)>>,
    /// Which producer each parked replay waiter waits for.
    parked_task: HashMap<TaskId, String>,
    /// The keys each task is the registered producer of (a task produces a handful at most:
    /// one per nested lookup on its stack).
    producing: HashMap<TaskId, Vec<KeyDigest>>,
    /// Failed producers of this replay and the head of their promotion chains, compressed as
    /// they are followed.
    chain: HashMap<String, String>,
    /// The payload bytes of `to_store`.
    to_store_bytes: usize,
    /// The producers of this run and their keys.
    replay_producers: HashMap<String, TaskId>,
    resume_sleeps: BTreeMap<TaskId, RecordedSleep>,
    #[cfg(test)]
    manual_sleeps: bool,
    resume_cache_ends: HashMap<KeyDigest, DeferredCacheEnd>,
    resume_cache_leaves: Vec<Event>,
    resume_state_reads: Vec<Arc<str>>,
}

/// The most stored values and flights one turn's caches hold at once (beyond the heap charge
/// every entry pays).
const MAX_ENTRIES: usize = 1 << 16;

/// The index of the outcome a fold delivers next to its `step`, if one is due and `step` is
/// idle: in index order, the next index once it has ended; in completion order, the next
/// that ended (live) or the next recorded (replay).
fn due_outcome(f: &mut ForkRun, replaying: bool, tape: Option<&dyn Tape>) -> Option<u32> {
    let fold = f.fold.as_mut()?;
    if fold.busy || fold.over || f.closed {
        return None;
    }
    let ForkKind::Fold { completion } = f.info.kind else {
        return None;
    };
    let ended = |i: u32| f.results.get(i as usize).is_some_and(Option::is_some);
    if !completion {
        return Some(fold.delivered).filter(|&i| ended(i));
    }
    if !replaying {
        if let Some(order) = fold.order.take() {
            let delivered = order
                .into_iter()
                .take(fold.delivered as usize)
                .collect::<HashSet<_>>();
            fold.completed.retain(|index| !delivered.contains(index));
        }
        return fold.completed.pop_front();
    }
    let order = fold
        .order
        .get_or_insert_with(|| tape.map(|t| t.fold_order(&f.id)).unwrap_or_default());
    order
        .get(fold.delivered as usize)
        .copied()
        .filter(|&i| ended(i))
}

impl Scheduler {
    /// A stage 11b request from task `id`.
    pub(super) fn control(&mut self, id: TaskId, req: ControlReq, cx: &mut Context<'_>) {
        self.answer_control(id, req, cx);
        if self.replaying() {
            self.replay_cancel_after(id);
        }
    }

    /// In replay, a cancellation recorded at the point a request was made is delivered once the
    /// request is answered, as recording answered it (at once) before the cancellation came:
    /// a lookup's recorded decision is taken first (a producer registered, then cancelled; a
    /// waiter parked, then leaving its wait), so every recorded cache event has its run.
    fn replay_cancel_after(&mut self, id: TaskId) {
        let Some(due) = self.replay_due(id) else {
            return;
        };
        if self.resuming() && matches!(self.tasks[id].state, State::ResumeWait) {
            // A recorded cancellation ends the parked control request before it can be
            // dispatched again at the live switch.
            self.caches.resume_sleeps.remove(&id);
            self.recover_reached_resume_cancellation(id, due);
            self.release_resume_parked(id);
            return;
        }
        if !matches!(self.tasks[id].state, State::CacheWait) {
            return self.deliver_replay(id);
        }
        self.consume_resume_cancellation(id, due);
        self.leave_wait(id);
        if due == 0 {
            self.tasks[id].cancelled = true;
        } else {
            self.tasks[id].scopes.retain(|(s, _, _)| s.id != due);
            self.tasks[id].scope_cancel = Some(due);
        }
        let e = self.cancelled_error(id);
        self.tasks[id].state = State::NeedSlot(Some(Resumption::Cache(CacheAnswer::Fail(e))));
        let order = self.tasks[id].order.clone();
        self.queue.insert((0, order), id);
    }

    fn answer_control(&mut self, id: TaskId, req: ControlReq, cx: &mut Context<'_>) {
        self.tasks[id].state = State::Ready;
        match req {
            ControlReq::Cache(l) => self.cache_lookup(id, l),
            ControlReq::Clock { at, kind } => self.control_clock(id, at, kind),
            ControlReq::Sleep { micros } => self.control_sleep(id, micros, cx),
            ControlReq::Fit { at, rec } => self.control_fit(id, at, rec),
            ControlReq::Select { at, rec, labelled } => {
                self.control_select(id, at, rec, labelled);
            }
            ControlReq::Reading { at, kind } => self.control_reading(id, at, kind),
        }
    }

    fn park_control(&mut self, id: TaskId, req: ControlReq) {
        self.park_for_resume(id, Suspend::Control(ControlRequest(req)));
    }

    /// A clock reading: taken from the tape in replay, else from the host's wall clock and
    /// recorded.
    fn control_clock(&mut self, id: TaskId, at: EffectKey, kind: ClockKind) {
        let key = at.to_string();
        let reading = if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            let Some(r) = t.clock(&key) else {
                if self.resuming() {
                    return self.park_control(id, ControlReq::Clock { at, kind });
                }
                let msg = format!("the tape has no clock reading for `{key}`");
                self.abort = Some(self.fault(id, &msg));
                return;
            };
            r
        } else {
            let c = self.host.wall_clock();
            let offset = c.offset_minutes.clamp(-24 * 60, 24 * 60);
            self.record(Event::Clock {
                key,
                micros: c.utc_micros,
                offset,
            });
            (c.utc_micros, offset)
        };
        let _ = kind == ClockKind::Now;
        if let Some(m) = &mut self.tasks[id].machine {
            m.clock_answer(reading.0, reading.1);
        }
    }

    /// A `time.sleep` of `micros`: a replay never waits; live, the task sleeps until the
    /// bound timer fires (at the deadline at the latest).
    fn control_sleep(&mut self, id: TaskId, micros: i64, cx: &mut Context<'_>) {
        let point = self.point(id);
        let recorded = self
            .caches
            .resume_sleeps
            .remove(&id)
            .filter(|sleep| sleep.point == point);
        if self.resuming() && recorded.is_none() {
            let branch = &self.tasks[id].label;
            if let Some(tape) = &self.tape
                && let Some(started) = tape.sleep_started(branch, point)
            {
                let preferred = tape.sleep_followed_by_progress(branch, point);
                self.caches.resume_sleeps.insert(
                    id,
                    RecordedSleep {
                        point,
                        started,
                        preferred,
                    },
                );
            }
            return self.park_control(id, ControlReq::Sleep { micros });
        }
        if self.replaying() {
            // A replay never waits.
            if let Some(m) = &mut self.tasks[id].machine {
                m.sleep_done();
            }
            return;
        }
        // Where and when the sleep started (version 10): a resumed turn ends it there.
        let now = self.host.now();
        let mut d = Duration::from_micros(u64::try_from(micros).unwrap_or(0));
        if let Some(sleep) = recorded {
            let at = crate::tape::resume_clock::deadline_at(
                self.started,
                self.elapsed_before,
                sleep.started,
                d,
            );
            d = at.saturating_duration_since(now);
        } else {
            let (effects, steps) = point;
            let us = self.tape_us(now);
            self.record(Event::Sleep {
                branch: self.tasks[id].label.to_string(),
                effects,
                steps,
                us,
            });
        }
        // A wait ends at the deadline at the latest (its scope fires there), and at the
        // earlier of the host's timer and Ratio's own clock.
        if let Some(dl) = self.deadline(id) {
            d = d.min(dl.saturating_duration_since(self.host.now()));
        }
        #[cfg(not(test))]
        let mut timer = self.bound_timer(d);
        #[cfg(test)]
        let mut timer = if self.caches.manual_sleeps {
            // The width golden drives the whole wait, including Ratio's fallback clock.
            Box::pin(std::future::pending()) as crate::host::HostFuture<()>
        } else {
            self.bound_timer(d)
        };
        if timer.as_mut().poll(cx).is_ready() {
            if let Some(m) = &mut self.tasks[id].machine {
                m.sleep_done();
            }
        } else {
            self.tasks[id].state = State::Sleep(timer);
        }
    }

    /// Release one tier of recorded sleeps when replay cannot otherwise progress.
    pub(super) fn release_resume_sleeps(&mut self) -> bool {
        for preferred in [true, false] {
            let ready = self
                .caches
                .resume_sleeps
                .iter()
                .filter(|(_, sleep)| sleep.preferred == preferred)
                .map(|(&id, _)| id)
                .collect::<Vec<_>>();
            let mut progressed = false;
            for id in ready {
                if self.release_resume_parked(id) {
                    progressed = true;
                } else {
                    self.caches.resume_sleeps.remove(&id);
                }
            }
            if progressed {
                return true;
            }
        }
        false
    }

    /// Arm open timeout scopes and stream grace periods after switching live.
    pub(super) fn activate_resume_timers(&mut self) {
        let now = self.host.now();
        for id in 0..self.tasks.len() {
            let task = &mut self.tasks[id];
            for (scope, at, timer) in &mut task.scopes {
                if task.resume_new_scopes.remove(&scope.id) {
                    let duration = Duration::from_micros(u64::try_from(scope.micros).unwrap_or(0));
                    *at = now.checked_add(duration).unwrap_or(now);
                }
                if timer.is_none() {
                    *timer = Some(if *at <= now {
                        Box::pin(std::future::ready(()))
                    } else {
                        self.host.timer(*at)
                    });
                }
            }
        }
        self.activate_stream_grace();
    }

    /// A `model.fit`'s decision: checked against the tape in replay, else recorded.
    fn control_fit(&mut self, id: TaskId, at: EffectKey, rec: crate::tape::FitRec) {
        let key = at.to_string();
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            let msg = match t.fit(&key) {
                None if self.resuming() => {
                    return self.park_control(id, ControlReq::Fit { at, rec });
                }
                None => Some(format!("the tape has no fit decision for `{key}`")),
                Some(r) if r == rec => None,
                Some(r) => Some(format!(
                    "the fit at `{key}` is {rec:?}, but the tape recorded {r:?}"
                )),
            };
            if let Some(msg) = msg {
                self.abort = Some(self.diverged(id, &msg, Loc::default()));
                return;
            }
        } else {
            self.record(Event::Fit { key, rec });
        }
        self.answer_fit(id);
    }

    /// A `model.examples`' choice: checked against the tape in replay, else recorded.
    fn control_select(
        &mut self,
        id: TaskId,
        at: EffectKey,
        rec: crate::tape::SelectRec,
        labelled: bool,
    ) {
        // The pool's digest as the tape names it: keyed in a headless tape when the
        // pool holds labelled data, so a guess cannot be checked against a secret.
        let key = at.to_string();
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            let Some(expected) = t.select(&key) else {
                if self.resuming() {
                    return self.park_control(id, ControlReq::Select { at, rec, labelled });
                }
                let msg = format!("the tape has no example choice for `{key}`");
                self.abort = Some(self.diverged(id, &msg, Loc::default()));
                return;
            };
            let mut rec = rec;
            rec.pool = t.name(&rec.pool, labelled);
            if !expected.same_choice(&rec) {
                let msg = format!(
                    "the choice of examples at `{key}` is {rec:?}, but the tape recorded {expected:?}"
                );
                self.abort = Some(self.diverged(id, &msg, Loc::default()));
                return;
            }
        } else {
            let mut rec = rec;
            if let Some(t) = &self.tape {
                rec.pool = t.name(&rec.pool, labelled);
            }
            self.record(Event::Select { key, rec });
        }
        self.answer_fit(id);
    }

    /// Answers a `fit` or a `select` request: the decision stands.
    fn answer_fit(&mut self, id: TaskId) {
        if let Some(m) = &mut self.tasks[id].machine {
            m.fit_answer();
        }
    }

    /// A budget reading (`left` or `spent`): taken from the tape in replay, else read from
    /// the frame's ledgers and recorded.
    fn control_reading(&mut self, id: TaskId, at: EffectKey, kind: ReadingKind) {
        let key = at.to_string();
        let r = if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            let Some(c) = t.reading(&key) else {
                if self.resuming() {
                    return self.park_control(id, ControlReq::Reading { at, kind });
                }
                let msg = format!("the tape has no budget reading for `{key}`");
                self.abort = Some(self.fault(id, &msg));
                return;
            };
            reading_of(&c)
        } else {
            let Some(r) = self.read_budget(id, key, kind) else {
                return;
            };
            r
        };
        if let Some(m) = &mut self.tasks[id].machine {
            m.reading_answer(r);
        }
    }

    /// Reads the budget of task `id`'s frame and records the reading under `key`.
    fn read_budget(&mut self, id: TaskId, key: String, kind: ReadingKind) -> Option<Reading> {
        let frame = self.tasks[id].machine.as_ref()?.frame().clone();
        let elapsed = u64::try_from(
            self.host
                .now()
                .saturating_duration_since(self.started)
                .saturating_add(self.elapsed_before)
                .as_micros(),
        )
        .unwrap_or(u64::MAX);
        let r = match kind {
            ReadingKind::Left => {
                let c = frame.ledgers.remaining(frame.node);
                Reading {
                    wall: frame.scope.budget.wall.map(|w| w.saturating_sub(elapsed)),
                    ..reading_of(&c)
                }
            }
            ReadingKind::Spent => Reading::spent(frame.ledgers.spent(frame.node), elapsed),
        };
        self.record(Event::Reading {
            key,
            frame: frame.path.to_string(),
            kind: if kind == ReadingKind::Left {
                "left"
            } else {
                "spent"
            }
            .to_owned(),
            values: crate::frame::Caps {
                tokens: r.tokens,
                cost: r.cost,
                wall: r.wall,
                steps: r.steps,
                model_calls: r.model_calls,
                tool_calls: r.tool_calls,
            },
        });
        Some(r)
    }

    // ---- caches ----

    /// How the tape names a key.
    fn cache_name(&self, l: &Lookup) -> String {
        let text = crate::tape::hex(&l.key);
        match &self.tape {
            Some(t) => t.name(&text, !l.labels.is_empty()),
            None => text,
        }
    }

    fn answer(&mut self, id: TaskId, a: CacheAnswer) {
        self.tasks[id].state = State::Ready;
        if let Some(m) = &mut self.tasks[id].machine {
            m.cache_answer(a);
        }
    }

    /// Parks task `id` on a lookup: it gives its slot back until it is answered.
    fn park_waiter(&mut self, id: TaskId) {
        self.release_slot(id);
        self.tasks[id].state = State::CacheWait;
    }

    /// Answers a parked waiter once it has a slot back (ahead of other waiters).
    fn wake(&mut self, id: TaskId, a: CacheAnswer) {
        self.caches.waiting.remove(&id);
        self.tasks[id].state = State::NeedSlot(Some(Resumption::Cache(a)));
        let order = self.tasks[id].order.clone();
        self.queue.insert((0, order), id);
    }

    fn invalid(&self, id: TaskId, message: &str, loc: Loc) -> RtError {
        let p = Arc::clone(self.machine_of(id).prepared());
        raise(&p, Kind::Invalid, message, crate::labels::Labels::NONE, loc)
    }

    fn cache_lookup(&mut self, id: TaskId, l: Box<Lookup>) {
        let site = Site {
            at: l.at.to_string(),
            label: Arc::clone(&self.tasks[id].label),
            name: self.cache_name(&l),
        };
        if self.producing(id, &l.key) {
            let e = self.invalid(id, "a branch looked up a key it is computing itself", l.loc);
            return self.answer(id, CacheAnswer::Fail(e));
        }
        if self.replaying() {
            return self.replay_lookup(id, l, &site.at);
        }
        let now = self.host.wall_clock().utc_micros;
        if let Some(v) = self.turn_hit(&l, now, &site) {
            return self.answer(id, CacheAnswer::Value(v));
        }
        if let Some(v) = self.store_hit(&l, now, &site) {
            return self.answer(id, CacheAnswer::Stored(v, crate::labels::Labels::NONE));
        }
        let Some(l) = self.wait_on_flight(id, l, &site) else {
            return;
        };
        if self.caches.flights.len() + self.caches.entries.len() >= MAX_ENTRIES {
            let e = self.invalid(id, "too many cache entries in one turn", l.loc);
            return self.answer(id, CacheAnswer::Fail(e));
        }
        self.produce(id, l, site);
    }

    /// A stored value of this turn; an expired one is dropped.
    fn turn_hit(&mut self, l: &Lookup, now: i64, site: &Site) -> Option<Value> {
        let e = self.caches.entries.get(&l.key)?;
        if e.expires.is_none_or(|x| x > now) {
            let (v, from) = (e.value.clone(), e.producer.clone());
            self.record(Event::CacheHit {
                at: site.at.clone(),
                branch: site.label.to_string(),
                cache: site.name.clone(),
                from,
            });
            return Some(v);
        }
        self.caches.entries.remove(&l.key);
        None
    }

    /// A value of the session's store.
    fn store_hit(&self, l: &Lookup, now: i64, site: &Site) -> Option<String> {
        if !l.kind.persistent() {
            return None;
        }
        let r = self
            .store
            .as_ref()?
            .cache_get(&self.store_key(l), now)
            .filter(|r| r.ty == l.type_hex)?;
        let labels = crate::control::store::text_labels(&r.value);
        if let Some(t) = &self.tape {
            t.cache_value(&site.at, &r.value, labels);
        }
        self.record(Event::CacheHit {
            at: site.at.clone(),
            branch: site.label.to_string(),
            cache: site.name.clone(),
            from: "store".to_owned(),
        });
        Some(r.value)
    }

    /// A key being computed: wait for its producer, unless waiting would close a cycle (then
    /// compute without registering). Returns the lookup back when its key is not being
    /// computed; `None` when the lookup has been answered or parked.
    fn wait_on_flight(&mut self, id: TaskId, l: Box<Lookup>, site: &Site) -> Option<Box<Lookup>> {
        let Some(f) = self.caches.flights.get(&l.key) else {
            return Some(l);
        };
        let producer = f.at.clone();
        let norm = normalise(&site.label);
        if self.caches.graph.reaches(&l.key, &norm) == Reach::Cycle {
            self.record(Event::CacheCycle {
                at: site.at.clone(),
                branch: site.label.to_string(),
                cache: site.name.clone(),
                producer,
            });
            self.answer(id, CacheAnswer::Compute { registered: false });
            return None;
        }
        self.record(Event::CacheWait {
            at: site.at.clone(),
            branch: site.label.to_string(),
            cache: site.name.clone(),
            producer,
        });
        self.caches.graph.add_wait(norm.clone(), l.key);
        self.caches.waiting.insert(id, (l.key, site.at.clone()));
        let key = l.key;
        if let Some(f) = self.caches.flights.get_mut(&key) {
            f.waiters.insert(order_key(&norm), (id, l));
        }
        self.park_waiter(id);
        None
    }

    /// A miss: this branch produces the value.
    fn produce(&mut self, id: TaskId, l: Box<Lookup>, site: Site) {
        self.record(Event::CacheMiss {
            at: site.at.clone(),
            branch: site.label.to_string(),
            cache: site.name,
        });
        self.caches
            .graph
            .set_producer(l.key, &normalise(&site.label));
        self.insert_flight(
            l.key,
            Flight {
                producer: id,
                at: site.at,
                lookup: l,
                waiters: BTreeMap::new(),
            },
        );
        self.answer(id, CacheAnswer::Compute { registered: true });
    }

    /// Whether task `id` produces `key` in this replay.
    fn producing(&self, id: TaskId, key: &KeyDigest) -> bool {
        !self.caches.resume_cache_ends.contains_key(key)
            && self
                .caches
                .flights
                .get(key)
                .is_some_and(|f| f.producer == id)
    }

    /// The store's name for a persistent entry: keyed with the session's key, so the journal
    /// never holds a plain digest of a (possibly secret) key.
    fn store_key(&self, l: &Lookup) -> String {
        self.store
            .as_ref()
            .map_or_else(String::new, |s| s.entry_key(&l.key))
    }

    // ---- replay ----

    fn replay_lookup(&mut self, id: TaskId, l: Box<Lookup>, at: &str) {
        let Some(t) = self.tape.clone() else { return };
        match t.cache_decision(at) {
            Some(CacheDecision::Miss) => {
                if self
                    .caches
                    .resume_cache_ends
                    .get(&l.key)
                    .is_some_and(|end| !end.write_done)
                {
                    self.caches.resume_cache_ends.remove(&l.key);
                }
                self.caches.replay_producers.insert(at.to_owned(), id);
                self.insert_flight(
                    l.key,
                    Flight {
                        producer: id,
                        at: at.to_owned(),
                        lookup: l,
                        waiters: BTreeMap::new(),
                    },
                );
                self.answer(id, CacheAnswer::Compute { registered: true });
            }
            Some(CacheDecision::Cycle) => {
                self.answer(id, CacheAnswer::Compute { registered: false });
            }
            Some(CacheDecision::Hit { from }) if from == "store" => {
                self.replay_store_hit(id, &l, at, &t);
            }
            Some(CacheDecision::Wait { producer: from }) => {
                if self.replay_due(id).is_some() {
                    // Cancelled right here when recorded (before its producer ended, whatever
                    // this run's order): it only waits, and leaves.
                    if self.resuming() {
                        self.caches.parked_task.insert(id, from.clone());
                        self.caches.parked_on.entry(from).or_default().push((id, l));
                    }
                    return self.park_waiter(id);
                }
                self.replay_wait(id, l, at, &from);
            }
            Some(CacheDecision::Hit { from }) => {
                if self.replay_due(id).is_some() && !self.resuming() {
                    return self.park_waiter(id);
                }
                self.replay_wait(id, l, at, &from);
            }
            None => {
                if self.resuming() {
                    return self.park_control(id, ControlReq::Cache(l));
                }
                let msg = format!("the tape has no decision for the cache lookup `{at}`");
                self.abort = Some(self.fault(id, &msg));
            }
        }
    }

    /// Points every producer `passed` on a promotion chain at its head `target`.
    fn compress(&mut self, passed: &[String], target: &str) {
        for p in passed {
            self.caches.chain.insert(p.clone(), target.to_owned());
        }
    }

    /// A recorded wait (or hit) for the producer `from`: its value if it has succeeded in this
    /// run; computing if it failed and this lookup was the one promoted; else parked on it.
    fn replay_wait(&mut self, id: TaskId, l: Box<Lookup>, at: &str, from: &str) {
        let Some(t) = self.tape.clone() else { return };
        let mut target = from.to_owned();
        let mut passed: Vec<String> = Vec::new();
        // Follow the recorded promotions past producers that failed in this run (compressing
        // the chain as it goes, so every lookup follows each link at most once in all).
        loop {
            if let Some(head) = self.caches.chain.get(&target)
                && *head != target
            {
                passed.push(std::mem::replace(&mut target, head.clone()));
                continue;
            }
            match self.caches.replayed.get(&target) {
                Some(Some(v)) => {
                    let v = v.clone();
                    self.compress(&passed, &target);
                    return self.answer(id, CacheAnswer::Value(v));
                }
                Some(None) => match t.cache_promotion(&target) {
                    Some(next) if next == at => {
                        self.compress(&passed, &target);
                        self.caches.replay_producers.insert(at.to_owned(), id);
                        self.insert_flight(
                            l.key,
                            Flight {
                                producer: id,
                                at: at.to_owned(),
                                lookup: l,
                                waiters: BTreeMap::new(),
                            },
                        );
                        return self.answer(id, CacheAnswer::Compute { registered: true });
                    }
                    Some(next) => passed.push(std::mem::replace(&mut target, next)),
                    None => {
                        let msg = format!(
                            "the producer `{target}` failed and the tape promotes no waiter"
                        );
                        self.abort = Some(self.fault(id, &msg));
                        return;
                    }
                },
                None => break,
            }
        }
        self.compress(&passed, &target);
        self.caches
            .parked_on
            .entry(target.clone())
            .or_default()
            .push((id, l));
        self.caches.parked_task.insert(id, target);
        self.park_waiter(id);
    }

    fn replay_store_hit(
        &mut self,
        id: TaskId,
        l: &Lookup,
        at: &str,
        t: &Arc<dyn crate::tape::Tape>,
    ) {
        let ty = l.ty.unwrap_or(0);
        let trusted = {
            let p = self.machine_of(id).prepared();
            digest::holds_trusted_text(p, ty)
        };
        // This session's own (sealed) entry for the key, if it holds one.
        let own = self.store.clone().and_then(|store| {
            let now = self.host.wall_clock().utc_micros;
            let r = store.cache_get(&self.store_key(l), now)?;
            (r.ty == l.type_hex).then_some(r.value)
        });
        let from_tape = if trusted {
            None
        } else {
            match t.cached_value(at) {
                Some(Ok((text, labels))) => {
                    // The tape's value keeps its labels and gains those of this session's own
                    // entry: a tape can add labels, never remove them.
                    let gained = own.as_deref().map_or(
                        crate::labels::Labels::NONE,
                        crate::control::store::text_labels,
                    );
                    Some((text, labels | gained))
                }
                Some(Err(_)) | None => None,
            }
        };
        // Trusted text (or a redacted body) only from this session's sealed store.
        let text = from_tape.or_else(|| own.map(|t| (t, crate::labels::Labels::NONE)));
        if let Some((text, labels)) = text {
            self.answer(id, CacheAnswer::Stored(text, labels));
        } else {
            let msg = format!(
                "the session-cache hit `{at}` cannot be replayed: its value holds trusted text \
                 (or was redacted) and this session's store does not hold it"
            );
            self.abort = Some(self.fault(id, &msg));
        }
    }

    /// A producer ended in a replay: checked against the tape; its waiters in this run are
    /// answered or follow the recorded promotion.
    fn replay_end(
        &mut self,
        id: TaskId,
        at: &str,
        value: Option<&Value>,
        cancelled: bool,
        expected: Option<&str>,
    ) {
        let Some(t) = self.tape.clone() else { return };
        let outcome = match (&value, cancelled) {
            (Some(_), _) => "ok",
            (None, true) => "cancelled",
            (None, false) => "failed",
        };
        if expected != Some(outcome) {
            let msg = format!("the cache producer `{at}` ended `{outcome}`, not as on the tape");
            self.abort = Some(self.fault(id, &msg));
            return;
        }
        self.caches.replayed.insert(at.to_owned(), value.cloned());
        self.caches.replay_producers.remove(at);
        let parked = self.caches.parked_on.remove(at).unwrap_or_default();
        for (w, l) in parked {
            self.caches.parked_task.remove(&w);
            let wat = l.at.to_string();
            let from = at.to_owned();
            // Re-resolve: a value, a promotion of this waiter, or a wait on the next producer.
            self.tasks[w].state = State::Ready;
            match value {
                Some(v) => self.wake(w, CacheAnswer::Value(v.clone())),
                None => match t.cache_promotion(&from) {
                    Some(next) if next == wat => {
                        self.caches.replay_producers.insert(wat.clone(), w);
                        self.insert_flight(
                            l.key,
                            Flight {
                                producer: w,
                                at: wat,
                                lookup: l,
                                waiters: BTreeMap::new(),
                            },
                        );
                        self.wake(w, CacheAnswer::Compute { registered: true });
                    }
                    Some(next) => {
                        self.tasks[w].state = State::CacheWait;
                        self.caches.parked_task.insert(w, next.clone());
                        self.caches.parked_on.entry(next).or_default().push((w, l));
                    }
                    None => {
                        let msg =
                            format!("the producer `{from}` failed and the tape promotes no waiter");
                        self.abort = Some(self.fault(w, &msg));
                    }
                },
            }
        }
    }

    /// Replay reports a missing cache outcome separately from a recorded failure. A
    /// completed failure may still need its promotion recorded after the cut.
    fn cache_end_on_prefix(&self, at: &str, outcome: &str) -> (Option<String>, Option<bool>) {
        let Some(tape) = self.tape.as_ref().filter(|t| t.replaying()) else {
            return (None, None);
        };
        let expected = tape.cache_outcome(at);
        let defer = if tape.resuming() && expected.is_none() {
            Some(true)
        } else if tape.resuming()
            && outcome != "ok"
            && expected.as_deref() == Some(outcome)
            && tape.cache_promotion(at).is_none()
        {
            Some(false)
        } else {
            None
        };
        (expected, defer)
    }

    /// Transfer still-parked replay waiters to the live wait graph before releasing tasks.
    pub(super) fn activate_resume_caches(&mut self) {
        if let Some(tape) = self.tape.clone() {
            for package in std::mem::take(&mut self.caches.resume_state_reads) {
                self.record(Event::StateRead {
                    digest: self.state_digest(tape.as_ref(), &package),
                    package: package.to_string(),
                });
            }
        }
        let now = self.host.wall_clock().utc_micros;
        for entry in self.caches.entries.values_mut() {
            if let Some(ttl) = entry.resume_ttl.take() {
                entry.expires = now.checked_add(ttl);
            }
        }
        for (_, entry) in self.caches.to_store.values_mut() {
            if let Some(ttl) = entry.resume_ttl.take() {
                entry.expires = now.checked_add(ttl);
            }
        }
        for (&key, flight) in &self.caches.flights {
            let producer = normalise(&self.tasks[flight.producer].label);
            self.caches.graph.set_producer(key, &producer);
        }
        for (target, waiters) in std::mem::take(&mut self.caches.parked_on) {
            for (id, lookup) in waiters {
                if !matches!(self.tasks[id].state, State::CacheWait) {
                    continue;
                }
                let key = lookup.key;
                let Some(flight) = self.caches.flights.get_mut(&key).filter(|f| f.at == target)
                else {
                    self.abort = Some(self.fault(id, "a resumed cache wait has no producer"));
                    continue;
                };
                let branch = normalise(&self.tasks[id].label);
                self.caches.graph.add_wait(branch.clone(), key);
                self.caches.waiting.insert(id, (key, lookup.at.to_string()));
                flight.waiters.insert(order_key(&branch), (id, lookup));
            }
        }
        self.caches.parked_task.clear();
        self.caches.replay_producers.clear();
        self.caches.replayed.clear();
        self.caches.chain.clear();
        for event in std::mem::take(&mut self.caches.resume_cache_leaves) {
            self.record(event);
        }
        let mut ends = std::mem::take(&mut self.caches.resume_cache_ends)
            .into_iter()
            .collect::<Vec<_>>();
        ends.sort_unstable_by(|(_, left), (_, right)| {
            (&self.tasks[left.id].order, &left.at).cmp(&(&self.tasks[right.id].order, &right.at))
        });
        for (key, end) in ends {
            if let Some((value, json)) = end.value {
                self.produced(end.id, key, &end.at, value, json);
            } else {
                self.live_cache_failure(key, &end.at, end.cancelled, end.write_done);
            }
        }
    }

    // ---- notes ----

    /// Reads what task `id`'s machine told the scheduler during its slice.
    pub(super) fn drain_notes(&mut self, id: TaskId) {
        let notes = match &mut self.tasks[id].machine {
            Some(m) => m.take_notes(),
            None => return,
        };
        for n in notes {
            match n {
                Note::Produced {
                    key,
                    at,
                    value,
                    json,
                } => self.produced(id, key, &at.to_string(), value, json),
                Note::Failed { key, at, cancelled } => {
                    self.producer_failed(id, key, &at.to_string(), cancelled);
                }
                Note::FrameClosed(path) => {
                    if let Some(keys) = self.caches.by_frame.remove(&path) {
                        for k in keys {
                            self.caches.entries.remove(&k);
                        }
                    }
                }
            }
        }
    }

    fn produced(
        &mut self,
        id: TaskId,
        key: KeyDigest,
        at: &str,
        value: Value,
        json: Option<Value>,
    ) {
        if self
            .caches
            .flights
            .get(&key)
            .is_none_or(|flight| flight.at != at)
        {
            return;
        }
        let (expected, defer) = self.cache_end_on_prefix(at, "ok");
        if let Some(write_done) = defer {
            self.unindex(id, &key);
            self.caches.resume_cache_ends.insert(
                key,
                DeferredCacheEnd {
                    id,
                    at: at.to_owned(),
                    value: Some((value, json)),
                    cancelled: false,
                    write_done,
                },
            );
            return;
        }
        let Some(f) = self.remove_flight(&key) else {
            return;
        };
        if self.replaying() {
            self.replay_end(id, at, Some(&value), false, expected.as_deref());
            if self.resuming() {
                self.persist_cache(&f.lookup, json, true);
            }
            self.store_entry(&f.lookup, at, value);
            return;
        }
        let name = self.cache_name(&f.lookup);
        self.record(Event::CacheDone {
            at: at.to_owned(),
            cache: name,
            outcome: "ok".to_owned(),
        });
        self.caches.graph.clear_producer(&key);
        for (_, (w, wl)) in f.waiters {
            self.caches
                .graph
                .remove_wait(&normalise(&self.tasks[w].label));
            let _ = wl;
            self.wake(w, CacheAnswer::Value(value.clone()));
        }
        self.persist_cache(&f.lookup, json, false);
        self.store_entry(&f.lookup, at, value);
    }

    /// A persistent entry is written to the session's store at the end of the turn.
    fn persist_cache(&mut self, lookup: &Lookup, json: Option<Value>, resuming: bool) {
        if lookup.kind.persistent()
            && let Some(j) = json
            && let Some(text) =
                crate::control::store::encode_json(&j, crate::control::store::MAX_CACHE_BYTES)
        {
            let expires = if resuming {
                None
            } else {
                let now = self.host.wall_clock().utc_micros;
                lookup.ttl.and_then(|t| now.checked_add(t))
            };
            let key = self.store_key(lookup);
            // The store keeps at most 1 MiB of entries (the oldest go first): so does what
            // waits to be written.
            self.queue_store(Persist {
                package: Arc::clone(&lookup.package),
                key,
                ty: lookup.type_hex.clone(),
                expires,
                resume_ttl: if resuming { lookup.ttl } else { None },
                value: text,
            });
        }
    }

    /// Queues a persistent entry for the end of the turn: one per store key (a later write
    /// replaces an earlier one), and at most what the store keeps (1 MiB, the oldest going
    /// first), in amortised constant time per write.
    fn queue_store(&mut self, e: Persist) {
        if self.store.is_none() {
            return;
        }
        let c = &mut self.caches;
        c.to_store_seq += 1;
        let seq = c.to_store_seq;
        c.to_store_bytes += e.value.len();
        let key = e.key.clone();
        if let Some((_, old)) = c.to_store.insert(key.clone(), (seq, e)) {
            c.to_store_bytes -= old.value.len();
        }
        c.to_store_order.push_back((seq, key));
        while c.to_store_bytes > crate::control::store::MAX_CACHE_BYTES {
            let Some((s, k)) = c.to_store_order.pop_front() else {
                break;
            };
            if c.to_store.get(&k).is_some_and(|(x, _)| *x == s)
                && let Some((_, old)) = c.to_store.remove(&k)
            {
                c.to_store_bytes -= old.value.len();
            }
        }
        // Replaced records leave stale keys in the queue: compacted once they outnumber the
        // live ones, so the queue stays within twice the records pending.
        if c.to_store_order.len() > 2 * c.to_store.len() + 16 {
            let live = &c.to_store;
            c.to_store_order
                .retain(|(s, k)| live.get(k).is_some_and(|(x, _)| x == s));
        }
    }

    /// Keeps a produced value for the rest of the turn (or its frame), a heap slot each.
    fn store_entry(&mut self, l: &Lookup, at: &str, value: Value) {
        let heap = self.machine_of(0).heap().clone();
        let Ok(charge) = heap.alloc(crate::heap::cost::SLOT * 4) else {
            // Over the heap: the value is not kept (later lookups compute again).
            return;
        };
        let now = self.host.wall_clock().utc_micros;
        if matches!(l.kind, LookupKind::Cached(Scope::Frame)) {
            self.caches
                .by_frame
                .entry(Arc::clone(&l.frame))
                .or_default()
                .push(l.key);
        }
        let producer = at.to_owned();
        self.caches.entries.insert(
            l.key,
            Entry {
                value,
                producer,
                expires: if self.replaying() {
                    None
                } else {
                    l.ttl.and_then(|t| now.checked_add(t))
                },
                resume_ttl: if self.resuming() { l.ttl } else { None },
                _charge: charge,
            },
        );
    }

    fn producer_failed(&mut self, id: TaskId, key: KeyDigest, at: &str, cancelled: bool) {
        if self
            .caches
            .flights
            .get(&key)
            .is_none_or(|flight| flight.at != at)
        {
            return;
        }
        let outcome = if cancelled { "cancelled" } else { "failed" };
        let (expected, defer) = self.cache_end_on_prefix(at, outcome);
        if let Some(write_done) = defer {
            self.unindex(id, &key);
            self.caches.resume_cache_ends.insert(
                key,
                DeferredCacheEnd {
                    id,
                    at: at.to_owned(),
                    value: None,
                    cancelled,
                    write_done,
                },
            );
            return;
        }
        if self.replaying() {
            if self.remove_flight(&key).is_some() {
                self.replay_end(id, at, None, cancelled, expected.as_deref());
            }
            return;
        }
        self.live_cache_failure(key, at, cancelled, true);
    }

    fn live_cache_failure(&mut self, key: KeyDigest, at: &str, cancelled: bool, write_done: bool) {
        let Some(mut f) = self.remove_flight(&key) else {
            return;
        };
        let name = self.cache_name(&f.lookup);
        if write_done {
            self.record(Event::CacheDone {
                at: at.to_owned(),
                cache: name.clone(),
                outcome: if cancelled { "cancelled" } else { "failed" }.to_owned(),
            });
        }
        // Errors are not cached: the first waiter in branch-path order computes in its turn.
        let Some((_, (w, wl))) = f.waiters.pop_first() else {
            self.caches.graph.clear_producer(&key);
            return;
        };
        let wat = wl.at.to_string();
        self.record(Event::CachePromote {
            at: wat.clone(),
            cache: name,
            from: at.to_owned(),
        });
        let norm = normalise(&self.tasks[w].label);
        self.caches.graph.remove_wait(&norm);
        self.caches.graph.set_producer(key, &norm);
        self.insert_flight(
            key,
            Flight {
                producer: w,
                at: wat,
                lookup: wl,
                waiters: f.waiters,
            },
        );
        self.wake(w, CacheAnswer::Compute { registered: true });
    }

    /// A waiter was cancelled: only its wait ends.
    pub(super) fn leave_wait(&mut self, id: TaskId) {
        let Some((key, at)) = self.caches.waiting.remove(&id) else {
            // A replay waiter parked on a producer.
            if let Some(target) = self.caches.parked_task.remove(&id)
                && let Some(v) = self.caches.parked_on.get_mut(&target)
                && let Some(index) = v.iter().position(|(task, _)| *task == id)
            {
                let (_, lookup) = v.remove(index);
                let event = Event::CacheLeave {
                    at: lookup.at.to_string(),
                    cache: self.cache_name(&lookup),
                };
                if let Some(tape) = self.tape.as_ref().filter(|tape| tape.resuming())
                    && !tape.consume_prefix_event(&event)
                {
                    self.caches.resume_cache_leaves.push(event);
                }
            }
            return;
        };
        let norm = normalise(&self.tasks[id].label);
        self.caches.graph.remove_wait(&norm);
        let mut name = None;
        if let Some(f) = self.caches.flights.get_mut(&key) {
            f.waiters.remove(&order_key(&norm));
            name = Some(f.lookup.clone());
        }
        if let Some(l) = name {
            let cache = self.cache_name(&l);
            self.record(Event::CacheLeave { at, cache });
        }
    }

    /// A task ended while still the registered producer of a key (it cannot, since a producer
    /// unwinds through its frame; for safety): its flights fail.
    pub(super) fn orphaned(&mut self, id: TaskId) {
        let keys = self.caches.producing.remove(&id).unwrap_or_default();
        for k in keys {
            if let Some(at) = self.caches.flights.get(&k).map(|f| f.at.clone()) {
                self.producer_failed(id, k, &at, true);
            }
        }
    }

    /// Registers a flight (and its producer).
    fn insert_flight(&mut self, key: KeyDigest, f: Flight) {
        self.caches
            .producing
            .entry(f.producer)
            .or_default()
            .push(key);
        if let Some(old) = self.caches.flights.insert(key, f) {
            self.unindex(old.producer, &key);
        }
    }

    fn remove_flight(&mut self, key: &KeyDigest) -> Option<Flight> {
        let f = self.caches.flights.remove(key)?;
        self.unindex(f.producer, key);
        Some(f)
    }

    fn unindex(&mut self, task: TaskId, key: &KeyDigest) {
        if let Some(v) = self.caches.producing.get_mut(&task) {
            v.retain(|k| k != key);
            if v.is_empty() {
                self.caches.producing.remove(&task);
            }
        }
    }

    /// Records the stored state of every package of the program as the turn starts (by a
    /// digest, keyed when labelled in a headless tape), or, in replay, checks the replaying
    /// session's store against the record: state is always read from the session's sealed
    /// store, never from a tape, so a replay from another store diverges instead.
    pub(super) fn check_states(&mut self) {
        let Some(t) = self.tape.clone() else { return };
        let mut packages: Vec<Arc<str>> = self
            .machine_of(0)
            .prepared()
            .states
            .keys()
            .cloned()
            .collect();
        packages.sort();
        for package in packages {
            if t.replaying() {
                let expected = t.state_read(&package);
                if expected.is_none() && t.resuming() {
                    self.caches.resume_state_reads.push(package);
                    continue;
                }
                if expected.as_deref() != Some(self.state_digest(t.as_ref(), &package).as_str()) {
                    let msg =
                        format!("the stored state of `{package}` differs from the recorded turn's");
                    self.abort = Some(self.fault(0, &msg));
                    return;
                }
            } else {
                self.record(Event::StateRead {
                    digest: self.state_digest(t.as_ref(), &package),
                    package: package.to_string(),
                });
            }
        }
    }

    fn state_digest(&self, tape: &dyn Tape, package: &str) -> String {
        let record = self.store.as_ref().and_then(|s| s.state_get(package));
        let (text, labelled) = match &record {
            None => ("none".to_owned(), false),
            Some(r) => {
                let value = r.value.as_deref().unwrap_or("reset");
                let labelled = r
                    .value
                    .as_deref()
                    .is_some_and(|v| !crate::control::store::text_labels(v).is_empty());
                (format!("{}\n{value}", r.ty), labelled)
            }
        };
        tape.name(&text, labelled)
    }

    /// Missing startup state records must be written before running the root live.
    pub(super) fn resume_state_reads_pending(&self) -> bool {
        !self.caches.resume_state_reads.is_empty()
    }

    // ---- the end of the turn ----

    /// Writes the turn's persistent changes to the session's store: its `session` and `once`
    /// entries and each package's state that changed. A replay writes nothing.
    pub(super) fn commit(&mut self) {
        if self.replaying() {
            return;
        }
        let Some(store) = self.store.clone() else {
            return;
        };
        let mut pending = std::mem::take(&mut self.caches.to_store);
        for (seq, key) in std::mem::take(&mut self.caches.to_store_order) {
            if pending.get(&key).is_some_and(|(s, _)| *s == seq)
                && let Some((_, e)) = pending.remove(&key)
            {
                store.cache_put(&e.package, &e.key, &e.ty, e.expires, e.value);
            }
        }
        self.caches.to_store_bytes = 0;
        let m = self.machine_of(0);
        let p = Arc::clone(m.prepared());
        let heap = m.heap().clone();
        let states: Vec<(Arc<str>, crate::control::StateSlot)> = m
            .shared()
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, s)| s.changed != Changed::No)
            .map(|(k, s)| (Arc::clone(k), s.clone()))
            .collect();
        for (package, slot) in states {
            match slot.changed {
                Changed::Set(ty) => {
                    let Some(d) = digest::digest(&p, ty) else {
                        continue;
                    };
                    let Ok(j) = crate::json::encode(&p, &heap, &slot.value, ty, &[], 0) else {
                        continue;
                    };
                    // Labels make the text larger than the JSON `state.set` measured.
                    if let Some(text) = crate::control::store::encode_json(
                        &j,
                        6 * crate::control::store::MAX_STATE_BYTES,
                    ) {
                        store.state_put(
                            &package,
                            crate::control::store::StateRecord {
                                ty: crate::tape::hex(&d),
                                value: Some(text),
                            },
                        );
                    }
                }
                Changed::Reset => store.state_put(
                    &package,
                    crate::control::store::StateRecord {
                        ty: String::new(),
                        value: None,
                    },
                ),
                Changed::No => {}
            }
        }
    }

    // ---- par_fold ----

    /// Whether task `p`'s construct is a fold.
    pub(super) fn is_fold(&self, p: TaskId) -> bool {
        self.tasks[p]
            .fork
            .as_ref()
            .is_some_and(|f| matches!(f.info.kind, ForkKind::Fold { .. }))
    }

    /// Delivers the next outcome of task `p`'s fold to `step`, when one is due and `step` is
    /// idle: in index order, the next index once it has ended; in completion order, the next
    /// that ended (live) or the next recorded (replay).
    pub(super) fn fold_next(&mut self, p: TaskId) {
        let replaying = self.replaying();
        let tape = self.tape.clone();
        let Some(f) = &mut self.tasks[p].fork else {
            return;
        };
        let Some(idx) = due_outcome(f, replaying, tape.as_deref()) else {
            return;
        };
        if matches!(f.info.kind, ForkKind::Fold { completion: true })
            && let Some(tape) = tape.as_ref().filter(|tape| tape.resuming())
            && !tape.consume_prefix_fold(&f.id, idx)
        {
            return;
        }
        let Some(fold) = &mut f.fold else { return };
        let Some(slot) = f.results.get_mut(idx as usize) else {
            return;
        };
        let Some(outcome) = slot.take() else {
            return;
        };
        // Kept for the join's bookkeeping: delivered outcomes are not needed again.
        *slot = Some(Ok(Value::unit()));
        fold.busy = true;
        fold.delivered += 1;
        let acc = fold.acc.clone();
        let construct = f.id.to_string();
        let loc = f.info.loc;
        let completion = matches!(f.info.kind, ForkKind::Fold { completion: true });
        if completion && !replaying {
            self.record(Event::FoldDeliver {
                construct,
                index: idx,
            });
        }
        let step_id = self.step_task(p);
        let Some(s) = step_id else {
            self.abort = Some(self.fault(p, "a `par_fold`'s step could not be started"));
            return;
        };
        let step = self.tasks[p]
            .machine
            .as_ref()
            .and_then(crate::machine::Machine::fold_step);
        let (Some(step), Some(m)) = (step, self.tasks[s].machine.as_mut()) else {
            return;
        };
        m.fold_call(&step, acc, idx, outcome, loc);
        // `step` runs in the caller: it takes a slot ahead of the branches waiting to start.
        self.tasks[s].state = State::NeedSlot(None);
        let order = self.tasks[s].order.clone();
        self.queue.insert((0, order), s);
    }

    /// The step task of task `p`'s fold, made at its first delivery.
    fn step_task(&mut self, p: TaskId) -> Option<TaskId> {
        if let Some(s) = self.tasks[p]
            .fork
            .as_ref()
            .and_then(|f| f.fold.as_ref())
            .and_then(|f| f.step)
        {
            return Some(s);
        }
        let m = self.tasks[p].machine.as_ref()?.spawn_step()?;
        let label: Arc<str> = Arc::from(format!("{}|{}", m.frame().path, m.branch_path()));
        let (site, occ, node) = {
            let f = self.tasks[p].fork.as_ref()?;
            (f.info.site, f.info.occurrence, f.info.frame.node)
        };
        let id = self.tasks.len();
        let mut t = super::Task::new(None, Some(p), u32::MAX, node);
        let mut order = self.tasks[p].order.clone();
        order.extend([site, occ, u32::MAX]);
        t.order = order;
        t.inherited = self.deadline(p);
        t.in_callback = self.tasks[p].stream.is_some() || self.tasks[p].in_callback;
        t.label = Arc::clone(&label);
        t.state = State::Idle;
        t.fold_step = true;
        let mut m = m;
        if let Some(tape) = self.tape.as_ref().filter(|t| t.replaying()) {
            t.replay_cancel = tape.cancel_point(&label);
            if let Some(total) = tape.step_total(&label) {
                m.cap_steps(total);
            }
        }
        t.machine = Some(m);
        self.tasks.push(t);
        if let Some(fold) = self.tasks[p].fork.as_mut().and_then(|f| f.fold.as_mut()) {
            fold.step = Some(id);
        }
        Some(id)
    }

    /// A call of `step` ended (its machine reported `Done`).
    pub(super) fn fold_step_done(&mut self, s: TaskId, outcome: &Outcome) {
        self.release_slot(s);
        self.tasks[s].state = State::Idle;
        let Some(p) = self.tasks[s].parent else {
            return;
        };
        let read = match outcome {
            Outcome::Returned(v) => self.tasks[s]
                .machine
                .as_ref()
                .and_then(|m| m.read_fold(v))
                .ok_or_else(|| {
                    self.invalid(
                        s,
                        "`par_fold`'s step returned something other than a `Fold`",
                        Loc::default(),
                    )
                }),
            Outcome::Raised(e) => Err(e.clone()),
        };
        let mut cancel = false;
        if let Some(f) = &mut self.tasks[p].fork
            && let Some(fold) = &mut f.fold
        {
            fold.busy = false;
            match read {
                Ok((stop, acc, labels)) => {
                    fold.acc = acc;
                    fold.labels |= labels;
                    if stop {
                        fold.stopped = true;
                        fold.over = true;
                        cancel = true;
                    }
                }
                Err(e) => {
                    // A raise in `step` cancels the branches and propagates.
                    if f.failed.is_none() {
                        f.failed = Some((u32::MAX, e));
                    }
                    fold.over = true;
                    cancel = true;
                }
            }
        }
        if cancel {
            if !self.resuming()
                && let Some(f) = &mut self.tasks[p].fork
            {
                f.closed = true;
            }
            self.cancel_children(p);
        } else {
            self.fold_next(p);
        }
        self.maybe_join(p);
    }

    /// Whether task `p`'s fold is done: no `step` running, and every outcome delivered or the
    /// fold over.
    ///
    /// Called once every started branch has ended. What can still be delivered is; a fold
    /// whose construct was cancelled (closed) settles at once, whatever it had not delivered;
    /// and in replay a fold that cannot deliver what the tape recorded (an index past its
    /// branches, a delivery left out) is a divergence, never a wait.
    pub(super) fn fold_settled(&mut self, p: TaskId) -> bool {
        let state = |s: &Self| {
            s.tasks[p].fork.as_ref().and_then(|f| {
                f.fold.as_ref().map(|fold| {
                    (
                        fold.busy,
                        fold.over || f.failed.is_some() || fold.delivered >= f.info.count,
                        f.closed,
                    )
                })
            })
        };
        let Some((busy, done, _)) = state(self) else {
            return true;
        };
        if busy {
            return false;
        }
        if done {
            return true;
        }
        self.fold_next(p);
        let Some((busy, done, closed)) = state(self) else {
            return true;
        };
        if busy {
            return false;
        }
        // A replay cancels branches at their recorded points only, so a fold whose construct
        // is being cancelled ends with branches cancelled and outcomes undelivered.
        let cancelled = self.tasks[p].cancelled
            || self.tasks[p].fork.as_ref().is_some_and(|f| {
                f.children
                    .iter()
                    .flatten()
                    .any(|&c| self.tasks[c].cancelled)
            });
        if !done && !closed && !cancelled && self.replaying() {
            if self.resuming() {
                return false;
            }
            let msg = "a `par_fold`'s recorded deliveries cannot all be made: every branch has \
                       ended and the tape names no outcome left to deliver";
            self.abort = Some(self.fault(p, msg));
        }
        true
    }

    /// The fold's answer, and the step machine's steps, once it is settled.
    pub(super) fn fold_result(&mut self, p: TaskId) -> (FoldAnswer, u64) {
        let Some(f) = &mut self.tasks[p].fork else {
            return (Err(self.fault(p, "no fold")), 0);
        };
        let failed = f.failed.take();
        let Some(fold) = &mut f.fold else {
            return (Err(self.fault(p, "no fold")), 0);
        };
        let r = match failed {
            Some((_, e)) => Err(e),
            None => Ok((fold.acc.clone(), fold.delivered, fold.stopped, fold.labels)),
        };
        let mut steps = 0;
        if let Some(s) = fold.step.take() {
            steps = self.tasks[s]
                .machine
                .as_ref()
                .map_or(0, crate::machine::Machine::steps);
            let label = self.tasks[s].label.to_string();
            let checked = self
                .tape
                .as_ref()
                .filter(|t| t.replaying() && (!t.resuming() || t.step_total(&label).is_some()));
            if let Some(t) = checked {
                if let Err(msg) = t.check_steps(&label, steps) {
                    self.abort = Some(self.fault(s, &msg));
                }
            } else {
                self.record(Event::Steps {
                    branch: label,
                    steps,
                });
            }
            self.tasks[s].machine = None;
            self.tasks[s].state = State::Done(Outcome::Returned(Value::unit()));
        }
        (r, steps)
    }

    /// An outcome of a fold's branch: propagating classes end the fold (as for
    /// `par_map_settled`); the rest wait for `step`.
    pub(super) fn fold_outcome(
        &mut self,
        p: TaskId,
        index: u32,
        r: &Result<Value, RtError>,
        was_cancelled: bool,
    ) -> bool {
        let Some(f) = &mut self.tasks[p].fork else {
            return false;
        };
        let Some(fold) = &mut f.fold else {
            return false;
        };
        if let Err(e) = r
            && !was_cancelled
            && matches!(
                e.class,
                ErrClass::Fatal | ErrClass::Replay | ErrClass::Budget | ErrClass::Cancelled
            )
        {
            if f.failed.is_none() {
                f.failed = Some((index, e.clone()));
            }
            fold.over = true;
            return true;
        }
        if !was_cancelled && !fold.over {
            fold.completed.push_back(index);
        }
        false
    }
}

/// A `par_fold` as it runs.
#[derive(Debug)]
pub(super) struct FoldRun {
    pub acc: Value,
    pub delivered: u32,
    pub stopped: bool,
    /// `step` is running.
    pub busy: bool,
    /// `Stop`, a raise in `step` or a propagating outcome ended it.
    pub over: bool,
    /// Ended branches not delivered yet, in completion order (live).
    pub completed: std::collections::VecDeque<u32>,
    /// The recorded delivery order (replay, `order: completion`).
    pub order: Option<Vec<u32>>,
    pub step: Option<TaskId>,
    /// The labels of the `Fold` values `step` returned: they decided `delivered` and
    /// `stopped`.
    pub labels: crate::labels::Labels,
}
