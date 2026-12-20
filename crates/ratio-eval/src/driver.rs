//! The scheduler: an evaluation as a `Future` (chapter 03, "Concurrency"; stage 11a).
//!
//! An [`Evaluation`] owns a tree of **tasks**, each a [`Machine`]: the entry's, and one per
//! started branch of a concurrent construct. It polls them all on the thread that polls it
//! (the interpreter has no threads of its own), and their effects run concurrently as host
//! futures: two branches' tool calls really overlap. No async runtime is needed; the future
//! runs under any executor (and [`block_on`] runs it on the standard library alone).
//!
//! - **Width.** A task holds a running slot on its frame's ledgers while it evaluates or
//!   awaits a host effect; a task waiting for its own branches is **parked** and gives its
//!   slot back, and takes one back ahead of other waiters when its branches are done. Waiting
//!   branches start in the order of their branch paths (program order, depth first), within
//!   each construct's own `limit:`. So nested fan-out never deadlocks on the width.
//! - **Admission.** Every tool and model call is admitted by reservation on its frame's
//!   ledgers before it starts (chapter 04); a model admission below the reply floor waits on
//!   the ledger's release waker (never blocking the thread), and a refusal raises
//!   `Budget { which }` in the branch. A cascade's attempt (slice R) is admitted against
//!   its `budget` node, a child of the frame's opened at its first call (the tape's `cap`
//!   event); a refusal by that node itself is catchable by the cascade, and marked on the
//!   node, while one by the frame or an ancestor stays the frame's `Budget`.
//! - **Cancellation** reaches a branch at its next effect boundary or checkpoint. An `abort`
//!   call in flight is stopped, and the branch waits for the host's acknowledgement; a `drain`
//!   call is left running as an **outstanding drain**, re-parented to the nearest enclosing
//!   frame not itself being cancelled, and the branch unwinds at once. The **drain fence** then
//!   holds back that frame's close, every later `drain` call in the frame tree (except in
//!   `defer` blocks and `tools.command_stop`) and the end of the turn, until the drains finish
//!   within their declared bounds. Effects in `defer` blocks are not cancelled.
//! - **Deadlines.** A timeout scope's deadline is set when the scheduler first sees it, and
//!   its timer is the host's ([`Host::timer`]); every effect carries the earliest deadline of
//!   the scopes enclosing it, in its task and its ancestors, and of its frame's `wall` budget.
//! - **The tape** ([`crate::tape`]): in record mode every scheduling event is numbered on the
//!   turn sequence; in replay mode every decision (admissions, refusals, cancellation points,
//!   race winners, failing branches, timeouts) is taken from the tape instead of from timing.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use ratio_ir::Loc;

use crate::error::{Class as ErrClass, RtError};
use crate::fork::{Fence, ForkInfo, ForkKind, Joined, TimeoutScope};
use crate::frame::{
    Admission, Amounts, BudgetKind, FrameCtx, Ledgers, MIN_REPLY_TOKENS, ModelCall, NodeId,
    Reservation,
};
use crate::host::bridge::{self, Call};
use crate::host::{
    CancelClass, CancelOutcome, Countable, EffectCtx, EffectKey, Guard, Host, HostError,
    HostFuture, MAX_DRAIN, ToolClass,
};
use crate::machine::{CancelToken, EffectRequest, Machine, Outcome, Suspend};
use crate::model::CapNode;
use crate::tape::{Decision, Event, Tape};
use crate::value::Value;

mod control;
mod stream;

pub(crate) use stream::read_stream_record;

use control::{Caches, FoldRun, Resumption};

/// How an evaluation ended, with what it spent.
#[derive(Clone, Debug)]
pub struct Finished {
    pub outcome: Outcome,
    /// The steps charged, over every branch.
    pub steps: u64,
    /// The most heap bytes live at once.
    pub heap_peak: u64,
    /// Notices the turn leaves for the session (package state reset after a type change).
    pub notices: Vec<String>,
}

type TaskId = usize;

/// What a host call answers, converted for the machine.
struct Answer {
    result: Result<Value, HostError>,
    /// What the call actually used, for its reservation's completion.
    actual: Amounts,
}

/// A host call in flight.
struct InFlight {
    fut: HostFuture<Answer>,
    req: EffectRequest,
    class: ToolClass,
    token: CancelToken,
    ledgers: Ledgers,
    /// Its reservations (one per tool call it makes; one for a model call).
    reservations: Vec<Reservation>,
    /// The scheduler's own bound on the call, whatever the host does: a `drain` call's
    /// declared bound from its start, and an `abort` call's grace once its token fired.
    bound: Option<HostFuture<()>>,
    /// Once its token has fired: the cancellation it ends with (0: the branch's; else a
    /// timeout scope's id).
    cancelling: Option<u32>,
    input_bearing: bool,
}

/// A `drain` call whose scope was cancelled, still running.
struct Drain {
    call: InFlight,
    owner: NodeId,
}

/// An effect not started yet: waiting for a model admission, or behind the fence.
struct Pending {
    req: EffectRequest,
    call: Call,
    class: ToolClass,
    /// The ledger epoch a waiting admission retries after.
    epoch: Option<(Ledgers, u64)>,
    /// A model call's input tokens, once counted.
    input: Option<u64>,
    /// The host counting them.
    count: Option<HostFuture<Result<crate::host::TokenCount, HostError>>>,
}

enum State {
    /// Holds a slot; runnable.
    Ready,
    /// Waiting for a slot: a branch not started yet, or a parked task with what it resumes
    /// with (its construct's branches, its cache lookup's answer, its fold's result).
    NeedSlot(Option<Resumption>),
    /// Parked on a cache lookup (no slot) until the key's producer ends.
    CacheWait,
    /// In `time.sleep` or a `retry`'s backoff (holding its slot).
    Sleep(HostFuture<()>),
    /// A `par_fold`'s step machine between calls of `step` (no slot).
    Idle,
    Effect(Box<InFlight>),
    /// Waiting for the next item of its open stream.
    Streaming,
    Waiting(Box<Pending>),
    Pool(crate::pool::Waiter),
    /// A frame close the fence holds.
    Fenced(NodeId),
    /// Waiting for its construct's branches.
    Parked,
    Done(Outcome),
}

/// A construct's branches, as they run.
struct ForkRun {
    info: ForkInfo,
    /// The construct's id on the tape: the frame and branch path it ran in, and its site.
    id: Arc<str>,
    children: Vec<Option<TaskId>>,
    next: u32,
    /// Branches started and not ended (for the construct's `limit:`).
    live: u32,
    results: Vec<Option<Result<Value, RtError>>>,
    /// The first failure by time (`All`), or a non-catchable one, and its index.
    failed: Option<(u32, RtError)>,
    winner: Option<(u32, Value)>,
    /// No further branch starts.
    closed: bool,
    steps: u64,
    /// A `par_fold`'s state.
    fold: Option<FoldRun>,
}

struct Task {
    machine: Option<Machine>,
    parent: Option<TaskId>,
    index: u32,
    /// The program-order key: the parent's, then `[site, occurrence, index]`.
    order: Vec<u32>,
    /// The branch's id on the tape (`frame path|branch path`).
    label: Arc<str>,
    /// The ledger node its slot is held on, while it holds one.
    slot: Option<NodeId>,
    slot_node: NodeId,
    state: State,
    /// Being cancelled as a whole.
    cancelled: bool,
    /// A timeout scope fired while the task was parked: delivered when its construct ends.
    scope_cancel: Option<u32>,
    /// The timeout scopes it has seen, with their deadlines and timers.
    scopes: Vec<(TimeoutScope, Instant, Option<HostFuture<()>>)>,
    /// The deadline inherited from the scopes enclosing its construct.
    inherited: Option<Instant>,
    fork: Option<ForkRun>,
    /// The steps of its finished construct's branches, added when it resumes.
    pending_steps: u64,
    /// In replay: the recorded point it is cancelled at.
    replay_cancel: Option<(u64, u64)>,
    /// A `par_fold`'s step machine (not one of its construct's branches).
    fold_step: bool,
    /// The `model.stream` it has open (stage 12).
    stream: Option<Box<stream::OpenStream>>,
    /// Started inside an open stream's callback: may make no effect but `session.stream`
    /// and logging.
    in_callback: bool,
}

impl Task {
    fn new(machine: Option<Machine>, parent: Option<TaskId>, index: u32, node: NodeId) -> Task {
        Task {
            machine,
            parent,
            index,
            order: Vec::new(),
            label: Arc::from(""),
            slot: None,
            slot_node: node,
            state: State::NeedSlot(None),
            cancelled: false,
            scope_cancel: None,
            scopes: Vec::new(),
            inherited: None,
            fork: None,
            pending_steps: 0,
            replay_cancel: None,
            fold_step: false,
            stream: None,
            in_callback: false,
        }
    }
}

/// The scheduler.
struct Scheduler {
    host: Arc<Guard>,
    tasks: Vec<Task>,
    /// Tasks waiting for a slot, by `(class, order)`: class 0 for a parked task resuming
    /// (ahead of every other waiter), 1 for a branch to start; then program order.
    queue: BTreeMap<(u8, Vec<u32>), TaskId>,
    fence: Arc<Fence>,
    drains: Vec<Drain>,
    cancel: CancelToken,
    cancel_seen: bool,
    tape: Option<Arc<dyn Tape>>,
    finished: Option<Finished>,
    started: Instant,
    /// The latest time recorded on the tape (`timer`, `sleep`), in microseconds since
    /// `started`.
    tape_us: u64,
    yields: u64,
    /// A divergence that ends the evaluation at once.
    abort: Option<RtError>,
    /// The most tasks that held a slot at once.
    peak_running: usize,
    /// How long a cancelled `abort` call has to be acknowledged.
    abort_grace: Duration,
    /// Streams whose branch stopped waiting for them, kept until the host ends them.
    abandoned: Vec<stream::OpenStream>,
    /// The branches started this turn, and their paths' segments in all.
    branches_started: usize,
    branch_segments: usize,
    /// The turn's caches (stage 11b).
    caches: Caches,
    /// The session's persistent store, if the host gave one.
    store: Option<Arc<crate::control::SessionStore>>,
    /// The turn's seed (for the `rand` generators).
    seed: [u8; 32],
    /// Whether the stored package states the turn starts from have been recorded (or, in
    /// replay, checked).
    states_checked: bool,
    /// The sites a once-per-site warning was made at.
    warned: HashSet<([u8; 32], u32)>,
    /// The call sites already warned that their model cannot enforce a thinking cap.
    cap_warned: HashSet<([u8; 32], u32)>,
}

/// An evaluation, as a future.
pub struct Evaluation {
    s: Scheduler,
}

impl std::fmt::Debug for Evaluation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Evaluation")
            .field("tasks", &self.s.tasks.len())
            .field("yields", &self.s.yields)
            .finish_non_exhaustive()
    }
}

impl Evaluation {
    pub(crate) fn new(machine: Machine) -> Evaluation {
        Evaluation::with_host(machine, Arc::new(crate::host::NoHost))
    }

    /// An evaluation whose effects `host` answers, wrapped in the [`Guard`].
    pub(crate) fn with_host(mut machine: Machine, host: Arc<dyn Host>) -> Evaluation {
        let guard = Arc::new(Guard::new(host));
        let fence = Arc::new(Fence::default());
        machine.set_host(Arc::clone(&guard) as Arc<dyn Host>);
        machine.set_fence(Arc::clone(&fence));
        let cancel = machine.cancel_token().clone();
        let started = guard.now();
        let seed = guard.seed();
        machine.set_shared(Arc::new(crate::control::Shared {
            seed,
            ..crate::control::Shared::default()
        }));
        let node = machine.frame().node;
        let label: Arc<str> = Arc::clone(&machine.frame().path);
        let mut root = Task::new(Some(machine), None, 0, node);
        root.label = label;
        let mut queue = BTreeMap::new();
        queue.insert((1, Vec::new()), 0);
        Evaluation {
            s: Scheduler {
                host: guard,
                tasks: vec![root],
                queue,
                fence,
                drains: Vec::new(),
                cancel,
                cancel_seen: false,
                tape: None,
                finished: None,
                started,
                tape_us: 0,
                yields: 0,
                abort: None,
                peak_running: 0,
                abort_grace: ABORT_GRACE,
                abandoned: Vec::new(),
                branches_started: 0,
                branch_segments: 0,
                caches: Caches::default(),
                store: None,
                seed,
                states_checked: false,
                warned: HashSet::new(),
                cap_warned: HashSet::new(),
            },
        }
    }

