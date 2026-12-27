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
use crate::frame::{Amounts, BudgetKind, FrameCtx, Ledgers, NodeId, Reservation};
use crate::host::bridge::{self, Call};
use crate::host::{
    CancelClass, CancelOutcome, EffectKey, Guard, Host, HostError, HostFuture, RatioEvent,
    ToolClass,
};
use crate::machine::{CancelToken, EffectRequest, Machine, Outcome, Suspend};
use crate::tape::{Event, Tape};
use crate::value::Value;

mod admission;
mod call;
mod control;
mod refinement;
mod resume_approval;
mod resume_barrier;
mod resume_decisions;
mod resume_reissue;
mod resume_resolve;
mod stream;
mod tasks;

pub(crate) use stream::read_stream_record;

use control::{Caches, FoldRun, Resumption};
use tasks::Tasks;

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
    /// The compactor's model calls the host reports while the call runs.
    compactor: crate::host::CompactorMeter,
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
    /// Waiting without width at the replay barrier.
    ResumeWait,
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

impl ForkRun {
    /// Records the result of branch `index`.
    fn set_result(&mut self, index: u32, r: Result<Value, RtError>) {
        if let Some(slot) = self.results.get_mut(index as usize) {
            *slot = Some(r);
        }
    }

    /// Records the task that runs branch `index`.
    fn set_child(&mut self, index: u32, id: TaskId) {
        if let Some(slot) = self.children.get_mut(index as usize) {
            *slot = Some(id);
        }
    }

    /// Takes the end of branch `index` (`r`) into the construct's bookkeeping: the first
    /// failure, the race's winner. Returns whether the rest of the branches are to be
    /// cancelled.
    fn settle(
        &mut self,
        index: u32,
        r: &Result<Value, RtError>,
        was_cancelled: bool,
        replaying: bool,
    ) -> bool {
        match (r, self.info.kind) {
            (_, ForkKind::Fold { .. }) => false,
            // A program defect or a divergence ends every construct around it.
            (Err(e), _) if matches!(e.class, ErrClass::Fatal | ErrClass::Replay) => {
                self.failed.get_or_insert_with(|| (index, e.clone()));
                true
            }
            (Err(e), ForkKind::All) if !was_cancelled => {
                let first = self.failed.is_none();
                self.failed.get_or_insert_with(|| (index, e.clone()));
                first && !replaying
            }
            (Ok(v), ForkKind::Race) if !was_cancelled && self.winner.is_none() => {
                self.winner = Some((index, v.clone()));
                !replaying
            }
            (Err(e), ForkKind::Race) if !was_cancelled && e.class != ErrClass::Catchable => {
                self.failed.get_or_insert_with(|| (index, e.clone()));
                true
            }
            _ => false,
        }
    }
}

enum DeferredSuspension {
    Dispatch(Suspend),
    Call(EffectRequest),
    Reissue(EffectRequest),
    Answer(EffectRequest, Result<Value, HostError>),
    OpenCall {
        request: EffectRequest,
        call: Call,
        reservations: Vec<(String, Reservation)>,
        cancel_scope: Option<u32>,
    },
}

struct HeldOutput {
    task: TaskId,
    task_count: usize,
    frame: FrameCtx,
    event: RatioEvent,
}

struct Task {
    resume_wait: Option<DeferredSuspension>,
    resume_new_scopes: HashSet<u32>,
    /// The construct the recorded parent cancellation reached while parked.
    resume_cancelled_fork: Option<Arc<str>>,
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
            resume_wait: None,
            resume_new_scopes: HashSet::new(),
            resume_cancelled_fork: None,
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

pub(crate) type ReissueObserver = Box<dyn Fn(EffectKey, &Call) + Send + Sync>;

/// The scheduler.
struct Scheduler {
    host: Arc<Guard>,
    tasks: Tasks,
    /// Tasks waiting for a slot, by `(class, order)`: class 0 for a parked task resuming
    /// (ahead of every other waiter), 1 for an eligible new branch, and 2 for a branch
    /// without prefix evidence waiting for the live switch. Class 3 holds ready tasks
    /// that have reached their local prefix frontier. Then program order.
    queue: BTreeMap<(u8, Vec<u32>), TaskId>,
    draining_resume_frontier: bool,
    fence: Arc<Fence>,
    drains: Vec<Drain>,
    cancel: CancelToken,
    cancel_seen: bool,
    tape: Option<Arc<dyn Tape>>,
    finished: Option<Finished>,
    started: Instant,
    elapsed_before: Duration,
    resume_decisions: resume_decisions::ResumeDecisions,
    resume_outputs: Vec<HeldOutput>,
    resume_cancelled_open: Vec<resume_resolve::CancelledOpen>,
    reissuing: HashSet<String>,
    observe_reissue: Option<ReissueObserver>,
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
    /// Call sites already warned about a backend that cannot stream reasoning.
    watch_warned: HashSet<([u8; 32], u32)>,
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
                tasks: Tasks::with_root(root),
                queue,
                draining_resume_frontier: false,
                fence,
                drains: Vec::new(),
                cancel,
                cancel_seen: false,
                tape: None,
                finished: None,
                started,
                elapsed_before: Duration::ZERO,
                resume_decisions: resume_decisions::ResumeDecisions::default(),
                resume_outputs: Vec::new(),
                resume_cancelled_open: Vec::new(),
                reissuing: HashSet::new(),
                observe_reissue: None,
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
                watch_warned: HashSet::new(),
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
        let overlay = self.machine().overlay_pin;
        tape.turn_start_with_overlay(self.s.host.seed(), &root, overlay);
        // A replay's frames open with the rooms the recording's did.
        if tape.replaying()
            && let Some(m) = self.s.tasks[0].machine.as_mut()
        {
            let t = Arc::clone(&tape);
            m.set_rooms(crate::frame::stack::Rooms(Arc::new(move |path| {
                t.frame_room(path)
            })));
        }
        self.s.elapsed_before = tape.elapsed_before();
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