    /// The machines' shared state, rebuilt for what the evaluation was given (before it
    /// starts).
    fn reshare(&mut self) {
        let shared = Arc::new(crate::control::Shared {
            store: self.s.store.clone(),
            seed: self.s.seed,
            ..crate::control::Shared::default()
        });
        self.machine().set_shared(shared);
    }

    /// Gives the turn the session's persistent store (stage 11b): `session`-scoped `cached`
    /// and `once` entries are looked up in it, package state is read from it, and what the
    /// turn changed is written to it when the turn ends (never in a replay).
    #[must_use]
    pub fn with_store(mut self, store: Arc<crate::control::SessionStore>) -> Evaluation {
        self.s.store = Some(store);
        self.reshare();
        self
    }

    /// Records or replays the turn on `tape` (a [`crate::tape::TapeHost`], which must also be
    /// the evaluation's host).
    #[must_use]
    pub fn with_tape(mut self, tape: Arc<dyn Tape>) -> Evaluation {
        let root = self.machine().frame().clone();
        tape.program(self.machine().prepared());
        tape.turn_start(self.s.host.seed(), &root);
        // A replay's frames open with the rooms the recording's did.
        if tape.replaying()
            && let Some(m) = self.s.tasks[0].machine.as_mut()
        {
            let t = Arc::clone(&tape);
            m.set_rooms(crate::frame::stack::Rooms(Arc::new(move |path| {
                t.frame_room(path)
            })));
        }
        self.s.tape = Some(tape);
        self.reshare();
        self
    }

    /// Sets the **test flag** (slice T): the evaluation may call `eval.script_model` and
    /// `eval.script_tool`, which every other evaluation refuses with `Invalid` before any host
    /// is asked. Only the test runner ([`crate::testing`]) calls it.
    pub(crate) fn for_tests(self) -> Evaluation {
        self.s.host.allow_scripts();
        self
    }

    /// A shorter grace than [`ABORT_GRACE`] for a host to acknowledge a cancelled `abort`
    /// call (for tests).
    #[must_use]
    pub fn abort_grace(mut self, grace: Duration) -> Evaluation {
        self.s.abort_grace = grace.min(ABORT_GRACE);
        self
    }

    /// How many times it has yielded at a checkpoint.
    #[must_use]
    pub fn yields(&self) -> u64 {
        self.s.yields
    }

    /// The entry's machine (branches have machines of their own).
    ///
    /// # Panics
    ///
    /// Never: the entry's machine is only taken while it runs, inside a poll.
    pub fn machine(&mut self) -> &mut Machine {
        self.s.tasks[0]
            .machine
            .as_mut()
            .expect("the entry's machine is present between polls")
    }

    /// Runs large pure built-ins on `session`'s pool ([`crate::Pool`]).
    #[must_use]
    pub fn offload_to(mut self, session: crate::PoolSession) -> Evaluation {
        self.machine().set_offload(Some(session));
        self
    }

    /// The most branches that held a running slot at once so far.
    #[must_use]
    pub fn peak_running(&self) -> usize {
        self.s.peak_running
    }
}

impl Future for Evaluation {
    type Output = Finished;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Finished> {
        self.s.poll(cx)
    }
}

/// A rated call's answer: the reply's text (and tokens), with its usage
/// (`{ input, output, cost }`) and the model that answered.
fn rated_value(v: Value, r: &crate::host::ModelResponse, model: &str) -> Value {
    let int = |x: u64| Value::int(i64::try_from(x).unwrap_or(i64::MAX));
    let Ok(usage) = Value::record(vec![
        ("cost", int(r.usage.cost)),
        ("input", int(r.usage.input_tokens)),
        ("output", int(r.usage.output_tokens)),
    ]) else {
        return v;
    };
    let text = if v.as_text().is_some() {
        v.clone()
    } else {
        v.field("text").unwrap_or_default()
    };
    let mut fields = vec![("model", Value::text(model)), ("text", text)];
    if let Some(t) = v.field("tokens") {
        fields.push(("tokens", t));
    }
    if let Some(m) = v.field("mechanism") {
        fields.push(("mechanism", m));
    }
    fields.push(("usage", usage));
    Value::record(fields).unwrap_or(v)
}

/// The model of a call that requires its schema enforced (`decoding: constrained`), if it is one.
fn requires_schema(call: &Call) -> Option<&crate::host::ModelRef> {
    match call {
        Call::Model(m) | Call::Stream(m) if m.require_schema => Some(&m.model),
        Call::Chat(_, c) if c.require_schema => c.model.as_ref(),
        _ => None,
    }
}

/// The model a model call names.
fn model_ref(call: &Call) -> crate::host::ModelRef {
    match call {
        Call::Model(m) | Call::Stream(m) => m.model.clone(),
        Call::Embed(_, Some(m)) => m.clone(),
        Call::Chat(_, c) => c
            .model
            .clone()
            .unwrap_or_else(|| crate::host::ModelRef(Arc::from("default"))),
        _ => crate::host::ModelRef(Arc::from("default")),
    }
}

/// A model call's `max_tokens`, which admission sets (an embedding sends none, but reserves
/// one token so its admission is a model admission like any other).
fn model_max_tokens(call: &mut Call) -> Option<&mut Option<u64>> {
    match call {
        Call::Model(m) | Call::Stream(m) => Some(&mut m.max_tokens),
        Call::Chat(_, c) => Some(&mut c.max_tokens),
        _ => None,
    }
}

/// Whether an operation is `context.compact`, whose compactor makes model calls the host runs.
fn is_compaction(o: &crate::host::Operation) -> bool {
    &*o.builtin == "context.compact"
}

/// The model (`None`: the default) and the number of model calls a call is admitted for before
/// it runs: an embedding's batches, and the one model call a compaction always makes. Any other
/// call is admitted by its own rule.
fn model_floor(call: &Call) -> Option<(Option<crate::host::ModelRef>, u64)> {
    match call {
        Call::Embed(texts, model) => Some((model.clone(), embed_calls(texts.len()))),
        Call::Op(o) if is_compaction(o) => Some((None, 1)),
        _ => None,
    }
}

/// The model calls an embedding of `n` texts makes: one per batch of 16.
fn embed_calls(n: usize) -> u64 {
    (n as u64).div_ceil(16).max(1)
}

/// An embedding's input, as one text to count.
fn embed_input(texts: &[crate::host::Labelled<String>]) -> crate::host::Labelled<String> {
    let mut s = String::new();
    let mut labels = crate::labels::Labels::NONE;
    for t in texts {
        s.push_str(&t.value);
        s.push('\n');
        labels |= t.labels;
    }
    crate::host::Labelled::new(s, labels)
}

/// `model.embed`'s answer: a list of vectors.
fn embeddings_value(vs: &[Vec<f32>]) -> Value {
    let lists: Vec<Value> = vs
        .iter()
        .map(|v| {
            Value::list(v.iter().map(|x| Value::float(f64::from(*x))).collect()).unwrap_or_default()
        })
        .collect();
    Value::list(lists).unwrap_or_default()
}

/// Converts a host future's result into an [`Answer`].
fn answer<T: Send + 'static>(
    fut: HostFuture<Result<T, HostError>>,
    map: impl FnOnce(T) -> (Value, Amounts) + Send + 'static,
) -> HostFuture<Answer> {
    Box::pin(async move {
        match fut.await {
            Ok(t) => {
                let (result, actual) = map(t);
                Answer {
                    result: Ok(result),
                    actual,
                }
            }
            Err(e) => Answer {
                result: Err(e),
                actual: Amounts::default(),
            },
        }
    })
}

/// Whether a built-in returns the program's `ToolResult`s, which a host may answer typed.
fn returns_tool_result(builtin: &str) -> bool {
    matches!(
        builtin,
        "tools.dispatch" | "tools.dispatch_all" | "tools.refuse"
    )
}

/// How long the scheduler waits for a host to acknowledge a cancelled `abort` call before it
/// records the call `unacknowledged` and lets the scope return.
pub const ABORT_GRACE: Duration = Duration::from_secs(30);

/// The admission key of the `i`th tool call an effect makes (`dispatch_all` makes several).
fn sub_key(key: &EffectKey, i: u64) -> String {
    if i == 0 {
        key.to_string()
    } else {
        format!("{key}~{i}")
    }
}

const TOOL_CALL: Amounts = Amounts {
    tokens: 0,
    cost: 0,
    steps: 0,
    model_calls: 0,
    tool_calls: 1,
};