    /// Supplies a typed observation of reissue decisions to the synthetic test runner.
    pub(crate) fn observe_reissues(mut self, observer: ReissueObserver) -> Evaluation {
        self.s.observe_reissue = Some(observer);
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

/// Whether an operation is `context.safe_point`, which runs the compactor when one is due.
fn is_safe_point(o: &crate::host::Operation) -> bool {
    &*o.builtin == "context.safe_point"
}

/// What a call is charged once the compactor's calls are counted. `context.compact`'s own
/// charge is the floor of one call for the compactor itself, so the two are not added: the
/// larger of each amount counts. Every other call made its own calls besides the compactor's.
fn with_compactor(builtin: &str, own: Amounts, compactor: Amounts) -> Amounts {
    let join: fn(u64, u64) -> u64 = if builtin == "context.compact" {
        Ord::max
    } else {
        u64::saturating_add
    };
    Amounts {
        tokens: join(own.tokens, compactor.tokens),
        cost: join(own.cost, compactor.cost),
        model_calls: join(own.model_calls, compactor.model_calls),
        ..own
    }
}

/// The model (`None`: the default) and the number of model calls a call is admitted for before
/// it runs: an embedding's batches, and the one model call a compaction always makes. Any other
/// call is admitted by its own rule.
fn model_floor(call: &Call) -> Option<(Option<crate::host::ModelRef>, u64)> {
    match call {
        Call::Embed(texts, model) => Some((model.clone(), embed_calls(texts.len()))),
        Call::Op(o) if is_compaction(o) || is_safe_point(o) => Some((None, 1)),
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
                if self.resuming() {
                    self.abort = Some(self.cancelled_error(0));
                } else {
                    self.cancel_task(0);
                }
            }
            self.cancel.register(cx.waker());
            if self.abort.is_none()
                && let Some(msg) = self.tape.as_ref().and_then(|t| t.divergence())
            {
                self.abort = Some(self.fault(0, &msg));
            }
            if self.abort.is_some() && self.finish() {
                continue;
            }
            self.try_resume_switch();
            if self.abort.is_some() && self.finish() {
                continue;
            }
            if self.resuming()
                && self.resume_state_reads_pending()
                && let Some(key) = self.tape.as_ref().and_then(|tape| tape.first_unreached())
            {
                let message = format!("the resume prefix is missing startup state before {key}");
                self.abort = Some(self.diverged(0, &message, Loc::default()));
                continue;
            }
            let mut progressed = self.poll_waits(cx);
            progressed |= self.admit();
            let (ran, yielded) = self.run_ready(cx);
            progressed |= ran;
            if self.try_resume_switch() {
                continue;
            }
            if self.finish() {
                continue;
            }
            if yielded {
                self.yields += 1;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if !progressed {
                if self.resuming()
                    && self.resume_quiescent()
                    && let Some(key) = self.tape.as_ref().and_then(|tape| tape.first_unreached())
                {
                    if self.release_resume_sleeps() {
                        continue;
                    }
                    let message = format!("the resume prefix stalled before reaching {key}");
                    self.abort = Some(self.diverged(0, &message, Loc::default()));
                    continue;
                }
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

    fn resuming(&self) -> bool {
        self.tape.as_ref().is_some_and(|tape| tape.resuming())
    }

    fn park_for_resume(&mut self, id: TaskId, suspension: Suspend) {
        self.park_resume_wait(id, DeferredSuspension::Dispatch(suspension));
    }

    fn park_call_for_resume(&mut self, id: TaskId, request: EffectRequest) {
        self.park_resume_wait(id, DeferredSuspension::Call(request));
    }

    fn park_open_for_resume(
        &mut self,
        id: TaskId,
        request: EffectRequest,
        call: Call,
        reservations: Vec<(String, Reservation)>,
    ) {
        let cancels = &self.tasks[id];
        let cancel_scope = if cancels.cancelled {
            Some(0)
        } else {
            cancels.scope_cancel
        };
        self.park_resume_wait(
            id,
            DeferredSuspension::OpenCall {
                request,
                call,
                reservations,
                cancel_scope,
            },
        );
    }

    fn park_resume_wait(&mut self, id: TaskId, suspension: DeferredSuspension) {
        self.release_slot(id);
        self.tasks[id].resume_wait = Some(suspension);
        self.tasks[id].state = State::ResumeWait;
    }

    fn release_resume_parked(&mut self, id: TaskId) -> bool {
        if !matches!(self.tasks[id].state, State::ResumeWait)
            || matches!(
                self.tasks[id].resume_wait,
                Some(DeferredSuspension::OpenCall { .. })
            )
        {
            return false;
        }
        self.tasks[id].state = State::NeedSlot(None);
        self.queue.insert((0, self.tasks[id].order.clone()), id);
        true
    }

    fn park_resume_frontier(&mut self, id: TaskId) {
        self.release_slot(id);
        self.tasks[id].state = State::NeedSlot(None);
        self.queue.insert((3, self.tasks[id].order.clone()), id);
    }

    fn resume_frontier_has_slot(&self) -> bool {
        self.tasks.iter().skip(1).any(|task| task.slot.is_some())
    }

    /// Finish the ready branches in program order before settling interrupted calls.
    fn begin_resume_frontier_drain(&mut self) {
        for id in 0..self.tasks.len() {
            if matches!(self.tasks[id].state, State::Ready) {
                self.park_resume_frontier(id);
            }
        }
        let frontier = self.queue.split_off(&(3, Vec::new()));
        self.queue.extend(
            frontier
                .into_iter()
                .map(|((_, order), id)| ((0, order), id)),
        );
        self.draining_resume_frontier = true;
    }

    /// Switch once the tape and its witnessed continuations have settled.
    fn try_resume_switch(&mut self) -> bool {
        let Some(tape) = self.tape.clone().filter(|tape| tape.resuming()) else {
            return false;
        };
        if self.abort.is_some()
            || tape.divergence().is_some()
            || tape.first_unreached().is_some()
            || !self.resume_quiescent()
        {
            return false;
        }
        if !self.draining_resume_frontier {
            self.begin_resume_frontier_drain();
        }
        if self.resume_frontier_has_slot()
            || self
                .queue
                .iter()
                .take_while(|((class, _), _)| *class == 0)
                .any(|(_, &id)| id != 0)
        {
            return false;
        }
        // Keep recorded children runnable while consuming the prefix. If their
        // construct is still parked at the cut, defer its cancellation before
        // the tape switches so no unfinished child is released to live work.
        for id in 0..self.tasks.len() {
            let task = &mut self.tasks[id];
            let cancelled = task.resume_cancelled_fork.take();
            if let (Some(cancelled), Some(fork)) = (cancelled, task.fork.as_ref())
                && cancelled == fork.id
            {
                self.cancel_children(id);
            }
        }
        if let Err(message) = tape.switch_live() {
            self.abort = Some(self.diverged(0, &message, Loc::default()));
            return true;
        }

        if tape.resuming() || tape.replaying() {
            self.abort = Some(self.diverged(
                0,
                "the tape stayed in replay after switching",
                Loc::default(),
            ));
            return true;
        }

        self.draining_resume_frontier = false;
        // Once live, branches without prefix evidence have normal new-branch priority.
        let waiting = self.queue.split_off(&(2, Vec::new()));
        self.queue
            .extend(waiting.into_iter().map(|((_, order), id)| ((1, order), id)));
        self.apply_resume_decisions();
        if self.abort.is_some() {
            return true;
        }
        if let Err(message) = self.resolve_parked_resume_calls() {
            self.abort = Some(self.diverged(0, &message, Loc::default()));
            return true;
        }
        self.deliver_resume_answers();
        if self.abort.is_some() {
            return true;
        }
        self.activate_resume_caches();
        if self.abort.is_some() {
            return true;
        }
        for id in 0..self.tasks.len() {
            if matches!(self.tasks[id].state, State::Parked) {
                self.maybe_join(id);
            }
        }
        self.activate_resume_timers();
        for id in 0..self.tasks.len() {
            let inherited = self.tasks[id]
                .parent
                .and_then(|parent| self.deadline(parent));
            self.tasks[id].inherited = inherited;
        }
        for held in std::mem::take(&mut self.resume_outputs) {
            tape.output(&held.event);
            if let Err(error) = self.host.emit(&held.frame, held.event) {
                self.abort = Some(self.rt(held.task, error, Loc::default()));
                return true;
            }
        }
        for id in 0..self.tasks.len() {
            self.release_resume_parked(id);
        }
        true
    }

    /// Apply recovered results at the switch. Setting a machine's result does
    /// not run the machine; the task still waits to regain width.
    fn deliver_resume_answers(&mut self) {
        for id in 0..self.tasks.len() {
            match self.tasks[id].resume_wait.take() {
                Some(DeferredSuspension::Answer(request, result)) => {
                    self.finish_effect_answer(id, &request, result);
                    self.tasks[id].state = State::ResumeWait;
                }
                Some(wait @ DeferredSuspension::OpenCall { .. }) => {
                    self.tasks[id].resume_wait = Some(wait);
                    self.abort = Some(self.diverged(
                        id,
                        "an interrupted call was left unresolved at the switch",
                        Loc::default(),
                    ));
                    return;
                }
                wait => self.tasks[id].resume_wait = wait,
            }
        }
    }

    /// Admissions and ready slices have already been tried. Only an actual
    /// outstanding operation can wake the replay without releasing a parked sleep.
    fn resume_quiescent(&self) -> bool {
        !self.resume_inflight()
            && !self.tasks.iter().any(|task| {
                matches!(task.state, State::Pool(_) | State::Sleep(_))
                    || task.scopes.iter().any(|(_, _, timer)| timer.is_some())
            })
    }

    fn resume_inflight(&self) -> bool {
        !self.drains.is_empty()
            || !self.abandoned.is_empty()
            || self.tasks.iter().any(|task| {
                matches!(
                    task.state,
                    State::Effect(_) | State::Streaming | State::Waiting(_)
                )
            })
    }

    fn hold_resume_output(
        &mut self,
        id: TaskId,
        frame: &FrameCtx,
        event: RatioEvent,
    ) -> Result<(), HostError> {
        let tape = self.tape.as_ref().expect("resume has a tape");
        match tape.resume_output(&event) {
            Ok(true) => {}
            Ok(false) => self.resume_outputs.push(HeldOutput {
                task: id,
                task_count: self.tasks.len(),
                frame: frame.clone(),
                event,
            }),
            Err(message) => {
                self.abort = Some(self.diverged(id, &message, Loc::default()));
                return Err(HostError::Invalid { message });
            }
        }
        Ok(())
    }

    fn drop_cancelled_resume_outputs(&mut self, already_cancelled: &HashSet<TaskId>) {
        self.resume_outputs.retain(|held| {
            !self.tasks[held.task].cancelled || already_cancelled.contains(&held.task)
        });
    }

    fn drop_earlier_resume_outputs(&mut self, id: TaskId, previous: usize) {
        let tasks = &self.tasks;
        let mut index = 0;
        self.resume_outputs.retain(|held| {
            let prior = index < previous;
            index += 1;
            if !prior {
                return true;
            }
            let mut branch = id;
            while branch >= held.task_count {
                let Some(parent) = tasks[branch].parent else {
                    break;
                };
                branch = parent;
            }
            held.task != branch
        });
    }

    fn replaying(&self) -> bool {
        self.tape.as_ref().is_some_and(|t| t.replaying())
    }

    fn record(&self, ev: Event) {
        if let Some(t) = &self.tape
            && (t.resuming() || !t.replaying())
        {
            t.record(ev);
        }
    }

    // ---- waiting: effects, timers, pool jobs, admissions, the fence ----

    fn poll_waits(&mut self, cx: &mut Context<'_>) -> bool {
        let mut progressed = self.poll_abandoned(cx);
        progressed |= self.poll_drains(cx);
        for id in 0..self.tasks.len() {
            let progress = self.resume_progress(id);
            let held = self.resume_outputs.len();
            progressed |= self.poll_task(id, cx);
            if self.resume_progress(id) != progress {
                self.drop_earlier_resume_outputs(id, held);
            }
        }
        progressed
    }

    /// Polls the cancelled `drain` calls still running: one that answered, or that is past
    /// its declared bound (the fence releases, whatever the host does), ends.
    fn poll_drains(&mut self, cx: &mut Context<'_>) -> bool {
        let mut progressed = false;
        let mut i = 0;
        while let Some(d) = self.drains.get_mut(i) {
            if let Poll::Ready(a) = d.call.fut.as_mut().poll(cx) {
                let d = self.drains.swap_remove(i);
                self.drain_done(&d, a);
                progressed = true;
            } else if d
                .call
                .bound
                .as_mut()
                .is_some_and(|b| b.as_mut().poll(cx).is_ready())
            {
                let d = self.drains.swap_remove(i);
                self.drain_failed(&d);
                progressed = true;
            } else {
                i += 1;
            }
        }
        progressed
    }

    /// Polls what task `id` waits for. Returns whether it made progress.
    fn poll_task(&mut self, id: TaskId, cx: &mut Context<'_>) -> bool {
        let timers = self.poll_timers(id, cx);
        let state = std::mem::replace(&mut self.tasks[id].state, State::Ready);
        // `None`: the handler has left the task's state as it wants it.
        let (progressed, state) = match state {
            State::Streaming => {
                self.tasks[id].state = State::Streaming;
                (self.poll_stream(id, cx), None)
            }
            State::Effect(f) => self.poll_effect(id, f, cx),
            State::Pool(w) => {
                w.register(cx.waker());
                if w.is_ready() || self.cancel.is_cancelled() {
                    (true, Some(State::Ready))
                } else {
                    (false, Some(State::Pool(w)))
                }
            }
            State::Waiting(p) => self.poll_pending(id, p, cx),
            State::Fenced(node) if self.fence.holds(node) => (false, Some(State::Fenced(node))),
            State::Fenced(_) => (true, Some(State::Ready)),
            State::Sleep(t) => self.poll_sleep(id, t, cx),
            s => (false, Some(s)),
        };
        if let Some(state) = state {
            self.tasks[id].state = state;
        }
        timers | progressed
    }

    /// A host call in flight: answered, past the scheduler's bound on it, or still running.
    fn poll_effect(
        &mut self,
        id: TaskId,
        mut f: Box<InFlight>,
        cx: &mut Context<'_>,
    ) -> (bool, Option<State>) {
        match f.fut.as_mut().poll(cx) {
            Poll::Ready(a) => {
                self.effect_done(id, &f, a);
                (true, None)
            }
            Poll::Pending
                if f.bound
                    .as_mut()
                    .is_some_and(|b| b.as_mut().poll(cx).is_ready()) =>
            {
                self.expired(id, &f);
                (true, None)
            }
            Poll::Pending => (false, Some(State::Effect(f))),
        }
    }

    /// An effect not started yet: its input counted, its admission released, or the fence
    /// open.
    fn poll_pending(
        &mut self,
        id: TaskId,
        mut p: Box<Pending>,
        cx: &mut Context<'_>,
    ) -> (bool, Option<State>) {
        if let Some(count) = &mut p.count {
            return match count.as_mut().poll(cx) {
                Poll::Ready(Ok(n)) => {
                    let p = *p;
                    self.start_call(id, p.req, p.call, p.class, cx, Some(n.tokens));
                    (true, None)
                }
                Poll::Ready(Err(e)) => {
                    self.withdraw_resume_reissue(&p.req);
                    let e = self.rt(id, e, p.req.loc);
                    self.resume(id, Err(e));
                    (true, None)
                }
                Poll::Pending => (false, Some(State::Waiting(p))),
            };
        }
        let ready = match &p.epoch {
            Some((l, epoch)) => !l.register_waker(*epoch, cx.waker()),
            None => self.fence.total() == 0,
        };
        if !ready {
            return (false, Some(State::Waiting(p)));
        }
        let p = *p;
        self.start_call(id, p.req, p.call, p.class, cx, p.input);
        (true, None)
    }

    /// A task in `time.sleep` or a `retry`'s backoff.
    fn poll_sleep(
        &mut self,
        id: TaskId,
        mut t: HostFuture<()>,
        cx: &mut Context<'_>,
    ) -> (bool, Option<State>) {
        if !t.as_mut().poll(cx).is_ready() {
            return (false, Some(State::Sleep(t)));
        }
        self.tasks[id].state = State::Ready;
        if let Some(m) = &mut self.tasks[id].machine {
            m.sleep_done();
        }
        (true, None)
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
        let draining = self.draining_resume_frontier;
        if draining && self.resume_frontier_has_slot() {
            return false;
        }
        let mut progressed = false;
        let first_waiting_class = if draining { 1 } else { 2 };
        let keys: Vec<_> = self
            .queue
            .iter()
            .take_while(|((class, _), _)| *class < first_waiting_class)
            .filter(|(_, id)| !draining || **id != 0)
            .map(|(key, _)| key.clone())
            .collect();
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
            if draining {
                break;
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
            let resuming = self.resuming();
            if self.draining_resume_frontier && id == 0 {
                continue;
            }
            if resuming && !self.draining_resume_frontier && !self.resume_branch_pending(id) {
                self.park_resume_frontier(id);
                ran = true;
                continue;
            }

            ran = true;
            match self.tasks[id].resume_wait.take() {
                Some(DeferredSuspension::Call(request)) => {
                    self.restart_parked_call(id, request, cx);
                    continue;
                }
                Some(DeferredSuspension::Reissue(request)) => {
                    self.reissuing.insert(request.key().to_string());
                    self.restart_parked_call(id, request, cx);
                    continue;
                }
                Some(DeferredSuspension::Answer(request, result)) => {
                    self.finish_effect_answer(id, &request, result);
                    continue;
                }
                Some(DeferredSuspension::Dispatch(Suspend::FrameOpen(_))) if !resuming => {
                    if let Some(machine) = self.tasks[id].machine.as_mut() {
                        machine.set_resuming(false);
                        machine.resume_frame_open();
                    }
                }
                Some(DeferredSuspension::Dispatch(suspension)) => {
                    yielded |= self.dispatch(id, suspension, cx);
                    continue;
                }
                Some(wait @ DeferredSuspension::OpenCall { .. }) => {
                    self.park_resume_wait(id, wait);
                    self.abort = Some(self.diverged(
                        id,
                        "an interrupted call was queued before resolution",
                        Loc::default(),
                    ));
                    break;
                }
                None => {}
            }
            let Some(mut m) = self.tasks[id].machine.take() else {
                continue;
            };
            let progress = self.resume_progress(id);
            let held = self.resume_outputs.len();
            m.set_resuming(resuming);
            let s = m.run();
            self.tasks[id].machine = Some(m);
            self.sync_scopes(id);
            self.drain_notes(id);
            if self.refuse_in_callback(id, &s) {
                continue;
            }
            yielded |= self.dispatch(id, s, cx);
            if self.resume_progress(id) != progress {
                self.drop_earlier_resume_outputs(id, held);
            }
        }
        (ran, yielded)
    }

    fn resume_branch_pending(&self, id: TaskId) -> bool {
        let task = &self.tasks[id];
        // A fold step can finish without a line of its own and unlock the next delivery.
        let branch = if task.fold_step {
            task.parent.map_or(task, |parent| &self.tasks[parent])
        } else {
            task
        };
        self.tape
            .as_ref()
            .is_none_or(|tape| tape.resume_has_branch(&branch.label))
    }

    fn resume_progress(&self, id: TaskId) -> u64 {
        self.tape
            .as_ref()
            .filter(|tape| tape.resuming())
            .map_or(0, |tape| tape.resume_progress(&self.tasks[id].label))
    }

    /// An open stream's branch may only run its callbacks (which stream and log) and ask
    /// for the next item or the cancellation; anything else abandons the stream.
    /// A branch with an open stream runs its callbacks: they may run pure work (a
    /// checkpoint, a built-in on the pool, a construct whose branches are held to the
    /// same rule, a cache lookup or reading) and stream and log, and nothing else. A
    /// disallowed effect, the end or a frame's fence abandons the stream. Returns whether
    /// the suspension was an effect refused in a callback, which has been answered.
    fn refuse_in_callback(&mut self, id: TaskId, s: &Suspend) -> bool {
        let open = self.tasks[id].stream.is_some();
        if !open && !self.tasks[id].in_callback {
            return false;
        }
        let keep = match s {
            Suspend::Yield | Suspend::Wait(_) | Suspend::Branches(_) | Suspend::Control(_) => true,
            Suspend::Effect(req) => stream::allowed_while_open(&bridge::classify(req)),
            Suspend::Done(_) => !open,
            Suspend::Fence(_) | Suspend::FrameOpen(_) => false,
        };
        if keep {
            return false;
        }
        if open {
            self.abandon_stream(id);
        }
        // `on_text` may only stream and log, and `until` may make no effect.
        let Suspend::Effect(req) = s else {
            return false;
        };
        let mut e = self.fatal(&format!(
            "`{}` in a callback of `model.stream`, which may make no effect but `session.stream` and logging",
            req.builtin
        ));
        e.class = ErrClass::Catchable;
        self.resume(id, Err(e));
        true
    }

    /// Acts on why a task's machine stopped. Returns whether the task yielded.
    fn dispatch(&mut self, id: TaskId, s: Suspend, cx: &mut Context<'_>) -> bool {
        match s {
            Suspend::Yield => {
                if self.replay_due(id).is_some() {
                    self.deliver_replay(id);
                }
                if self.draining_resume_frontier {
                    self.park_for_resume(id, Suspend::Yield);
                }
                return true;
            }
            Suspend::Effect(req) => self.effect(id, req, cx),
            open @ Suspend::FrameOpen(_) => self.park_for_resume(id, open),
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
        false
    }

    /// Keeps the task's timeout scopes in step with its machine's: a new one gets its
    /// deadline and (live) its timer; a scope left is dropped.
    fn sync_scopes(&mut self, id: TaskId) {
        let Some(m) = &self.tasks[id].machine else {
            return;
        };
        let live = m.timeouts();
        let replaying = self.replaying();
        let resume_tape = self.tape.clone().filter(|tape| tape.resuming());
        let now = self.host.now();
        let t = &mut self.tasks[id];
        t.resume_new_scopes
            .retain(|id| live.iter().any(|scope| scope.id == *id));
        t.scopes
            .retain(|(s, _, _)| live.iter().any(|l| l.id == s.id));
        let mut entered = Vec::new();
        for s in live {
            if t.scopes.iter().any(|(x, _, _)| x.id == s.id) {
                continue;
            }
            let d = Duration::from_micros(u64::try_from(s.micros).unwrap_or(0));
            let recorded = resume_tape
                .as_ref()
                .and_then(|tape| tape.timer_entered(&t.label, s.id));
            let at = if let Some(start) = recorded {
                self.started
                    .checked_add(start.saturating_add(d).saturating_sub(self.elapsed_before))
                    .unwrap_or(self.started)
            } else {
                if resume_tape.is_some() {
                    t.resume_new_scopes.insert(s.id);
                }
                entered.push(s.id);
                now.checked_add(d).unwrap_or(now)
            };
            // Replay ignores deadlines: a timeout fires where the tape says.
            let timer = (!replaying).then(|| self.host.timer(at));
            t.scopes.push((s, at, timer));
        }
        // Recorded scopes already consumed their timer entry through timer_entered.
        if !entered.is_empty() && (!replaying || resume_tape.is_some()) {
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
        let elapsed = self
            .elapsed_before
            .saturating_add(now.saturating_duration_since(self.started));
        let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        self.tape_us = self.tape_us.max(us);
        self.tape_us
    }

    fn deadline(&self, id: TaskId) -> Option<Instant> {
        let t = &self.tasks[id];
        let own = t.scopes.iter().map(|(_, at, _)| *at).min();
        let wall = t.machine.as_ref().and_then(|m| {
            m.frame().scope.budget.wall.map(|us| {
                let remaining = Duration::from_micros(us).saturating_sub(self.elapsed_before);
                self.started.checked_add(remaining).unwrap_or(self.started)
            })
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
        let due = self.replay_due(id);
        if let Some(scope) = due {
            self.consume_resume_cancellation(id, scope);
            self.abandon_stream(id);
        }
        match due {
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

    /// Reconstructs a cancellation already reached on the prefix. A reparented
    /// call keeps its holds separately while the original task unwinds.
    fn recover_reached_resume_cancellation(&mut self, id: TaskId, scope: u32) {
        self.consume_resume_cancellation(id, scope);
        if scope == 0 {
            self.tasks[id].cancelled = true;
            self.cancel_children(id);
        } else {
            self.tasks[id].scopes.retain(|(s, _, _)| s.id != scope);
        }

        match self.detach_cancelled_resume_call(id, scope) {
            Ok(true) => {
                if let Some(machine) = self.tasks[id].machine.as_mut() {
                    machine.cancel_branch(scope);
                }
                self.release_resume_parked(id);
            }
            Ok(false) => {
                self.cancel_resume_suspension(id, scope);
            }
            Err(message) => {
                self.abort = Some(self.diverged(id, &message, Loc::default()));
            }
        }
    }

    fn consume_resume_cancellation(&self, id: TaskId, scope: u32) {
        if !self.resuming() {
            return;
        }
        let branch = self.tasks[id].label.to_string();
        let (effects, steps) = self.point(id);
        let event = if scope == 0 {
            Event::CancelPoint {
                branch,
                effects,
                steps,
            }
        } else {
            Event::TimeoutFired {
                branch,
                scope,
                effects,
                steps,
            }
        };
        self.record(event);
    }

    // ---- effects: see `call` ----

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
            // The compactor's calls are counted once, on the call's first reservation.
            let a = if i == 0 {
                with_compactor(&f.req.builtin, a, f.compactor.used())
            } else {
                a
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
            let held = if i == 0 {
                with_compactor(&f.req.builtin, r.held, f.compactor.used())
            } else {
                r.held
            };
            let a = self.charged(&sub_key(&key, i as u64), held);
            let _ = f.ledgers.complete(r, a);
            self.record(Event::Complete {
                key: sub_key(&key, i as u64),
                actual: a.into(),
            });
        }
    }

    /// What a completion under `key` charges: `live`, what the call reported (record, or no
    /// tape); in replay, what the tape recorded, whatever the replaying host reports (its
    /// replayed answers carry no usage). A plain replay diverges on a missing completion.
    /// During resume, recording the completion consumes the prefix line or buffers it
    /// if the cut fell before it.
    pub(super) fn charged(&self, key: &str, live: Amounts) -> Amounts {
        match self.tape.as_ref().filter(|t| t.replaying()) {
            Some(t) if t.resuming() => t.prefix_completed(key).unwrap_or(live),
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
        if refinement::is_operation(&f.req.builtin) {
            self.refinement_done(id, &f.req, a.result);
            return;
        }
        // While a tape is replayed, or a resume is in its prefix, the answer may be the tape's.
        let live = !self
            .tape
            .as_ref()
            .is_some_and(|t| t.replaying() || t.resuming());
        let result = match self.checked_answer(id, &f.req, a.result, live) {
            Ok(result) => result,
            Err(message) => {
                self.abort = Some(self.diverged(id, &message, loc));
                return;
            }
        };
        if f.input_bearing
            && let Some(t) = &self.tape
            && let Err(msg) = t.answered(&f.req, &result)
        {
            self.abort = Some(self.diverged(id, &msg, loc));
            return;
        }
        self.finish_effect_answer(id, &f.req, result);
    }

    fn finish_effect_answer(
        &mut self,
        id: TaskId,
        req: &EffectRequest,
        result: Result<Value, HostError>,
    ) {
        // A `meta.harness` answer was taped as the names and closure hash it was checked
        // against: the program gets the harness value.
        let result = match result {
            Ok(v) if &*req.builtin == "meta.harness" => {
                self.machine_of(id).prepared().harness_value(&v)
            }
            other => other,
        };
        // A plain `model.chat` was taped as the host's reply facts: the program gets the
        // `ModelReply` built from them.
        let result = match result {
            Ok(v) if &*req.builtin == "model.chat" => {
                let reply = bridge::value_response(&v);
                let model = v
                    .field("model")
                    .and_then(|m| m.as_text().map(str::to_owned))
                    .unwrap_or_default();
                crate::ratio_tools::note_repeats(
                    self.machine_of(id).shared(),
                    req,
                    &reply.tool_calls,
                );
                crate::model::chat_reply_value(self.machine_of(id).prepared(), &reply, &model)
            }
            // A typed tool answer (`HOST_API_VERSION` 5) was taped as the host gave it: the
            // program gets its `ToolResult`s, paired with the calls by id.
            Ok(v) if returns_tool_result(&req.builtin) => self.tool_answer(id, req, v),
            // A commitments answer was taped as the host gave it: the program gets its
            // `Commitment`s, those outside the frame's read keys dropped (R-HL/S8).
            Ok(v) if req.builtin.starts_with("commitments.") => crate::commitments::program_value(
                self.machine_of(id).prepared(),
                &req.frame.scope.commitments,
                &req.builtin,
                &v,
            ),
            other => other,
        };
        let r = result.map_err(|e| self.rt(id, e, req.loc));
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
        let due = self.replay_due(id);
        if let Some(scope) = due {
            self.consume_resume_cancellation(id, scope);
        }
        match due {
            Some(0) => self.tasks[id].cancelled = true,
            Some(scope) => {
                self.tasks[id].scopes.retain(|(s, _, _)| s.id != scope);
                self.tasks[id].scope_cancel = Some(scope);
            }
            None => {}
        }
        if self.resuming() && due.is_some() {
            self.tasks[id].resume_cancelled_fork = Some(Arc::clone(&fork_id));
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
        let tape = self.tape.clone().filter(|tape| tape.resuming());
        let branch_prefix = tape.as_ref().map(|_| {
            let machine = self.machine_of(p);
            let branch = machine.branch_path();
            if branch.is_empty() {
                format!("{}/", machine.frame().path)
            } else {
                format!("{}/{branch}/", machine.frame().path)
            }
        });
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
            let skipped_event = skipped.then(|| Event::Skipped {
                construct: f.id.to_string(),
                index: idx,
            });
            let (site, occ, node) = (f.info.site, f.info.occurrence, f.info.frame.node);
            if !skipped {
                f.live += 1;
            }
            if let Some(event) = skipped_event {
                self.record(event);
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
                f.set_child(idx, id);
            }
            if skipped {
                // In record it never started: it does not start in replay either.
                self.tasks[id].cancelled = true;
                let e = self.cancelled_error(p);
                self.tasks[id].state = State::Done(Outcome::Raised(e.clone()));
                if let Some(f) = &mut self.tasks[p].fork {
                    f.set_result(idx, Err(e));
                }
                continue;
            }
            let has_prefix =
                tape.as_ref()
                    .zip(branch_prefix.as_ref())
                    .is_none_or(|(tape, prefix)| {
                        tape.resume_has_branch(&format!("{prefix}c{site}#{occ}.b{idx}"))
                    });
            let class = if has_prefix { 1 } else { 2 };
            self.queue.insert((class, order), id);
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
        self.check_recorded_cancel(id);
        let Some(p) = self.tasks[id].parent else {
            self.tasks[id].state = State::Done(outcome);
            return;
        };
        let sequence = self.resume_completion_sequence(id);
        self.record_steps(id, steps);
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
        if self.defer_resume_completion(p, index, &r, was_cancelled, sequence) {
            return;
        }
        let Some(f) = &mut self.tasks[p].fork else {
            return;
        };
        let fold = matches!(f.info.kind, ForkKind::Fold { .. });
        let mut cancel_rest = f.settle(index, &r, was_cancelled, replaying);
        if fold {
            cancel_rest = self.fold_outcome(p, index, &r, was_cancelled);
        }
        if let Some(f) = &mut self.tasks[p].fork {
            f.set_result(index, r);
        }
        if cancel_rest {
            self.cancel_children(p);
        } else {
            self.queue_next(p);
            if fold {
                self.fold_next(p);
            }
        }
        self.maybe_join(p);
    }

    /// In replay, a branch recorded as cancelled must reach its cancellation point.
    fn check_recorded_cancel(&mut self, id: TaskId) {
        if self.replaying() && self.tasks[id].replay_cancel.is_some() && !self.tasks[id].cancelled {
            let msg = format!(
                "the branch `{}` ended before its recorded cancellation point",
                self.tasks[id].label
            );
            self.abort = Some(self.diverged(id, &msg, Loc::default()));
        }
    }

    /// Records the steps a branch took (checked against the tape in replay).
    fn record_steps(&mut self, id: TaskId, steps: u64) {
        let branch = self.tasks[id].label.to_string();
        if !self.replaying()
            || self.resuming()
                && self
                    .tape
                    .as_ref()
                    .is_some_and(|tape| tape.step_total(&branch).is_none())
        {
            self.record(Event::Steps { branch, steps });
            return;
        }
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying())
            && let Err(msg) = t.check_steps(&self.tasks[id].label, steps)
        {
            self.abort = Some(self.diverged(id, &msg, Loc::default()));
        }
    }

    fn cancel_children(&mut self, p: TaskId) {
        if self.defer_resume_cancellation(p) {
            return;
        }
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
        if self.has_resume_decisions(p) {
            return;
        }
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
            self.join_fold(p);
            return;
        }
        let Some(mut f) = self.tasks[p].fork.take() else {
            return;
        };
        let tape = self.tape.clone().filter(|t| t.replaying());
        let joined = match f.info.kind {
            ForkKind::All => self.join_all(&mut f, tape.as_deref()),
            ForkKind::Fold { .. } => Joined::Failed(self.fault(p, "a fold joined as a construct")),
            ForkKind::Settled => Joined::Settled(
                std::mem::take(&mut f.results)
                    .into_iter()
                    .map(|r| r.unwrap_or_else(|| Ok(Value::unit())))
                    .collect(),
            ),
            ForkKind::Race => self.join_race(p, &mut f, tape.as_deref()),
        };
        self.tasks[p].pending_steps = f.steps;
        self.requeue_resume(p, Resumption::Joined(joined));
    }

    /// Re-queues a parked task ahead of every branch waiting to start, to resume with `r`.
    fn requeue_resume(&mut self, p: TaskId, r: Resumption) {
        self.tasks[p].state = State::NeedSlot(Some(r));
        let order = self.tasks[p].order.clone();
        self.queue.insert((0, order), p);
    }

    /// A `par_fold` whose branches have all ended: answers it once its steps have settled.
    fn join_fold(&mut self, p: TaskId) {
        if !self.fold_settled(p) {
            return;
        }
        let (r, step_steps) = self.fold_result(p);
        let Some(f) = self.tasks[p].fork.take() else {
            return;
        };
        self.tasks[p].pending_steps = f.steps.saturating_add(step_steps);
        self.requeue_resume(p, Resumption::Fold(r));
    }

    /// The join of an `All` construct: its values, or the failure that ended it.
    fn join_all(&self, f: &mut ForkRun, tape: Option<&dyn Tape>) -> Joined {
        let fatal = f.failed.take();
        let failed = match (tape, fatal) {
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
                std::mem::take(&mut f.results)
                    .into_iter()
                    .map(|r| r.and_then(Result::ok).unwrap_or_default())
                    .collect(),
            ),
        }
    }

    /// The join of a `Race` construct: its winner, or the failure that ended it.
    fn join_race(&self, p: TaskId, f: &mut ForkRun, tape: Option<&dyn Tape>) -> Joined {
        let winner = match tape {
            Some(t) => t.winner(&f.id).and_then(|i| {
                f.results
                    .get(i as usize)
                    .and_then(|r| r.as_ref().and_then(|r| r.as_ref().ok().cloned()))
                    .map(|v| (i, v))
            }),
            None => f.winner.take(),
        };
        if let Some((_, e)) = f.failed.take() {
            return Joined::Failed(e);
        }
        let Some((i, v)) = winner else {
            // Every branch failed: the failure of the first in written order.
            let first = std::mem::take(&mut f.results)
                .into_iter()
                .flatten()
                .find_map(Result::err);
            return Joined::Failed(first.unwrap_or_else(|| self.cancelled_error(p)));
        };
        self.record(Event::RaceWon {
            construct: f.id.to_string(),
            index: i,
        });
        Joined::Won(v)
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
            self.cancel_unstarted(id);
            return;
        }
        let (effects, steps) = self.point(id);
        self.record(Event::CancelPoint {
            branch: self.tasks[id].label.to_string(),
            effects,
            steps,
        });
        let state = std::mem::replace(&mut self.tasks[id].state, State::Ready);
        self.cancel_in_state(id, state);
    }

    /// Cancels a branch queued and never started: it never runs.
    fn cancel_unstarted(&mut self, id: TaskId) {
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
    }

    /// Cancels a started task that was in `state` (taken from it; it is `Ready` meanwhile).
    fn cancel_in_state(&mut self, id: TaskId, state: State) {
        match state {
            State::Waiting(pending) => {
                self.withdraw_resume_reissue(&pending.req);
                if let Some(machine) = &mut self.tasks[id].machine {
                    machine.cancel_branch(0);
                }
            }
            State::Effect(f) => self.cancel_effect(id, f, 0),
            State::Streaming => {
                self.abandon_stream(id);
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(0);
                }
            }
            State::ResumeWait => {
                self.cancel_resume_suspension(id, 0);
                self.tasks[id].state = State::ResumeWait;
                self.release_resume_parked(id);
            }
            State::Parked => {
                self.tasks[id].state = State::Parked;
                self.cancel_children(id);
                self.maybe_join(id);
            }
            // A parked task whose construct is done: it is cancelled when it resumes.
            State::NeedSlot(j) => {
                self.cancel_resume_suspension(id, 0);
                self.tasks[id].state = State::NeedSlot(j);
            }
            State::Done(o) => self.tasks[id].state = State::Done(o),
            // A waiter's cancellation ends only its wait; it unwinds once it has a slot.
            State::CacheWait => {
                self.leave_wait(id);
                let e = self.cancelled_error(id);
                self.requeue_resume(id, Resumption::Cache(crate::control::CacheAnswer::Fail(e)));
            }
            State::Idle => self.tasks[id].state = State::Idle,
            State::Ready | State::Pool(_) | State::Fenced(_) | State::Sleep(_) => {
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(0);
                }
            }
        }
    }

    fn cancel_resume_suspension(&mut self, id: TaskId, scope: u32) -> bool {
        if let Some(DeferredSuspension::OpenCall { cancel_scope, .. }) =
            self.tasks[id].resume_wait.as_mut()
        {
            // A branch cancellation supersedes any narrower scope. Keep the call and its
            // reservations until the switch records its interrupted outcome.
            if cancel_scope.is_none() || scope == 0 {
                *cancel_scope = Some(scope);
            }
            return true;
        }
        let Some(wait) = self.tasks[id].resume_wait.take() else {
            return false;
        };
        if let DeferredSuspension::Reissue(request) = wait {
            // The preceding attempt was charged at the switch. This fresh attempt
            // never reached admission or issuance.
            self.record_reissue_withdrawal(request.key().to_string());
        }
        if let Some(machine) = self.tasks[id].machine.as_mut() {
            machine.set_resuming(false);
            machine.resume_frame_open();
            machine.cancel_branch(scope);
        }
        true
    }

    /// Closes a fresh reissue that never reached the launch handoff.
    fn withdraw_resume_reissue(&mut self, request: &EffectRequest) -> bool {
        let key = request.key().to_string();
        if !self.reissuing.remove(&key) {
            return false;
        }
        self.record_reissue_withdrawal(key);
        true
    }

    fn record_reissue_withdrawal(&self, key: String) {
        self.record(Event::Ended {
            key,
            outcome: "withdrawn".to_owned(),
            digest: None,
        });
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
            f.set_result(index, Err(e));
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
        if !self.drains.iter().any(|d| inside.contains(&d.owner)) {
            return;
        }
        let owner = self.owner(id, 0);
        let path = self.owner_path(owner);
        let keys: Vec<String> = self
            .drains
            .iter_mut()
            .filter(|d| inside.contains(&d.owner))
            .map(|d| {
                self.fence.release(d.owner);
                self.fence.hold(owner.1);
                d.owner = owner.1;
                d.call.req.key().to_string()
            })
            .collect();
        for key in keys {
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
    fn drain_done(&mut self, d: &Drain, a: Answer) {
        self.fence.release(d.owner);
        self.complete(&d.call, a.actual);
        let outcome = match &a.result {
            Err(HostError::Cancelled(o)) => *o,
            _ => CancelOutcome::Drained,
        };
        // A drained call's discarded answer is taped too. Private operation successes
        // require the same evidence here as when a branch will adopt the answer.
        let result = a.result.and_then(|receipt| {
            let _ = self.verify_refinement(&d.call.req, &receipt)?;
            Ok(receipt)
        });
        if outcome == CancelOutcome::Drained
            && let Some(t) = &self.tape
            && let Err(msg) = t.answered(&d.call.req, &result)
            && !t.replaying()
            && self.abort.is_none()
        {
            // An answer the recording cannot write fails the turn (a replay reports its own
            // divergence).
            self.abort = Some(self.fault(0, &msg));
        }
        let digest = match &result {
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
            State::Waiting(pending) => {
                self.withdraw_resume_reissue(&pending.req);
                if let Some(machine) = &mut self.tasks[id].machine {
                    machine.cancel_branch(scope.id);
                }
            }
            State::Effect(f) => self.cancel_effect(id, f, scope.id),
            State::Streaming => {
                self.abandon_stream(id);
                if let Some(m) = &mut self.tasks[id].machine {
                    m.cancel_branch(scope.id);
                }
            }
            State::ResumeWait => {
                self.cancel_resume_suspension(id, scope.id);
                self.tasks[id].state = State::ResumeWait;
                self.release_resume_parked(id);
            }
            State::Parked => {
                self.tasks[id].state = State::Parked;
                self.tasks[id].scope_cancel = Some(scope.id);
                self.cancel_children(id);
                self.maybe_join(id);
            }
            State::NeedSlot(j) => {
                self.tasks[id].state = State::NeedSlot(j);
                if !self.cancel_resume_suspension(id, scope.id) {
                    self.tasks[id].scope_cancel = Some(scope.id);
                }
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
            State::Ready | State::Pool(_) | State::Fenced(_) | State::Sleep(_) => {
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
        if self.resuming() {
            return false;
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