impl Scheduler {
    fn poll(&mut self, cx: &mut Context<'_>) -> Poll<Finished> {
        loop {
            if let Some(f) = &self.finished {
                return Poll::Ready(f.clone());
            }
            if !self.states_checked {
                self.states_checked = true;
                self.check_states();
            }
            if self.cancel.is_cancelled() && !self.cancel_seen {
                self.cancel_seen = true;
                self.cancel_task(0);
            }
            self.cancel.register(cx.waker());
            if self.abort.is_none()
                && let Some(msg) = self.tape.as_ref().and_then(|t| t.divergence())
            {
                self.abort = Some(self.fault(0, &msg));
            }
            let mut progressed = self.poll_waits(cx);
            progressed |= self.admit();
            let (ran, yielded) = self.run_ready(cx);
            progressed |= ran;
            if self.finish() {
                continue;
            }
            if yielded {
                self.yields += 1;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if !progressed {
                if self.stalled() {
                    let e = if self.replaying() {
                        self.fault(
                            0,
                            "the replay stalled: a task waits for something the tape promised \
                             and this run will never do",
                        )
                    } else {
                        self.fatal("the scheduler stalled: no task can make progress")
                    };
                    self.abort = Some(e);
                    continue;
                }
                return Poll::Pending;
            }
        }
    }

    /// Whether nothing can make progress any more, so returning `Pending` would wait for ever:
    /// the turn has not ended, no drain is outstanding, and no task runs or awaits anything
    /// that will wake the scheduler (a host answer, a timer, a pool job, an admission, the
    /// fence, a wait, a timeout scope's timer, a slot). In replay, a task parked on a producer
    /// or a fold waiting for a delivery that a crafted tape promised stalls so (`Replay`).
    /// Live, every wait depends on a running task, so a stall is an interpreter defect
    /// (`Fatal`); there the turn's cancellation, while unfired, also counts as able to wake the
    /// scheduler whenever some task could act on it (a waiter it would release, a construct
    /// with branches it would skip), and anything not proven stuck counts as not stalled.
    fn stalled(&self) -> bool {
        if self.finished.is_some()
            || !self.drains.is_empty()
            || !self.abandoned.is_empty()
            || matches!(self.tasks[0].state, State::Done(_))
        {
            return false;
        }
        let busy = self.tasks.iter().any(|t| {
            matches!(
                t.state,
                State::Ready
                    | State::Effect(_)
                    | State::Streaming
                    | State::Waiting(_)
                    | State::Pool(_)
                    | State::Sleep(_)
                    | State::Fenced(_)
                    | State::NeedSlot(_)
            ) || t.scopes.iter().any(|(_, _, timer)| timer.is_some())
        });
        if busy {
            return false;
        }
        if self.replaying() {
            return true;
        }
        let actable = self.tasks.iter().any(|t| {
            matches!(t.state, State::CacheWait)
                || (matches!(t.state, State::Parked)
                    && t.fork
                        .as_ref()
                        .is_none_or(|f| !f.closed && f.next < f.info.count))
        });
        !actable || self.cancel.is_cancelled()
    }

    /// A program defect of the scheduler's own: fatal, so nothing swallows it.
    fn fatal(&self, message: &str) -> RtError {
        let p = std::sync::Arc::clone(self.machine_of(0).prepared());
        let mut e = crate::error::raise(
            &p,
            crate::error::Kind::Invalid,
            message,
            crate::labels::Labels::NONE,
            Loc::default(),
        );
        e.class = ErrClass::Fatal;
        e
    }

    fn replaying(&self) -> bool {
        self.tape.as_ref().is_some_and(|t| t.replaying())
    }

    fn record(&self, ev: Event) {
        if let Some(t) = &self.tape
            && !t.replaying()
        {
            t.record(ev);
        }
    }

    // ---- waiting: effects, timers, pool jobs, admissions, the fence ----

    fn poll_waits(&mut self, cx: &mut Context<'_>) -> bool {
        let mut progressed = self.poll_abandoned(cx);
        let mut i = 0;
        while i < self.drains.len() {
            if let Poll::Ready(a) = self.drains[i].call.fut.as_mut().poll(cx) {
                let d = self.drains.swap_remove(i);
                self.drain_done(&d, &a);
                progressed = true;
            } else if self.drains[i]
                .call
                .bound
                .as_mut()
                .is_some_and(|b| b.as_mut().poll(cx).is_ready())
            {
                // Past its declared bound: the fence releases, whatever the host does.
                let d = self.drains.swap_remove(i);
                self.drain_failed(&d);
                progressed = true;
            } else {
                i += 1;
            }
        }
        for id in 0..self.tasks.len() {
            progressed |= self.poll_timers(id, cx);
            let state = std::mem::replace(&mut self.tasks[id].state, State::Ready);
            let state = match state {
                State::Streaming => {
                    self.tasks[id].state = State::Streaming;
                    progressed |= self.poll_stream(id, cx);
                    continue;
                }
                State::Effect(mut f) => match f.fut.as_mut().poll(cx) {
                    Poll::Ready(a) => {
                        self.effect_done(id, &f, a);
                        progressed = true;
                        continue;
                    }
                    Poll::Pending => {
                        if f.bound
                            .as_mut()
                            .is_some_and(|b| b.as_mut().poll(cx).is_ready())
                        {
                            self.expired(id, &f);
                            progressed = true;
                            continue;
                        }
                        State::Effect(f)
                    }
                },
                State::Pool(w) => {
                    w.register(cx.waker());
                    if w.is_ready() || self.cancel.is_cancelled() {
                        progressed = true;
                        State::Ready
                    } else {
                        State::Pool(w)
                    }
                }
                State::Waiting(mut p) => {
                    if let Some(count) = &mut p.count {
                        match count.as_mut().poll(cx) {
                            Poll::Ready(Ok(n)) => {
                                progressed = true;
                                let p = *p;
                                self.start_call(id, p.req, p.call, p.class, cx, Some(n.tokens));
                            }
                            Poll::Ready(Err(e)) => {
                                progressed = true;
                                let e = self.rt(id, e, p.req.loc);
                                self.resume(id, Err(e));
                            }
                            Poll::Pending => self.tasks[id].state = State::Waiting(p),
                        }
                        continue;
                    }
                    let ready = match &p.epoch {
                        Some((l, epoch)) => !l.register_waker(*epoch, cx.waker()),
                        None => self.fence.total() == 0,
                    };
                    if ready {
                        progressed = true;
                        let p = *p;
                        self.start_call(id, p.req, p.call, p.class, cx, p.input);
                        continue;
                    }
                    State::Waiting(p)
                }
                State::Fenced(node) => {
                    if self.fence.holds(node) {
                        State::Fenced(node)
                    } else {
                        progressed = true;
                        State::Ready
                    }
                }
                State::Sleep(mut t) => {
                    if t.as_mut().poll(cx).is_ready() {
                        progressed = true;
                        self.tasks[id].state = State::Ready;
                        if let Some(m) = &mut self.tasks[id].machine {
                            m.sleep_done();
                        }
                        continue;
                    }
                    State::Sleep(t)
                }
                s => s,
            };
            self.tasks[id].state = state;
        }
        progressed
    }

    /// Polls a task's timeout timers; a fired one cancels its scope.
    fn poll_timers(&mut self, id: TaskId, cx: &mut Context<'_>) -> bool {
        let mut fired = Vec::new();
        for (scope, _, timer) in &mut self.tasks[id].scopes {
            if let Some(t) = timer
                && t.as_mut().poll(cx).is_ready()
            {
                *timer = None;
                fired.push(*scope);
            }
        }
        let any = !fired.is_empty();
        for scope in fired {
            self.fire_timeout(id, scope);
        }
        any
    }

    // ---- slots ----

    /// Starts or resumes waiting tasks, resuming ones first and then in branch-path order,
    /// while slots are free.
    fn admit(&mut self) -> bool {
        let mut progressed = false;
        let keys: Vec<(u8, Vec<u32>)> = self.queue.keys().cloned().collect();
        for key in keys {
            let Some(&id) = self.queue.get(&key) else {
                continue;
            };
            let Some(ledgers) = self.ledgers_of(id) else {
                continue;
            };
            let node = self.tasks[id].slot_node;
            if !ledgers.acquire_slot(node) {
                continue;
            }
            self.queue.remove(&key);
            self.tasks[id].slot = Some(node);
            progressed = true;
            let running = self.tasks.iter().filter(|t| t.slot.is_some()).count();
            self.peak_running = self.peak_running.max(running);
            let state = std::mem::replace(&mut self.tasks[id].state, State::Ready);
            if let State::NeedSlot(Some(r)) = state {
                self.resume_parked(id, r);
            } else if self.tasks[id].machine.is_none() {
                self.start_branch(id);
            }
        }
        progressed
    }

    fn ledgers_of(&self, id: TaskId) -> Option<Ledgers> {
        let t = &self.tasks[id];
        if let Some(m) = &t.machine {
            return Some(m.frame().ledgers.clone());
        }
        let p = t.parent?;
        self.tasks[p]
            .fork
            .as_ref()
            .map(|f| f.info.frame.ledgers.clone())
    }

    fn release_slot(&mut self, id: TaskId) {
        if let Some(node) = self.tasks[id].slot.take()
            && let Some(l) = self.ledgers_of(id)
        {
            l.release_slot(node);
        }
    }

    /// Creates the machine of a branch that has just taken its slot.
    fn start_branch(&mut self, id: TaskId) {
        let (parent, index) = (self.tasks[id].parent, self.tasks[id].index);
        let Some(p) = parent else { return };
        let child = self.tasks[p].machine.as_ref().and_then(|m| m.spawn(index));
        let Some(m) = child else {
            self.abort = Some(self.fault(p, "a branch could not be started"));
            return;
        };
        let label: Arc<str> = Arc::from(format!("{}|{}", m.frame().path, m.branch_path()));
        // A turn starts at most `MAX_TURN_BRANCHES` branches (what a tape can hold).
        self.branches_started += 1;
        self.branch_segments = self
            .branch_segments
            .saturating_add(label.matches('/').count() + 1);
        if self.branches_started > crate::tape::MAX_TURN_BRANCHES
            || self.branch_segments > crate::tape::MAX_TURN_BRANCH_SEGMENTS
        {
            let e = HostError::Invalid {
                message: format!(
                    "the turn started more than {} branches",
                    crate::tape::MAX_TURN_BRANCHES
                ),
            };
            self.abort = Some(self.rt(p, e, Loc::default()));
            return;
        }
        self.tasks[id].replay_cancel = self
            .tape
            .as_ref()
            .filter(|t| t.replaying())
            .and_then(|t| t.cancel_point(&label));
        let mut m = m;
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            // A branch without a recorded total diverges when it ends (`check_steps`).
            if let Some(total) = t.step_total(&label) {
                m.cap_steps(total);
            }
        }
        self.tasks[id].label = label;
        self.tasks[id].machine = Some(m);
        if self.replay_due(id).is_some() {
            self.deliver_replay(id);
        }
    }

    // ---- running ----

    /// Runs each ready task for one slice. Returns whether anything ran and whether a task
    /// yielded at a checkpoint.
    fn run_ready(&mut self, cx: &mut Context<'_>) -> (bool, bool) {
        let (mut ran, mut yielded) = (false, false);
        for id in 0..self.tasks.len() {
            if self.abort.is_some() {
                break;
            }
            if !matches!(self.tasks[id].state, State::Ready) {
                continue;
            }
            let Some(mut m) = self.tasks[id].machine.take() else {
                continue;
            };
            ran = true;
            let s = m.run();
            self.tasks[id].machine = Some(m);
            self.sync_scopes(id);
            self.drain_notes(id);
            // An open stream's branch may only run its callbacks (which stream and log) and ask
            // for the next item or the cancellation; anything else abandons the stream.
            // A branch with an open stream runs its callbacks: they may run pure work (a
            // checkpoint, a built-in on the pool, a construct whose branches are held to the
            // same rule, a cache lookup or reading) and stream and log, and nothing else. A
            // disallowed effect, the end or a frame's fence abandons the stream.
            let open = self.tasks[id].stream.is_some();
            if open || self.tasks[id].in_callback {
                let keep = match &s {
                    Suspend::Yield
                    | Suspend::Wait(_)
                    | Suspend::Branches(_)
                    | Suspend::Control(_) => true,
                    Suspend::Effect(req) => stream::allowed_while_open(&bridge::classify(req)),
                    Suspend::Done(_) => !open,
                    Suspend::Fence(_) => false,
                };
                if !keep {
                    if open {
                        self.abandon_stream(id);
                    }
                    // `on_text` may only stream and log, and `until` may make no effect.
                    if let Suspend::Effect(req) = &s {
                        let e = self.fatal(&format!(
                            "`{}` in a callback of `model.stream`, which may make no effect but `session.stream` and logging",
                            req.builtin
                        ));
                        let mut e = e;
                        e.class = ErrClass::Catchable;
                        self.resume(id, Err(e));
                        continue;
                    }
                }
            }
            match s {
                Suspend::Yield => {
                    if self.replay_due(id).is_some() {
                        self.deliver_replay(id);
                    }
                    yielded = true;
                }
                Suspend::Effect(req) => self.effect(id, req, cx),
                Suspend::Wait(w) => {
                    if self.replay_due(id).is_some() {
                        self.deliver_replay(id);
                    } else {
                        self.tasks[id].state = State::Pool(w);
                    }
                }
                Suspend::Branches(info) => self.park(id, info),
                Suspend::Fence(node) => self.tasks[id].state = State::Fenced(node),
                Suspend::Control(req) => self.control(id, req.0, cx),
                Suspend::Done(outcome) if self.tasks[id].fold_step => {
                    self.fold_step_done(id, &outcome);
                }
                Suspend::Done(outcome) => self.task_done(id, outcome),
            }
        }
        (ran, yielded)
    }

    /// Keeps the task's timeout scopes in step with its machine's: a new one gets its
    /// deadline and (live) its timer; a scope left is dropped.
    fn sync_scopes(&mut self, id: TaskId) {
        let Some(m) = &self.tasks[id].machine else {
            return;
        };
        let live = m.timeouts();
        let replaying = self.replaying();
        let now = self.host.now();
        let t = &mut self.tasks[id];
        t.scopes
            .retain(|(s, _, _)| live.iter().any(|l| l.id == s.id));
        let mut entered = Vec::new();
        for s in live {
            if t.scopes.iter().any(|(x, _, _)| x.id == s.id) {
                continue;
            }
            let d = Duration::from_micros(u64::try_from(s.micros).unwrap_or(0));
            let at = now + d;
            // Replay ignores deadlines: a timeout fires where the tape says.
            let timer = (!replaying).then(|| self.host.timer(at));
            entered.push(s.id);
            t.scopes.push((s, at, timer));
        }
        // Each scope entered, with when (version 10): a resumed turn measures it from there.
        if !entered.is_empty() && !replaying {
            let branch = self.tasks[id].label.to_string();
            let us = self.tape_us(now);
            for scope in entered {
                self.record(Event::Timer {
                    branch: branch.clone(),
                    scope,
                    us,
                });
            }
        }
    }

    /// The time `now` as the tape records it: microseconds since the turn started, never
    /// before a time recorded earlier (a host's clock is not trusted to be monotonic).
    pub(super) fn tape_us(&mut self, now: Instant) -> u64 {
        let us = u64::try_from(now.saturating_duration_since(self.started).as_micros())
            .unwrap_or(u64::MAX);
        self.tape_us = self.tape_us.max(us);
        self.tape_us
    }

    fn deadline(&self, id: TaskId) -> Option<Instant> {
        let t = &self.tasks[id];
        let own = t.scopes.iter().map(|(_, at, _)| *at).min();
        let wall = t.machine.as_ref().and_then(|m| {
            m.frame()
                .scope
                .budget
                .wall
                .map(|us| self.started + Duration::from_micros(us))
        });
        [own, t.inherited, wall].into_iter().flatten().min()
    }

    fn point(&self, id: TaskId) -> (u64, u64) {
        self.tasks[id]
            .machine
            .as_ref()
            .map_or((0, 0), |m| (m.effects(), m.steps()))
    }

    /// In replay: whether the task has reached a recorded cancellation point, its own
    /// (`Some(0)`) or one of its timeout scopes' (`Some(id)`).
    fn replay_due(&self, id: TaskId) -> Option<u32> {
        let tape = self.tape.as_ref().filter(|t| t.replaying())?;
        let t = &self.tasks[id];
        let point = self.point(id);
        if !t.cancelled && t.replay_cancel == Some(point) {
            return Some(0);
        }
        t.scopes
            .iter()
            .find(|(s, _, _)| tape.timeout_point(&t.label, s.id) == Some(point))
            .map(|(s, _, _)| s.id)
    }

    /// Delivers a recorded cancellation (replay): the task is at a suspension, its effect (if
    /// any) not started.
    fn deliver_replay(&mut self, id: TaskId) {
        if self.replay_due(id).is_some() {
            self.abandon_stream(id);
        }
        match self.replay_due(id) {
            Some(0) => {
                self.tasks[id].cancelled = true;
                self.tasks[id].state = State::Ready;
                self.cancel_children(id);
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(0);
                }
            }
            Some(scope) => {
                // The scope fired here: forget its point (scopes ids are not reused).
                self.tasks[id].scopes.retain(|(s, _, _)| s.id != scope);
                self.tasks[id].state = State::Ready;
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(scope);
                }
            }
            None => {}
        }
    }

    // ---- effects ----

    fn effect(&mut self, id: TaskId, mut req: EffectRequest, cx: &mut Context<'_>) {
        self.tasks[id].state = State::Ready;
        if self.replay_due(id).is_some() {
            // In replay a call cancelled at this point never starts. If it had started when
            // recorded, its outcome is on the tape, verified against the entries when the
            // tape was loaded; if it had not (it waited behind the fence), there is none.
            self.deliver_replay(id);
            return;
        }
        // A once-per-site warning is made once per evaluation; a repeat answers `()`.
        if req.model.as_ref().is_some_and(|m| m.once) && !self.warned.insert(req.site) {
            self.resume(id, Ok(Value::unit()));
            return;
        }
        if &*req.builtin == "meta.setting" && !self.setting_request(id, &mut req) {
            return;
        }
        let call = bridge::classify(&req);
        if matches!(call, Call::StreamNext | Call::StreamCancel) {
            self.stream_control(id, &call, req.loc);
            return;
        }
        let class = bridge::class_of(&*self.host, &req.frame, &call);
        // A later drain-class call waits behind the fence before it starts (except in
        // `defer` blocks, and `tools.command_stop`).
        let exempt = req.in_defer || &*req.builtin == "tools.command_stop";
        if class.class == CancelClass::Drain
            && !exempt
            && matches!(call, Call::Tool(..) | Call::Op(_))
            && self.fence.total() > 0
        {
            self.tasks[id].state = State::Waiting(Box::new(Pending {
                req,
                call,
                class,
                epoch: None,
                input: None,
                count: None,
            }));
            return;
        }
        self.start_call(id, req, call, class, cx, None);
    }

    /// Prepares a `meta.setting` request (chapter 06, `meta`): the key is checked, the call
    /// site's package is added as the operation's `package` argument, and an authored package
    /// is answered `none` here, so the host is never asked and no trusted text from a setting
    /// reaches code a model wrote. Returns whether the request goes on to the host; when it
    /// does not, the branch has been resumed with the answer or the error.
    fn setting_request(&mut self, id: TaskId, req: &mut EffectRequest) -> bool {
        let loc = req.loc;
        let valid = req
            .args
            .first()
            .and_then(Option::as_ref)
            .and_then(Value::as_text)
            .is_some_and(ratio_check::is_setting_key);
        if !valid {
            let e = HostError::Invalid {
                message: format!(
                    "`meta.setting`'s key must be an identifier of ASCII letters, digits and `_`, 1 to {} characters",
                    ratio_check::SETTING_KEY_MAX
                ),
            };
            let e = self.rt(id, e, loc);
            self.resume(id, Err(e));
            return false;
        }
        // A call site in no module of the program, or in an authored one, reads nothing.
        let package = self.machine_of(0).prepared().call_site_package(loc);
        if let Some((package, false)) = package {
            req.args.truncate(1);
            req.args.push(Some(Value::text(&package)));
            true
        } else {
            self.resume(id, Ok(Value::none()));
            false
        }
    }

    /// A host's answer to `meta.setting`, bounded (chapter 06): `none` or text of at most
    /// [`ratio_check::SETTING_VALUE_MAX`] bytes. Applied to a live answer and to one taken from
    /// a tape, before either is recorded or used, so no host and no crafted tape can hand the
    /// program anything else, or more.
    fn bounded_setting(r: Result<Value, HostError>) -> Result<Value, HostError> {
        let v = r?;
        if v.is_none() {
            return Ok(v);
        }
        match v.as_text() {
            Some(t) if t.len() <= ratio_check::SETTING_VALUE_MAX => Ok(v),
            Some(t) => Err(HostError::Invalid {
                message: format!(
                    "a setting of {} bytes is longer than the {} the engine accepts",
                    t.len(),
                    ratio_check::SETTING_VALUE_MAX
                ),
            }),
            None => Err(HostError::Invalid {
                message: "a host answered `meta.setting` with something other than text or none"
                    .to_owned(),
            }),
        }
    }

    /// Admits and starts a host call. Every call goes through the guard's `Host`
    /// implementation (the guard checks it here first too, so a refused secret never reaches
    /// admission).
    fn start_call(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        call: Call,
        class: ToolClass,
        cx: &mut Context<'_>,
        input: Option<u64>,
    ) {
        self.tasks[id].state = State::Ready;
        let key = req.key();
        let frame = req.frame.clone();
        let loc = req.loc;
        let input_bearing = call.input_bearing();
        let call = match call {
            // Output-only effects: checked by the guard, emitted (suppressed in replay), done.
            Call::Event(mut ev) => {
                let r = Guard::check_event(&mut ev).and_then(|()| {
                    if let Some(t) = &self.tape {
                        t.output(&ev);
                    }
                    self.host.emit(&frame, ev)
                });
                let r = r.map(|()| Value::unit()).map_err(|e| self.rt(id, e, loc));
                self.resume(id, r);
                return;
            }
            // A built-in the table does not know reaches no host.
            Call::Unknown(b) => {
                let e = HostError::unsupported(format!(
                    "`{b}` reaches no host: the guard has no rule for it"
                ));
                let e = self.rt(id, e, loc);
                self.resume(id, Err(e));
                return;
            }
            c => c,
        };
        let mut call = match self.guard(&frame, call) {
            Ok(c) => c,
            Err(e) => {
                let e = self.rt(id, e, loc);
                self.resume(id, Err(e));
                return;
            }
        };
        // `decoding: constrained` on a card that cannot enforce a schema is refused before
        // anything is counted, admitted or sent, live and in replay alike. A replay of a
        // call the tape admitted checks the recorded card against the live one at admission
        // (a difference is `Replay`), and the recorded card here: a tape that admits a
        // constrained call on a card enforcing no schema is a divergence, never accepted.
        let recorded = self
            .tape
            .as_ref()
            .filter(|t| t.replaying())
            .and_then(|t| t.admitted_card(&key.to_string()));
        if input.is_none() {
            let refusal = match recorded {
                Some(card) => (requires_schema(&call).is_some()
                    && card.structured == crate::frame::Structured::None)
                    .then(|| {
                        self.diverged(
                            id,
                            &format!(
                                "the tape admits a constrained call on a card that enforces no \
                                 schema at `{key}`"
                            ),
                            loc,
                        )
                    }),
                None => self
                    .decoding_check(&frame, &call)
                    .err()
                    .map(|e| self.rt(id, e, loc)),
            };
            if let Some(e) = refusal {
                self.resume(id, Err(e));
                return;
            }
        }
        if input.is_none() && !self.tape.as_ref().is_some_and(|t| t.replaying()) {
            self.warn_thinking_cap(&frame, &call, &key);
        }
        // A live model call's input is counted first (the host's tokenizer may be async); a
        // replay takes the recorded admission instead. Admission's own count has no effect
        // context: it is the call's, never recorded (slice D).
        let input = match (&call, input) {
            (Call::Model(_) | Call::Stream(_) | Call::Embed(..), None) if !self.replaying() => {
                let what = match &call {
                    Call::Model(m) | Call::Stream(m) => {
                        Countable::Rendered(Arc::clone(&m.rendered))
                    }
                    // An embedding's input is its texts.
                    Call::Embed(texts, _) => Countable::Text(embed_input(texts)),
                    _ => Countable::Text(crate::host::Labelled::plain(String::new())),
                };
                let model = model_ref(&call);
                let mut count =
                    Arc::clone(&self.host).count_tokens(frame.clone(), None, model, what);
                match count.as_mut().poll(cx) {
                    Poll::Ready(Ok(n)) => Some(n.tokens),
                    Poll::Ready(Err(e)) => {
                        let e = self.rt(id, e, loc);
                        self.resume(id, Err(e));
                        return;
                    }
                    Poll::Pending => {
                        self.tasks[id].state = State::Waiting(Box::new(Pending {
                            req,
                            call,
                            class,
                            epoch: None,
                            input: None,
                            count: Some(count),
                        }));
                        return;
                    }
                }
            }
            (_, input) => input,
        };
        let cap = req.model.as_ref().and_then(|m| m.cap.clone());
        let reservations = match self.admission(
            id,
            &key,
            &frame,
            &mut call,
            input.unwrap_or(0),
            cap.as_deref(),
        ) {
            Ok(r) => r,
            Err(Wait(epoch)) => {
                self.record(Event::Wait {
                    key: key.to_string(),
                });
                if frame.ledgers.register_waker(epoch, cx.waker()) {
                    self.tasks[id].state = State::Waiting(Box::new(Pending {
                        req,
                        call,
                        class,
                        epoch: Some((frame.ledgers.clone(), epoch)),
                        input,
                        count: None,
                    }));
                } else {
                    // Released meanwhile: try again at once.
                    self.start_call(id, req, call, class, cx, input);
                }
                return;
            }
            Err(Refusal(e)) => {
                self.resume(id, Err(e));
                return;
            }
        };
        // The write-ahead line of a call with no admission (version 10), before the host is
        // asked: a call that may have been issued always has its line on the tape.
        if let Some(ev) = crate::tape::issue_event(&key, &call) {
            self.record(ev);
        }
        let token = CancelToken::new();
        let ecx = EffectCtx {
            key,
            cancel: token.clone(),
            deadline: self.deadline(id),
        };
        let host = Arc::clone(&self.host);
        let fut: HostFuture<Answer> = match call {
            Call::Tool(t, n) => answer(host.call_tool(frame, ecx, t), move |o| {
                (
                    o.value,
                    Amounts {
                        tool_calls: n,
                        ..Amounts::default()
                    },
                )
            }),
            Call::Model(m) => {
                // A rated call's answer carries its usage and resolved model.
                let rated = req.model.as_ref().is_some_and(|s| s.rated).then(|| {
                    match self.host.resolve_model(&frame, &m.model) {
                        Ok(card) => card.name,
                        Err(_) => Arc::clone(&m.model.0),
                    }
                });
                // In replay, the resolved model must be the one the tape recorded.
                let check = rated.as_ref().and_then(|_| {
                    self.tape
                        .clone()
                        .filter(|t| t.replaying())
                        .map(|t| (t, ecx.key.to_string()))
                });
                answer(host.generate(frame, ecx, m), move |r| {
                    let mut v = bridge::response_value(&r);
                    if let Some(model) = &rated {
                        if let Some((t, k)) = &check {
                            let _ = t.check_rated_model(k, model);
                        }
                        v = rated_value(v, &r, model);
                    }
                    let actual = Amounts {
                        tokens: r.usage.input_tokens.saturating_add(r.usage.output_tokens),
                        cost: r.usage.cost,
                        model_calls: 1,
                        ..Amounts::default()
                    };
                    (v, actual)
                })
            }
            Call::Stream(m) => {
                self.start_stream(id, req, m, reservations, ecx, input.unwrap_or(0));
                return;
            }
            Call::Embed(texts, model) => {
                // An embedding of a secret is secret.
                let labels = texts
                    .iter()
                    .fold(crate::labels::Labels::NONE, |l, t| l | t.labels);
                // Each of its calls is charged its share of the counted input.
                let share = input.unwrap_or(0).div_ceil(embed_calls(texts.len()));
                answer(host.embed(frame, ecx, texts, model), move |vs| {
                    let v = embeddings_value(&vs).with_labels(labels);
                    let actual = Amounts {
                        tokens: share,
                        model_calls: 1,
                        ..Amounts::default()
                    };
                    (v, actual)
                })
            }
            // A program's count (slice D): an input-bearing effect, admitted as nothing.
            Call::Count(model, what) => {
                answer(host.count_tokens(frame, Some(ecx), model, what), |c| {
                    (bridge::count_value(c), Amounts::default())
                })
            }
            Call::Chat(conv, c) => {
                let plain_chat = &*c.builtin == "model.chat";
                let model = c
                    .model
                    .as_ref()
                    .map_or_else(String::new, |m| m.0.to_string());
                answer(host.chat(frame, ecx, conv, c), move |r| {
                    // `model.chat_as`'s reply carries the mechanism that enforced its schema;
                    // `model.chat` records the host's reply facts (the program's `ModelReply`
                    // is built from them in `effect_done`, live and in replay alike).
                    let text = Value::text(&r.text.value).with_labels(r.text.labels);
                    let v = if plain_chat {
                        bridge::chat_tape_value(&r, &model)
                    } else if r.constrained.is_some() {
                        bridge::response_value(&r)
                    } else {
                        text
                    };
                    let actual = Amounts {
                        tokens: r.usage.input_tokens.saturating_add(r.usage.output_tokens),
                        cost: r.usage.cost,
                        model_calls: 1,
                        ..Amounts::default()
                    };
                    (v, actual)
                })
            }
            Call::Approve(a) => answer(host.approve(frame, ecx, a), |b| {
                (Value::bool(b), Amounts::default())
            }),
            Call::Op(o) => {
                // A compaction is charged the model call it was admitted for; the compactor's
                // further calls (up to six) and its tokens are the host's, not reported to it.
                let charge = Amounts {
                    model_calls: u64::from(is_compaction(&o)),
                    ..Amounts::default()
                };
                answer(host.operate(frame, ecx, o), move |v| (v, charge))
            }
            Call::Event(_) | Call::Unknown(_) | Call::StreamNext | Call::StreamCancel => return,
        };
        // A drain call is bound by the scheduler too: failed at its declared bound.
        let bound = (class.class == CancelClass::Drain).then(|| {
            let max = class.max_running.unwrap_or(MAX_DRAIN).min(MAX_DRAIN);
            self.bound_timer(max)
        });
        let ledgers = req.frame.ledgers.clone();
        let mut f = Box::new(InFlight {
            fut,
            req,
            class,
            token,
            ledgers,
            reservations,
            bound,
            cancelling: None,
            input_bearing,
        });
        // A first poll: an answer already there resumes the branch at once.
        match f.fut.as_mut().poll(cx) {
            Poll::Ready(a) => self.effect_done(id, &f, a),
            Poll::Pending => self.tasks[id].state = State::Effect(f),
        }
    }

    /// Admits a call by reservation (live), or takes the recorded decision (replay). A model
    /// request gets its effective `max_tokens`; a tool call that makes `n` calls
    /// (`dispatch_all`) reserves `n`, recorded under its key and `key~1`, `key~2`, ….
    fn admission(
        &self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        call: &mut Call,
        input: u64,
        cap: Option<&CapNode>,
    ) -> Result<Vec<Reservation>, Blocked> {
        let loc = Loc::default();
        // Only a model call (`generate`) is a cascade's attempt.
        let cap = cap.filter(|_| matches!(call, Call::Model(_)));
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            // A cascade's node is opened by its first call: its recorded opening must be the
            // one this program asks for.
            if let Some(cap) = cap
                && cap.name().is_none()
            {
                let name = key.to_string();
                match t.cap(&name) {
                    Some((f, caps)) if *f == *key.frame && caps == cap.caps() => {
                        // Opened under the frame's node as recorded, so the replay's ledgers
                        // hold and charge on it as the recording's did.
                        let Some(node) = frame.ledgers.open(frame.node, caps, 1) else {
                            return Err(Refusal(self.diverged(
                                id,
                                &format!("the cascade node `{name}` cannot be opened"),
                                loc,
                            )));
                        };
                        cap.opened(Arc::from(name), Some((frame.ledgers.clone(), node)));
                    }
                    _ => {
                        return Err(Refusal(self.diverged(
                            id,
                            &format!(
                                "the tape's `cap` event for `{name}` is missing or differs from \
                                 the cascade's `budget`"
                            ),
                            loc,
                        )));
                    }
                }
            }
            let n = match call {
                Call::Tool(_, n) => *n,
                Call::Model(_) | Call::Stream(_) | Call::Chat(..) => 1,
                Call::Embed(texts, _) => embed_calls(texts.len()),
                Call::Op(o) if is_compaction(o) => 1,
                _ => return Ok(Vec::new()),
            };
            // The replay holds what the recording held, and (`complete`) charges what it
            // charged, so its ledgers are the recording's at every point.
            let mut held = Vec::new();
            // A cascade's attempt holds on its node (and so its ancestors), as recorded.
            let hold_on = cap.and_then(CapNode::node).unwrap_or(frame.node);
            for i in 0..n {
                let k = sub_key(key, i);
                // The admission must name the ledgers it holds on (the load checks it too): a
                // cascade's attempt its node, since a tape that admitted it in the frame alone
                // would lift the node's caps; any other call its own frame.
                let node = cap.and_then(CapNode::name);
                let own = node.as_deref().unwrap_or(&*key.frame);
                let named = t.admitted_in(&k);
                let fail = match t.admission_named(&k) {
                    Some(_) if named.as_deref() != Some(own) => self.diverged(
                        id,
                        &if node.is_some() {
                            format!(
                                "the tape does not admit `{k}` against its cascade node `{own}`"
                            )
                        } else {
                            format!("the tape admits `{k}` outside its frame `{own}`")
                        },
                        loc,
                    ),
                    Some(Decision::Admit(_))
                        if i == 0 && self.card_differs(t.as_ref(), &k, frame, call) =>
                    {
                        self.diverged(
                            id,
                            &format!(
                                "the decoding capabilities of the model card admitted at `{k}` \
                                 differ from the tape's"
                            ),
                            loc,
                        )
                    }
                    Some(Decision::Admit(max)) => {
                        if let Some(slot) = model_max_tokens(call) {
                            *slot = max;
                        }
                        match t
                            .held_named(&k)
                            .and_then(|h| frame.ledgers.hold(hold_on, h, max))
                        {
                            Some(r) => {
                                held.push(r);
                                continue;
                            }
                            None => self.diverged(
                                id,
                                &format!("the tape's admission of `{k}` cannot be held"),
                                loc,
                            ),
                        }
                    }
                    Some(Decision::Refuse(which)) => {
                        let mut e = self.budget(id, which, frame.node, loc);
                        if let Some(cap) = cap
                            && t.cap_refused(&k)
                        {
                            cap.set_refused();
                            e.class = ErrClass::Catchable;
                        }
                        e
                    }
                    None => self.diverged(id, &format!("the tape has no admission for `{k}`"), loc),
                };
                // The calls admitted before it are given back, as recorded.
                for (j, r) in held.iter().enumerate() {
                    let a = self.charged(&sub_key(key, j as u64), Amounts::default());
                    let _ = frame.ledgers.complete(r, a);
                }
                return Err(Refusal(fail));
            }
            return Ok(held);
        }
        match call {
            Call::Tool(_, n) => {
                let mut held = Vec::new();
                for i in 0..*n {
                    let k = sub_key(key, i);
                    match frame.ledgers.admit_tool(frame.node) {
                        Ok(r) => {
                            self.record(Event::admit_named(&k, &key.frame, &r, None));
                            held.push(r);
                        }
                        Err(r) => {
                            self.record(Event::refuse_named(&k, &key.frame, r.which, None));
                            for (j, h) in held.iter().enumerate() {
                                let _ = frame.ledgers.cancel(h);
                                self.record(Event::Complete {
                                    key: sub_key(key, j as u64),
                                    actual: Amounts::default().into(),
                                });
                            }
                            return Err(Refusal(self.budget(id, r.which, r.node, loc)));
                        }
                    }
                }
                Ok(held)
            }
            // An embedding is ⌈n / 16⌉ model calls (chapter 06, `model.embed`), each admitted
            // for its share of the input and one output token. A compaction (`context.compact`,
            // `model ×1..6`) is admitted for the one model call it always makes, on the
            // default model.
            Call::Embed(..) | Call::Op(_) => {
                // Any other operation admits nothing.
                let Some((model, calls)) = model_floor(call) else {
                    return Ok(Vec::new());
                };
                let name = model.unwrap_or_else(|| crate::host::ModelRef(Arc::from("default")));
                let card = self
                    .host
                    .resolve_model(frame, &name)
                    .map_err(|e| Refusal(self.rt(id, e, loc)))?
                    .card;
                let mut held: Vec<Reservation> = Vec::new();
                let release = |s: &Self, held: &[Reservation]| {
                    for (j, h) in held.iter().enumerate() {
                        let _ = frame.ledgers.cancel(h);
                        s.record(Event::Complete {
                            key: sub_key(key, j as u64),
                            actual: Amounts::default().into(),
                        });
                    }
                };
                for i in 0..calls {
                    let k = sub_key(key, i);
                    let mc = ModelCall {
                        input: input.div_ceil(calls),
                        max_tokens: Some(1),
                        card,
                        min_reply: MIN_REPLY_TOKENS,
                    };
                    match frame.ledgers.admit_model(frame.node, &mc) {
                        Admission::Admitted(r) => {
                            self.record(Event::admit_named(&k, &key.frame, &r, Some(mc)));
                            held.push(r);
                        }
                        Admission::Wait { epoch, .. } => {
                            release(self, &held);
                            return Err(Wait(epoch));
                        }
                        Admission::Refused(r) => {
                            self.record(Event::refuse_named(&k, &key.frame, r.which, Some(mc)));
                            release(self, &held);
                            return Err(Refusal(self.budget(id, r.which, r.node, loc)));
                        }
                    }
                }
                Ok(held)
            }
            Call::Model(_) | Call::Stream(_) | Call::Chat(..) => {
                let name = model_ref(call);
                let card = self
                    .host
                    .resolve_model(frame, &name)
                    .map_err(|e| Refusal(self.rt(id, e, loc)))?
                    .card;
                let max = model_max_tokens(call).and_then(|m| *m);
                let mc = ModelCall {
                    input,
                    max_tokens: max,
                    card,
                    min_reply: MIN_REPLY_TOKENS,
                };
                // A cascade's attempt is admitted against its node, named on the tape.
                let (node, named) = match cap {
                    Some(cap) => {
                        let (n, name) = self.open_cap(id, key, frame, cap).map_err(Refusal)?;
                        (n, Some(name))
                    }
                    None => (frame.node, None),
                };
                let k = key.to_string();
                let at = named.as_deref().unwrap_or(&key.frame);
                // A cascade's attempt that both its node and the frame (or an ancestor) would
                // refuse is the frame's refusal.
                let admitted = if named.is_some() {
                    frame.ledgers.admit_model_within(node, frame.node, &mc)
                } else {
                    frame.ledgers.admit_model(node, &mc)
                };
                match admitted {
                    Admission::Admitted(r) => {
                        if let Some(slot) = model_max_tokens(call) {
                            *slot = r.max_tokens;
                        }
                        self.record(Event::admit_named(&k, at, &r, Some(mc)));
                        Ok(vec![r])
                    }
                    Admission::Wait { epoch, .. } => Err(Wait(epoch)),
                    Admission::Refused(r) => {
                        let by_cap = named.is_some() && r.node == node;
                        let mut ev = Event::refuse_named(&k, at, r.which, Some(mc));
                        if let Event::Refuse { by_cap: b, .. } = &mut ev {
                            *b = by_cap;
                        }
                        self.record(ev);
                        let mut e = self.budget(id, r.which, r.node, loc);
                        if let Some(cap) = cap.filter(|_| by_cap) {
                            cap.set_refused();
                            e.class = ErrClass::Catchable;
                        }
                        Err(Refusal(e))
                    }
                }
            }
            Call::Approve(_)
            | Call::Count(..)
            | Call::Event(_)
            | Call::Unknown(_)
            | Call::StreamNext
            | Call::StreamCancel => Ok(Vec::new()),
        }
    }

    /// A request with a hard thinking cap (`thinking.budget_tokens`, host API 6) to a model whose
    /// card says its backend cannot enforce one: the cap is advisory there, and a `log.warn`
    /// event names the model once per call site. The call is sent as it was.
    fn warn_thinking_cap(&mut self, frame: &FrameCtx, call: &Call, key: &EffectKey) {
        let cap = match call {
            Call::Model(m) | Call::Stream(m) => m.thinking_cap,
            Call::Chat(_, c) => c.thinking_cap,
            _ => None,
        };
        let Some(cap) = cap else {
            return;
        };
        let model = model_ref(call);
        let Ok(card) = self.host.resolve_model(frame, &model) else {
            return;
        };
        if card.card.thinking_cap || !self.cap_warned.insert(key.site) {
            return;
        }
        let message = format!(
            "`thinking.budget_tokens` ({cap}) is advisory: the backend of the model `{}` cannot enforce a thinking cap",
            model.0
        );
        let ev = crate::host::RatioEvent {
            builtin: Arc::from("log.warn"),
            key: key.clone(),
            args: vec![(Arc::from("message"), Value::text(&message))],
            secret: false,
        };
        if let Some(t) = &self.tape {
            t.output(&ev);
        }
        let _ = self.host.emit(frame, ev);
    }

    /// A request that requires its schema enforced (`decoding: constrained`) on a model
    /// whose card says the backend can enforce none is `Unsupported`, before anything is
    /// admitted or sent.
    fn decoding_check(&self, frame: &FrameCtx, call: &Call) -> Result<(), HostError> {
        let Some(model) = requires_schema(call) else {
            return Ok(());
        };
        let card = self.host.resolve_model(frame, model)?;
        if card.card.structured == crate::frame::Structured::None {
            return Err(HostError::unsupported(format!(
                "`decoding: constrained` needs a backend that enforces a schema, and the model \
                 `{}` enforces none (its card's `structured` is `none`)",
                model.0
            )));
        }
        Ok(())
    }

    /// In replay: whether the card capabilities recorded with a model call's admission
    /// (`structured`, `logprobs`; slice D) differ from what the replaying host resolves now, so a
    /// decision taken from them would not be the recording's. An embedding is not checked.
    fn card_differs(&self, t: &dyn Tape, key: &str, frame: &FrameCtx, call: &Call) -> bool {
        if !matches!(call, Call::Model(_) | Call::Stream(_) | Call::Chat(..)) {
            return false;
        }
        let Some(recorded) = t.admitted_card(key) else {
            return false;
        };
        match self.host.resolve_model(frame, &model_ref(call)) {
            Ok(live) => {
                live.card.structured != recorded.structured
                    || live.card.logprobs != recorded.logprobs
            }
            Err(_) => true,
        }
    }

    /// A cascade's `budget` node (live): opened under the frame's at its first call, named by
    /// that call's key, and recorded as the tape's `cap` event.
    fn open_cap(
        &self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        cap: &CapNode,
    ) -> Result<(NodeId, Arc<str>), RtError> {
        if let (Some(name), Some(node)) = (cap.name(), cap.node()) {
            return Ok((node, name));
        }
        let Some(node) = frame.ledgers.open(frame.node, cap.caps(), 1) else {
            return Err(self.budget(id, BudgetKind::ModelCalls, frame.node, Loc::default()));
        };
        let name: Arc<str> = Arc::from(key.to_string());
        self.record(Event::Cap {
            node: name.to_string(),
            frame: key.frame.to_string(),
            caps: cap.caps(),
        });
        cap.opened(Arc::clone(&name), Some((frame.ledgers.clone(), node)));
        Ok((node, name))
    }

    fn guard(&self, frame: &FrameCtx, call: Call) -> Result<Call, HostError> {
        Ok(match call {
            Call::Tool(mut t, n) => {
                self.host.check_tool(frame, &mut t)?;
                Call::Tool(t, n)
            }
            Call::Model(mut m) => {
                self.host.check_model(frame, &mut m)?;
                Call::Model(m)
            }
            Call::Stream(mut m) => {
                self.host.check_model(frame, &mut m)?;
                Call::Stream(m)
            }
            Call::Op(mut o) => {
                Guard::check_operation(&mut o)?;
                Call::Op(o)
            }
            c => c,
        })
    }

    /// Completes a call's reservations: a started tool call counts one `tool_calls` each,
    /// whatever it answered; a model call its actual charge.
    fn complete(&self, f: &InFlight, actual: Amounts) {
        let key = f.req.key();
        for (i, r) in f.reservations.iter().enumerate() {
            let a = if r.held.tool_calls > 0 {
                TOOL_CALL
            } else {
                actual
            };
            let a = self.charged(&sub_key(&key, i as u64), a);
            let _ = f.ledgers.complete(r, a);
            self.record(Event::Complete {
                key: sub_key(&key, i as u64),
                actual: a.into(),
            });
        }
    }

    /// Completes a call's reservations with everything they held.
    fn complete_held(&self, f: &InFlight) {
        let key = f.req.key();
        for (i, r) in f.reservations.iter().enumerate() {
            let a = self.charged(&sub_key(&key, i as u64), r.held);
            let _ = f.ledgers.complete(r, a);
            self.record(Event::Complete {
                key: sub_key(&key, i as u64),
                actual: a.into(),
            });
        }
    }

    /// What a completion under `key` charges: `live`, what the call reported (record, or no
    /// tape); in replay, what the tape recorded, whatever the replaying host reports (its
    /// replayed answers carry no usage). A completion the tape does not have diverges.
    pub(super) fn charged(&self, key: &str, live: Amounts) -> Amounts {
        match self.tape.as_ref().filter(|t| t.replaying()) {
            Some(t) => t.completed_named(key).unwrap_or(live),
            None => live,
        }
    }

    /// The scheduler's own bound `d` from now: the earlier of the host's timer and Ratio's
    /// own clock, so a host whose timer never fires cannot lift it.
    fn bound_timer(&self, d: Duration) -> HostFuture<()> {
        let host = self.host.timer(self.host.now() + d);
        let own = crate::host::sleep::Sleep::until(Instant::now() + d);
        Box::pin(Earliest(host, Box::pin(own)))
    }

    /// A call passed the scheduler's bound on it: a cancelled `abort` call the host did not
    /// acknowledge within the grace, or a `drain` call past its declared bound.
    fn expired(&mut self, id: TaskId, f: &InFlight) {
        f.token.cancel();
        let loc = f.req.loc;
        if let Some(scope) = f.cancelling {
            // Unacknowledged: the call may still be spending, so it is charged all it held.
            self.complete_held(f);
            self.record(Event::Ended {
                key: f.req.key().to_string(),
                outcome: "unacknowledged".to_owned(),
                digest: None,
            });
            self.tasks[id].state = State::Ready;
            if let Some(m) = &mut self.tasks[id].machine {
                m.cancel_branch(scope);
            }
            return;
        }
        self.complete(f, Amounts::default());
        let e = HostError::Timeout {
            message: format!("`{}` was failed at its declared bound", f.req.builtin),
        };
        let r = Err(e);
        if f.input_bearing
            && let Some(t) = &self.tape
            && let Err(msg) = t.answered(&f.req, &r)
        {
            self.abort = Some(self.diverged(id, &msg, loc));
            return;
        }
        let r = r.map_err(|e| self.rt(id, e, loc));
        self.resume(id, r);
    }

    /// A host call answered.
    fn effect_done(&mut self, id: TaskId, f: &InFlight, a: Answer) {
        self.complete(f, a.actual);
        let loc = f.req.loc;
        if let Some(scope) = f.cancelling {
            // The token fired and the host acknowledged: how the call ended is recorded.
            let outcome = match &a.result {
                Err(HostError::Cancelled(o)) => *o,
                _ => CancelOutcome::Aborted,
            };
            self.record(Event::Ended {
                key: f.req.key().to_string(),
                outcome: outcome.name().to_owned(),
                digest: None,
            });
            self.tasks[id].state = State::Ready;
            if let Some(m) = &mut self.tasks[id].machine {
                m.cancel_branch(scope);
            }
            return;
        }
        let result = if &*f.req.builtin == "meta.setting" {
            Self::bounded_setting(a.result)
        } else {
            a.result
        };
        if f.input_bearing
            && let Some(t) = &self.tape
            && let Err(msg) = t.answered(&f.req, &result)
        {
            self.abort = Some(self.diverged(id, &msg, loc));
            return;
        }
        // A plain `model.chat` was taped as the host's reply facts: the program gets the
        // `ModelReply` built from them.
        let result = match result {
            Ok(v) if &*f.req.builtin == "model.chat" => {
                let reply = bridge::value_response(&v);
                let model = v
                    .field("model")
                    .and_then(|m| m.as_text().map(str::to_owned))
                    .unwrap_or_default();
                crate::ratio_tools::note_repeats(
                    self.machine_of(id).shared(),
                    &f.req,
                    &reply.tool_calls,
                );
                crate::model::chat_reply_value(self.machine_of(id).prepared(), &reply, &model)
            }
            // A typed tool answer (`HOST_API_VERSION` 5) was taped as the host gave it: the
            // program gets its `ToolResult`s, paired with the calls by id.
            Ok(v) if returns_tool_result(&f.req.builtin) => self.tool_answer(id, &f.req, v),
            other => other,
        };
        let r = result.map_err(|e| self.rt(id, e, loc));
        self.resume(id, r);
    }

    /// A `tools.dispatch`, `tools.dispatch_all` or `tools.refuse` answer: a typed one becomes the
    /// program's `ToolResult` (a list of them for `dispatch_all`), each result paired with its
    /// call by id; any other value is the host's own, passed on.
    fn tool_answer(&self, id: TaskId, req: &EffectRequest, v: Value) -> Result<Value, HostError> {
        let Some(results) = crate::host::tools_read_results(&v) else {
            return Ok(v);
        };
        let invalid = |message: String| HostError::Invalid { message };
        let results = results.map_err(invalid)?;
        let args = bridge::named_args(req);
        // A routed dispatch (R-HL/S1): the host must give back each result it was handed.
        let answered = crate::host::answered_in(&args)?;
        crate::ratio_tools::check_echo(&answered, &results).map_err(invalid)?;
        let find = |name: &str| args.iter().find(|(n, _)| &**n == name).map(|(_, x)| x);
        let all = &*req.builtin == "tools.dispatch_all";
        let calls = if all {
            find("calls").and_then(Value::elements).unwrap_or_default()
        } else {
            find("call").cloned().into_iter().collect()
        };
        let mut built =
            crate::model::tool_results_value(self.machine_of(id).prepared(), &calls, results)
                .map_err(invalid)?;
        if all {
            Value::list(built).map_err(|f| invalid(format!("the tool results: {f:?}")))
        } else {
            built
                .pop()
                .ok_or_else(|| invalid("no tool result".to_owned()))
        }
    }

    fn resume(&mut self, id: TaskId, r: Result<Value, RtError>) {
        self.tasks[id].state = State::Ready;
        if let Some(m) = &mut self.tasks[id].machine {
            m.resume_effect(r);
        }
    }

    fn machine_of(&self, id: TaskId) -> &Machine {
        self.tasks[id]
            .machine
            .as_ref()
            .or(self.tasks[0].machine.as_ref())
            .expect("the entry's machine is present")
    }

    fn rt(&self, id: TaskId, e: HostError, loc: Loc) -> RtError {
        self.machine_of(id).host_error(e, loc)
    }

    fn budget(&self, id: TaskId, which: BudgetKind, node: NodeId, loc: Loc) -> RtError {
        self.machine_of(id).budget_error(which, node, loc)
    }

    /// A replay divergence, also recorded as the tape's (the first one is the reported cause).
    fn diverged(&self, id: TaskId, message: &str, loc: Loc) -> RtError {
        if let Some(t) = &self.tape {
            t.note_divergence(message);
        }
        self.machine_of(id).replay_error(message, loc)
    }

    /// The scheduler's own `Replay` error (an abort, or a branch that cannot run): not recorded
    /// as the tape's divergence, which a real divergence already is when there is one.
    fn fault(&self, id: TaskId, message: &str) -> RtError {
        self.machine_of(id).replay_error(message, Loc::default())
    }

    // ---- constructs ----

    fn park(&mut self, id: TaskId, info: ForkInfo) {
        let fork_id: Arc<str> = Arc::from(format!(
            "{}|c{}#{}",
            self.tasks[id].label, info.site, info.occurrence
        ));
        let count = info.count as usize;
        self.release_slot(id);
        self.tasks[id].state = State::Parked;
        // A timeout recorded at the point it parked fires once the construct ends; so does
        // the task's own cancellation recorded while it was parked (its branches are cancelled
        // at their own recorded points, and it is cancelled when it resumes, as recorded).
        match self.replay_due(id) {
            Some(0) => self.tasks[id].cancelled = true,
            Some(scope) => {
                self.tasks[id].scopes.retain(|(s, _, _)| s.id != scope);
                self.tasks[id].scope_cancel = Some(scope);
            }
            None => {}
        }
        self.tasks[id].fork = Some(ForkRun {
            info,
            id: fork_id,
            children: vec![None; count],
            next: 0,
            live: 0,
            results: (0..count).map(|_| None).collect(),
            failed: None,
            winner: None,
            closed: false,
            steps: 0,
            fold: None,
        });
        if self.is_fold(id) {
            let init = self.tasks[id]
                .machine
                .as_ref()
                .and_then(Machine::fold_init)
                .unwrap_or_default();
            if let Some(f) = &mut self.tasks[id].fork {
                f.fold = Some(FoldRun {
                    acc: init,
                    delivered: 0,
                    stopped: false,
                    busy: false,
                    over: false,
                    completed: std::collections::VecDeque::new(),
                    order: None,
                    step: None,
                    labels: crate::labels::Labels::NONE,
                });
            }
        }
        self.queue_next(id);
    }

    /// Queues the next branches of task `p`'s construct, as many as may start.
    fn queue_next(&mut self, p: TaskId) {
        let inherited = self.deadline(p);
        loop {
            let Some(f) = &mut self.tasks[p].fork else {
                return;
            };
            if f.closed || f.next >= f.info.count || f.info.limit.is_some_and(|l| f.live >= l) {
                return;
            }
            let idx = f.next;
            f.next += 1;
            let skipped = self
                .tape
                .as_ref()
                .filter(|t| t.replaying())
                .is_some_and(|t| t.skipped(&f.id, idx));
            let (site, occ, node) = (f.info.site, f.info.occurrence, f.info.frame.node);
            let construct = Arc::clone(&f.id);
            if !skipped {
                f.live += 1;
            }
            let mut order = self.tasks[p].order.clone();
            order.extend([site, occ, idx]);
            let id = self.tasks.len();
            let mut t = Task::new(None, Some(p), idx, node);
            t.order.clone_from(&order);
            t.inherited = inherited;
            // A branch started by a stream's callback is held to the callback's rule.
            t.in_callback = self.tasks[p].stream.is_some() || self.tasks[p].in_callback;
            self.tasks.push(t);
            if let Some(f) = &mut self.tasks[p].fork {
                f.children[idx as usize] = Some(id);
            }
            if skipped {
                // In record it never started: it does not start in replay either.
                self.tasks[id].cancelled = true;
                let e = self.cancelled_error(p);
                self.tasks[id].state = State::Done(Outcome::Raised(e.clone()));
                if let Some(f) = &mut self.tasks[p].fork {
                    f.results[idx as usize] = Some(Err(e));
                }
                continue;
            }
            let _ = construct;
            self.queue.insert((1, order), id);
        }
    }

    fn cancelled_error(&self, id: TaskId) -> RtError {
        let mut e = self.fault(id, "the branch was cancelled before it started");
        e.class = ErrClass::Cancelled;
        e
    }

    fn task_done(&mut self, id: TaskId, outcome: Outcome) {
        self.orphaned(id);
        self.release_slot(id);
        let steps = self.tasks[id].machine.as_ref().map_or(0, Machine::steps);
        if self.replaying() && self.tasks[id].replay_cancel.is_some() && !self.tasks[id].cancelled {
            // A branch recorded as cancelled must reach its cancellation point.
            let msg = format!(
                "the branch `{}` ended before its recorded cancellation point",
                self.tasks[id].label
            );
            self.abort = Some(self.diverged(id, &msg, Loc::default()));
        }
        let Some(p) = self.tasks[id].parent else {
            self.tasks[id].state = State::Done(outcome);
            return;
        };
        self.record(Event::Steps {
            branch: self.tasks[id].label.to_string(),
            steps,
        });
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying())
            && let Err(msg) = t.check_steps(&self.tasks[id].label, steps)
        {
            self.abort = Some(self.diverged(id, &msg, Loc::default()));
        }
        // Its frames are closed and its values are in the outcome: free the machine.
        self.tasks[id].machine = None;
        self.tasks[id].scopes.clear();
        self.tasks[id].state = State::Done(outcome.clone());
        let index = self.tasks[id].index;
        let was_cancelled = self.tasks[id].cancelled;
        let replaying = self.replaying();
        let Some(f) = &mut self.tasks[p].fork else {
            return;
        };
        f.live = f.live.saturating_sub(1);
        f.steps = f.steps.saturating_add(steps);
        let r = match outcome {
            Outcome::Returned(v) => Ok(v),
            Outcome::Raised(e) => Err(e),
        };
        let mut cancel_rest = false;
        let fold = matches!(f.info.kind, ForkKind::Fold { .. });
        match (&r, f.info.kind) {
            (_, ForkKind::Fold { .. }) => {}
            // A program defect or a divergence ends every construct around it.
            (Err(e), _) if matches!(e.class, ErrClass::Fatal | ErrClass::Replay) => {
                if f.failed.is_none() {
                    f.failed = Some((index, e.clone()));
                }
                cancel_rest = true;
            }
            (Err(e), ForkKind::All) if !was_cancelled => {
                if f.failed.is_none() {
                    f.failed = Some((index, e.clone()));
                    cancel_rest = !replaying;
                }
            }
            (Ok(v), ForkKind::Race) if !was_cancelled && f.winner.is_none() => {
                f.winner = Some((index, v.clone()));
                cancel_rest = !replaying;
            }
            (Err(e), ForkKind::Race) if !was_cancelled && e.class != ErrClass::Catchable => {
                if f.failed.is_none() {
                    f.failed = Some((index, e.clone()));
                }
                cancel_rest = true;
            }
            _ => {}
        }
        if fold {
            cancel_rest = self.fold_outcome(p, index, &r, was_cancelled);
        }
        if let Some(f) = &mut self.tasks[p].fork {
            f.results[index as usize] = Some(r);
        }
        if cancel_rest {
            if let Some(f) = &mut self.tasks[p].fork {
                f.closed = true;
            }
            self.cancel_children(p);
        } else {
            self.queue_next(p);
            if fold {
                self.fold_next(p);
            }
        }
        self.maybe_join(p);
    }

    fn cancel_children(&mut self, p: TaskId) {
        let kids: Vec<TaskId> = self.tasks[p]
            .fork
            .as_mut()
            .map(|f| {
                f.closed = true;
                f.children.iter().flatten().copied().collect()
            })
            .unwrap_or_default();
        if self.replaying() {
            // In replay, branches are cancelled at their recorded points only, except that
            // one never started does not start.
            return;
        }
        let construct = self.tasks[p].fork.as_ref().map(|f| Arc::clone(&f.id));
        if let (Some(c), Some(f)) = (construct, &self.tasks[p].fork) {
            for i in f.next..f.info.count {
                self.record(Event::Skipped {
                    construct: c.to_string(),
                    index: i,
                });
            }
        }
        for k in kids {
            self.cancel_task(k);
        }
        // A fold's `step`, while it runs.
        if let Some(s) = self.tasks[p]
            .fork
            .as_ref()
            .and_then(|f| f.fold.as_ref())
            .filter(|f| f.busy)
            .and_then(|f| f.step)
        {
            self.cancel_task(s);
        }
    }

    /// When every started branch of `p`'s construct has ended, answers it.
    fn maybe_join(&mut self, p: TaskId) {
        let Some(f) = &self.tasks[p].fork else {
            return;
        };
        let started_all = f.closed || f.next >= f.info.count;
        let all_done = f
            .children
            .iter()
            .flatten()
            .all(|&c| matches!(self.tasks[c].state, State::Done(_)));
        if !started_all || !all_done {
            return;
        }
        if self.is_fold(p) {
            if !self.fold_settled(p) {
                return;
            }
            let (r, step_steps) = self.fold_result(p);
            let Some(f) = self.tasks[p].fork.take() else {
                return;
            };
            self.tasks[p].pending_steps = f.steps.saturating_add(step_steps);
            self.tasks[p].state = State::NeedSlot(Some(Resumption::Fold(r)));
            let order = self.tasks[p].order.clone();
            self.queue.insert((0, order), p);
            return;
        }
        let Some(mut f) = self.tasks[p].fork.take() else {
            return;
        };
        let tape = self.tape.clone().filter(|t| t.replaying());
        let joined = match f.info.kind {
            ForkKind::All => {
                let fatal = f.failed.take();
                let failed = match (&tape, fatal) {
                    (_, Some((i, e))) if e.class != ErrClass::Catchable => Some((i, e)),
                    // In replay the failing branch is the recorded one.
                    (Some(t), _) => t.first_failure(&f.id).and_then(|i| {
                        f.results
                            .get(i as usize)
                            .and_then(|r| r.as_ref().and_then(|r| r.as_ref().err().cloned()))
                            .map(|e| (i, e))
                    }),
                    (None, failed) => failed,
                };
                match failed {
                    Some((i, e)) => {
                        self.record(Event::ParFailed {
                            construct: f.id.to_string(),
                            index: i,
                        });
                        Joined::Failed(e)
                    }
                    None => Joined::Values(
                        f.results
                            .into_iter()
                            .map(|r| r.and_then(Result::ok).unwrap_or_default())
                            .collect(),
                    ),
                }
            }
            ForkKind::Fold { .. } => Joined::Failed(self.fault(p, "a fold joined as a construct")),
            ForkKind::Settled => Joined::Settled(
                f.results
                    .into_iter()
                    .map(|r| r.unwrap_or_else(|| Ok(Value::unit())))
                    .collect(),
            ),
            ForkKind::Race => {
                let winner = match &tape {
                    Some(t) => t.winner(&f.id).and_then(|i| {
                        f.results
                            .get(i as usize)
                            .and_then(|r| r.as_ref().and_then(|r| r.as_ref().ok().cloned()))
                            .map(|v| (i, v))
                    }),
                    None => f.winner.take(),
                };
                if let Some((_, e)) = f.failed.take() {
                    Joined::Failed(e)
                } else if let Some((i, v)) = winner {
                    self.record(Event::RaceWon {
                        construct: f.id.to_string(),
                        index: i,
                    });
                    Joined::Won(v)
                } else {
                    // Every branch failed: the failure of the first in written order.
                    let first = f.results.into_iter().flatten().find_map(Result::err);
                    Joined::Failed(first.unwrap_or_else(|| self.cancelled_error(p)))
                }
            }
        };
        self.tasks[p].pending_steps = f.steps;
        // Re-queued ahead of every branch waiting to start.
        self.tasks[p].state = State::NeedSlot(Some(Resumption::Joined(joined)));
        let order = self.tasks[p].order.clone();
        self.queue.insert((0, order), p);
    }

    fn resume_parked(&mut self, id: TaskId, r: Resumption) {
        let steps = std::mem::take(&mut self.tasks[id].pending_steps);
        let cancel = self.tasks[id].cancelled;
        let scope = self.tasks[id].scope_cancel.take();
        self.tasks[id].state = State::Ready;
        if let Some(m) = &mut self.tasks[id].machine {
            match r {
                Resumption::Joined(joined) => m.join(joined, steps),
                Resumption::Fold(f) => m.join_fold(f, steps),
                Resumption::Cache(a) => {
                    if !cancel && scope.is_none() {
                        m.cache_answer(a);
                    }
                }
            }
            if cancel {
                m.cancel_branch(0);
            } else if let Some(s) = scope {
                m.cancel_branch(s);
            }
        }
    }

    // ---- cancellation ----

    /// Cancels task `id` and everything below it (live).
    fn cancel_task(&mut self, id: TaskId) {
        if self.tasks[id].cancelled || matches!(self.tasks[id].state, State::Done(_)) {
            return;
        }
        self.tasks[id].cancelled = true;
        // Outstanding drains owned inside it move up.
        self.reparent_from(id);
        if self.tasks[id].machine.is_none() {
            // Queued, never started: it never runs.
            let key = self
                .queue
                .iter()
                .find(|(_, v)| **v == id)
                .map(|(k, _)| k.clone());
            if let Some(k) = key {
                self.queue.remove(&k);
            }
            let p = self.tasks[id].parent.unwrap_or(0);
            let e = self.cancelled_error(p);
            if let Some(f) = &self.tasks[p].fork {
                let c = f.id.to_string();
                let index = self.tasks[id].index;
                self.record(Event::Skipped {
                    construct: c,
                    index,
                });
            }
            self.not_started(id, e);
            return;
        }
        let (effects, steps) = self.point(id);
        self.record(Event::CancelPoint {
            branch: self.tasks[id].label.to_string(),
            effects,
            steps,
        });
        let state = std::mem::replace(&mut self.tasks[id].state, State::Ready);
        match state {
            State::Effect(f) => self.cancel_effect(id, f, 0),
            State::Streaming => {
                self.abandon_stream(id);
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(0);
                }
            }
            State::Parked => {
                self.tasks[id].state = State::Parked;
                self.cancel_children(id);
                self.maybe_join(id);
            }
            // A parked task whose construct is done: it is cancelled when it resumes.
            State::NeedSlot(j) => self.tasks[id].state = State::NeedSlot(j),
            State::Done(o) => self.tasks[id].state = State::Done(o),
            // A waiter's cancellation ends only its wait; it unwinds once it has a slot.
            State::CacheWait => {
                self.leave_wait(id);
                self.tasks[id].state = State::NeedSlot(Some(Resumption::Cache(
                    crate::control::CacheAnswer::Fail(self.cancelled_error(id)),
                )));
                let order = self.tasks[id].order.clone();
                self.queue.insert((0, order), id);
            }
            State::Idle => self.tasks[id].state = State::Idle,
            State::Ready
            | State::Waiting(_)
            | State::Pool(_)
            | State::Fenced(_)
            | State::Sleep(_) => {
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(0);
                }
            }
        }
    }

    /// A branch cancelled before it started ends without running.
    fn not_started(&mut self, id: TaskId, e: RtError) {
        let Some(p) = self.tasks[id].parent else {
            return;
        };
        self.tasks[id].state = State::Done(Outcome::Raised(e.clone()));
        let index = self.tasks[id].index;
        if let Some(f) = &mut self.tasks[p].fork {
            f.live = f.live.saturating_sub(1);
            f.results[index as usize] = Some(Err(e));
        }
        self.maybe_join(p);
    }

    /// Ends an effect in flight by its class (`scope` 0: the branch's cancellation; else a
    /// timeout scope's).
    fn cancel_effect(&mut self, id: TaskId, mut f: Box<InFlight>, scope: u32) {
        if f.req.in_defer {
            // Effects in `defer` blocks are exempt from cancellation.
            self.tasks[id].state = State::Effect(f);
            return;
        }
        f.token.cancel();
        match f.class.class {
            CancelClass::Abort => {
                // The scope returns once the host acknowledges, or after the grace.
                f.cancelling = Some(scope);
                f.bound = Some(self.bound_timer(self.abort_grace));
                self.tasks[id].state = State::Effect(f);
            }
            CancelClass::Drain => {
                let owner = self.owner(id, scope);
                let path = self.owner_path(owner);
                self.fence.hold(owner.1);
                self.record(Event::Reparent {
                    key: f.req.key().to_string(),
                    owner: path.to_string(),
                });
                self.drains.push(Drain {
                    call: *f,
                    owner: owner.1,
                });
                self.tasks[id].state = State::Ready;
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(scope);
                }
            }
        }
    }

    /// The frame an outstanding drain of task `id` belongs to: for a timeout scope, the frame
    /// the scope was entered in; for a cancelled branch, the frame of the nearest enclosing
    /// construct whose task is not itself being cancelled; else the turn's.
    fn owner(&self, id: TaskId, scope: u32) -> (TaskId, NodeId) {
        if scope != 0
            && let Some((s, _, _)) = self.tasks[id].scopes.iter().find(|(s, _, _)| s.id == scope)
        {
            return (id, s.frame);
        }
        let mut t = id;
        while let Some(p) = self.tasks[t].parent {
            if !self.tasks[p].cancelled {
                let node = self.tasks[p]
                    .fork
                    .as_ref()
                    .map_or(self.tasks[p].slot_node, |f| f.info.frame.node);
                return (p, node);
            }
            t = p;
        }
        (0, self.turn_node())
    }

    fn turn_node(&self) -> NodeId {
        self.tasks[0]
            .machine
            .as_ref()
            .map_or(self.tasks[0].slot_node, Machine::session_node)
    }

    fn owner_path(&self, owner: (TaskId, NodeId)) -> Arc<str> {
        self.tasks[owner.0]
            .machine
            .as_ref()
            .and_then(|m| m.path_of(owner.1))
            .unwrap_or_else(|| Arc::from("turn"))
    }

    /// Moves the outstanding drains owned by frames inside task `id` to its own owner.
    fn reparent_from(&mut self, id: TaskId) {
        if self.drains.is_empty() {
            return;
        }
        let inside: Vec<NodeId> = self.frames_inside(id);
        let moving: Vec<usize> = (0..self.drains.len())
            .filter(|&i| inside.contains(&self.drains[i].owner))
            .collect();
        if moving.is_empty() {
            return;
        }
        let owner = self.owner(id, 0);
        let path = self.owner_path(owner);
        for i in moving {
            let old = self.drains[i].owner;
            self.fence.release(old);
            self.fence.hold(owner.1);
            self.drains[i].owner = owner.1;
            let key = self.drains[i].call.req.key().to_string();
            self.record(Event::Reparent {
                key,
                owner: path.to_string(),
            });
        }
    }

    /// The ledger nodes of the frames open in task `id` and its descendants, below the frame
    /// it started in.
    fn frames_inside(&self, id: TaskId) -> Vec<NodeId> {
        let mut out = Vec::new();
        let mut stack = vec![id];
        while let Some(t) = stack.pop() {
            if let Some(m) = &self.tasks[t].machine {
                out.extend(m.open_nodes());
            }
            if let Some(f) = &self.tasks[t].fork {
                stack.extend(f.children.iter().flatten().copied());
            }
        }
        let start = self.tasks[id].slot_node;
        out.retain(|n| *n != start);
        out
    }

    /// An outstanding drain finished: its reservation is completed with the actual charge.
    fn drain_done(&mut self, d: &Drain, a: &Answer) {
        self.fence.release(d.owner);
        self.complete(&d.call, a.actual);
        let outcome = match &a.result {
            Err(HostError::Cancelled(o)) => *o,
            _ => CancelOutcome::Drained,
        };
        // A drained call's discarded answer (a value or a failure) is on the tape, so replay
        // can check the outcome against it.
        if outcome == CancelOutcome::Drained
            && let Some(t) = &self.tape
            && let Err(msg) = t.answered(&d.call.req, &a.result)
            && !t.replaying()
            && self.abort.is_none()
        {
            // An answer the recording cannot write fails the turn (a replay reports its own
            // divergence).
            self.abort = Some(self.fault(0, &msg));
        }
        let digest = match &a.result {
            Ok(v) => self.tape.as_ref().map(|t| t.value_digest(v)),
            Err(_) => None,
        };
        self.record(Event::Ended {
            key: d.call.req.key().to_string(),
            outcome: outcome.name().to_owned(),
            digest,
        });
    }

    /// An outstanding drain passed its declared bound: the fence releases, its reservation is
    /// completed, and the failure is on the tape.
    fn drain_failed(&mut self, d: &Drain) {
        d.call.token.cancel();
        self.fence.release(d.owner);
        self.complete(&d.call, Amounts::default());
        self.record(Event::Ended {
            key: d.call.req.key().to_string(),
            outcome: "failed".to_owned(),
            digest: None,
        });
    }

    /// A timeout scope of task `id` fired (live).
    fn fire_timeout(&mut self, id: TaskId, scope: TimeoutScope) {
        if matches!(self.tasks[id].state, State::Done(_)) {
            return;
        }
        let (effects, steps) = self.point(id);
        self.record(Event::TimeoutFired {
            branch: self.tasks[id].label.to_string(),
            scope: scope.id,
            effects,
            steps,
        });
        let state = std::mem::replace(&mut self.tasks[id].state, State::Ready);
        match state {
            State::Effect(f) => self.cancel_effect(id, f, scope.id),
            State::Streaming => {
                self.abandon_stream(id);
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(scope.id);
                }
            }
            State::Parked => {
                self.tasks[id].state = State::Parked;
                self.tasks[id].scope_cancel = Some(scope.id);
                self.cancel_children(id);
                self.maybe_join(id);
            }
            State::NeedSlot(j) => {
                self.tasks[id].state = State::NeedSlot(j);
                self.tasks[id].scope_cancel = Some(scope.id);
            }
            State::Done(o) => self.tasks[id].state = State::Done(o),
            State::CacheWait => {
                self.leave_wait(id);
                self.tasks[id].scope_cancel = Some(scope.id);
                self.tasks[id].state = State::NeedSlot(Some(Resumption::Cache(
                    crate::control::CacheAnswer::Fail(self.cancelled_error(id)),
                )));
                let order = self.tasks[id].order.clone();
                self.queue.insert((0, order), id);
            }
            State::Idle => self.tasks[id].state = State::Idle,
            State::Ready
            | State::Waiting(_)
            | State::Pool(_)
            | State::Fenced(_)
            | State::Sleep(_) => {
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(scope.id);
                }
            }
        }
    }

    // ---- the end ----

    /// When the entry has ended and no drain is outstanding (the turn's fence), the
    /// evaluation is finished.
    fn finish(&mut self) -> bool {
        if let Some(e) = self.abort.take() {
            // A divergence ends everything at once.
            self.finished = Some(self.finished_with(Outcome::Raised(e)));
            return true;
        }
        let State::Done(o) = &self.tasks[0].state else {
            return false;
        };
        if !self.drains.is_empty() || !self.abandoned.is_empty() {
            return false;
        }
        let mut outcome = o.clone();
        if let Some(t) = &self.tape
            && let Err(msg) = t.turn_end(&outcome, self.machine_of(0).prepared())
        {
            outcome = Outcome::Raised(self.diverged(0, &msg, Loc::default()));
        }
        self.commit();
        self.finished = Some(self.finished_with(outcome));
        true
    }

    fn finished_with(&self, outcome: Outcome) -> Finished {
        let m = self.machine_of(0);
        Finished {
            outcome,
            steps: m.steps(),
            heap_peak: m.heap().ledger().map_or(0, crate::heap::HeapLedger::peak),
            notices: m
                .shared()
                .notices
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }
}

/// Resolves when the first of two timers does.
struct Earliest(HostFuture<()>, Pin<Box<crate::host::sleep::Sleep>>);

impl Future for Earliest {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0.as_mut().poll(cx).is_ready() || self.1.as_mut().poll(cx).is_ready() {
            Poll::Ready(())
        } else {
            Poll::Pending
        }
    }
}

/// Why a call could not be admitted now.
enum Blocked {
    /// Below the reply floor while reservations are held: retry after this release epoch.
    Wait(u64),
    /// Refused (or diverged, in replay).
    Refusal(RtError),
}

use Blocked::{Refusal, Wait};

struct ThreadWaker(Thread);

impl Wake for ThreadWaker {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Runs a future to completion on the current thread (standard library only).
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let waker = Waker::from(Arc::new(ThreadWaker(thread::current())));
    let mut cx = Context::from_waker(&waker);
    loop {
        if let Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        thread::park();
    }
}
