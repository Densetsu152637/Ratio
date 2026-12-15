//! The evaluator: a tree walker over the prepared form with an explicit continuation stack.
//!
//! The walk keeps its own stack of continuation frames ([`K`]) on the heap instead of
//! recursing in Rust, so a program's nesting, recursion and callbacks never touch the Rust
//! stack, whoever polls the evaluation and on whatever stack. That also makes it a resumable
//! state machine: [`Machine::run`] returns at every 1,000-step checkpoint ([`Suspend::Yield`])
//! and at every effect ([`Suspend::Effect`]), and continues where it stopped. The async
//! driver ([`crate::Evaluation`]) yields to the runtime at the first and, from stage 11,
//! awaits the host at the second: effects plug in there without changing the walk.
//!
//! **Steps** (chapter 07) are charged before the work they pay for, and depend only on the
//! program and its data, never on representation state: one step for every IR expression,
//! statement and pattern node the walk enters, one for every loop iteration, a built-in's
//! cost-class charge `1 + ⌈w / 64⌉` (chapter 06, `data`), text building (`+` on text,
//! interpolation) `1 + ⌈m / 64⌉` for a result of `m` characters, a formatted interpolation
//! part `1 + ⌈(n + m) / 64⌉`, and comparisons and membership tests of containers or text
//! `⌈n / 64⌉` over the operands' weights. **Call depth** counts nested function and closure
//! calls (callbacks included). The **heap** is the live-value ledger of [`crate::heap`].
//! Exhausting any of them raises `Budget`, which no code inside the turn can catch.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Waker;

use ratio_ir::{ArgFrom, AssignOp, BinOp, Loc, UnOp};

use crate::builtins::{
    BUILTINS, Builtin, CallArgs, Class, Compiled, Imp, PureFn, ReCache, Resume, Task, TaskStep,
    output_size, pre_work,
};
use crate::error::{Class as ErrClass, Kind, RtError, raise, raise_with};
use crate::fork::{Fence, ForkInfo, ForkKind, Joined, TimeoutScope};
use crate::frame::stack::{FrameStack, Session};
use crate::frame::{FrameCtx, FrameKind, NodeId as LedgerNode, Request, SeesItem, Settings};
use crate::heap::{Charge, Heap};
use crate::host::{EffectKey, FrameOutcome, Host};
use crate::labels::Labels;
use crate::ops::{self, steps_for};
use crate::plist::{Cursor, List, Retired};
use crate::pmap::{Map, MapCursor};
use crate::pool::{JobHandle, PoolSession, Waiter};
use crate::prepare::{
    FuncKind, NodeId, PCallee, PCatch, PItemKind, PKind, PPart, PPat, PPrompt, PStep, PStmt, PatId,
    Prepared,
};
use crate::value::{Fault, Repr, Section, Value};

mod control;
mod fast;
mod inplace;

use control::{FoldState, Retry, StateOp};
pub(crate) use control::{Reading, record};
use fast::{FastEnd, FastState};

/// The interpreter's limits (chapter 07, "Resource limits").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Interpreter steps (default 5,000,000; at most 100,000,000).
    pub steps: u64,
    /// Live heap bytes (default 64 MiB; at most 512 MiB).
    pub heap: u64,
    /// Nested function and closure calls (default 512; at most 4,096).
    pub call_depth: u32,
}

impl Limits {
    /// The most steps any evaluation may be given.
    pub const MAX_STEPS: u64 = 100_000_000;
    /// The most heap bytes any evaluation may be given.
    pub const MAX_HEAP: u64 = 512 * 1024 * 1024;
    /// The deepest call nesting any evaluation may be given.
    pub const MAX_CALL_DEPTH: u32 = 4096;

    /// The limits clamped to the maxima.
    #[must_use]
    pub fn clamped(self) -> Limits {
        Limits {
            steps: self.steps.min(Limits::MAX_STEPS),
            heap: self.heap.min(Limits::MAX_HEAP),
            call_depth: self.call_depth.min(Limits::MAX_CALL_DEPTH),
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            steps: 5_000_000,
            heap: 64 * 1024 * 1024,
            call_depth: 512,
        }
    }
}

/// The steps between checkpoints, where the evaluation yields and checks cancellation.
pub const CHECKPOINT: u64 = 1_000;

/// A cancellation flag a host sets; the evaluation sees it at its next checkpoint, or at once
/// while it waits for a built-in on the pool (the waiting driver is woken).
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<CancelInner>);

#[derive(Debug, Default)]
struct CancelInner {
    flag: AtomicBool,
    wakers: Mutex<Vec<Waker>>,
}

impl CancelToken {
    /// A token that is not cancelled.
    #[must_use]
    pub fn new() -> CancelToken {
        CancelToken::default()
    }

    /// Cancels the token and wakes everything waiting on it.
    pub fn cancel(&self) {
        self.0.flag.store(true, Ordering::Relaxed);
        let wakers =
            std::mem::take(&mut *self.0.wakers.lock().unwrap_or_else(PoisonError::into_inner));
        for w in wakers {
            w.wake();
        }
    }

    /// Whether the token has been cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.flag.load(Ordering::Relaxed)
    }

    /// Wakes `waker` when the token is cancelled (at once if it is).
    pub fn register(&self, waker: &Waker) {
        if self.is_cancelled() {
            waker.wake_by_ref();
            return;
        }
        let mut wakers = self.0.wakers.lock().unwrap_or_else(PoisonError::into_inner);
        if !wakers.iter().any(|w| w.will_wake(waker)) {
            wakers.push(waker.clone());
        }
        drop(wakers);
        // A cancellation between the first check and the push took the list before the push.
        if self.is_cancelled() {
            waker.wake_by_ref();
        }
    }

    /// A future that resolves once the token is cancelled.
    #[must_use]
    pub fn cancelled(&self) -> Cancelled {
        Cancelled(self.clone())
    }
}

/// Resolves once its [`CancelToken`] is cancelled ([`CancelToken::cancelled`]).
#[derive(Debug)]
pub struct Cancelled(CancelToken);

impl std::future::Future for Cancelled {
    type Output = ();

    fn poll(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0.is_cancelled() {
            return std::task::Poll::Ready(());
        }
        self.0.register(cx.waker());
        if self.0.is_cancelled() {
            std::task::Poll::Ready(())
        } else {
            std::task::Poll::Pending
        }
    }
}

/// How an evaluation ended.
#[derive(Clone, Debug)]
pub enum Outcome {
    Returned(Value),
    Raised(RtError),
}

/// An effect the program asked for: a built-in with effects, its arguments in parameter order
/// (`None` for a default), and its site.
#[derive(Clone, Debug)]
pub struct EffectRequest {
    pub builtin: Arc<str>,
    pub args: Vec<Option<Value>>,
    /// The package's IR hash and the node index: the effect's site id.
    pub site: ([u8; 32], u32),
    pub loc: Loc,
    /// The frame the effect is made in: its path, its scope, its ledgers.
    pub frame: FrameCtx,
    /// The branch path within the frame (`c12#0.b2/c30#1.b0`; empty outside `par` and
    /// `race`).
    pub branch: String,
    /// How many times this site has run before in this frame and branch path.
    pub occurrence: u32,
    /// Whether the effect is made in a `defer` block (exempt from cancellation and from the
    /// drain fence).
    pub in_defer: bool,
    /// A model call's rendered request (stage 12): every model call a `model.*` or `think.*`
    /// built-in makes carries one.
    pub model: Option<Arc<crate::model::ModelSpec>>,
}

impl EffectRequest {
    /// The effect's key (chapter 01).
    #[must_use]
    pub fn key(&self) -> EffectKey {
        EffectKey {
            frame: std::sync::Arc::clone(&self.frame.path),
            branch: std::sync::Arc::from(self.branch.as_str()),
            site: self.site,
            occurrence: self.occurrence,
        }
    }
}

/// Why [`Machine::run`] returned.
#[derive(Debug)]
pub enum Suspend {
    /// A checkpoint: call `run` again to continue.
    Yield,
    /// An effect: answer it with [`Machine::resume_effect`], then call `run` again.
    Effect(EffectRequest),
    /// A built-in is running on the pool: call `run` again once the [`Waiter`] is ready (or
    /// the evaluation was cancelled, which stops the wait at once).
    Wait(Waiter),
    /// A concurrent construct: start its branches ([`Machine::spawn`]), then answer it with
    /// [`Machine::join`] and call `run` again.
    Branches(ForkInfo),
    /// A frame cannot close while it owns outstanding drains ([`Fence`]): call `run` again
    /// once the frame's drains have finished.
    Fence(LedgerNode),
    /// A built-in of stage 11b the scheduler answers (a cache lookup, a clock or budget
    /// reading, a wait); opaque to hosts, which run evaluations through
    /// [`crate::Evaluation`].
    Control(crate::control::ControlRequest),
    /// The evaluation ended.
    Done(Outcome),
}

/// What built-ins and operators see of the machine.
pub(crate) struct Cx<'a> {
    pub p: &'a Prepared,
    pub heap: &'a Heap,
    pub loc: Loc,
    pub type_args: &'a [u32],
    /// The evaluation's cancellation flag, for a long built-in to check as it works.
    pub cancel: &'a CancelToken,
    /// Steps for work a built-in did beyond what was debited before it ran (a rendering
    /// refused as too long, a regex iteration past its search charge): the machine debits them
    /// whether the built-in returns or raises.
    pub debit: u64,
    /// The compiled pattern of a `re` built-in (or why it was refused).
    pub regex: Option<Arc<Compiled>>,
    /// The steps left after the charge debited before running: a built-in that debits more
    /// as it works stops with `Budget { which: steps }` when it would pass them.
    pub steps_left: u64,
    /// Elementary operations counted (for the debug-build work counters).
    pub work: u64,
}

impl Cx<'_> {
    pub(crate) fn fault(&self, f: Fault, labels: Labels) -> RtError {
        fault(self.p, f, labels, self.loc)
    }
}

/// The error a value fault raises (for the other modules of the crate).
pub(crate) fn fault_pub(p: &Prepared, f: Fault, labels: Labels, loc: Loc) -> RtError {
    fault(p, f, labels, loc)
}

fn fault(p: &Prepared, f: Fault, labels: Labels, loc: Loc) -> RtError {
    match f {
        Fault::Heap => raise(
            p,
            Kind::Budget("heap"),
            "the heap limit was reached",
            Labels::NONE,
            loc,
        ),
        Fault::Depth => raise(
            p,
            Kind::Invalid,
            "values nested more than 256 deep",
            labels,
            loc,
        ),
        Fault::TooLarge(what) => raise(
            p,
            Kind::Invalid,
            &format!("{what} is over the limit"),
            labels,
            loc,
        ),
        Fault::Invalid(m) => raise(p, Kind::Invalid, &m, labels, loc),
    }
}

#[derive(Clone, Debug, Default)]
struct Slot {
    value: Value,
    /// The branch level the slot was bound at (for the branch restriction on `var`s).
    level: u32,
}

impl Default for Value {
    fn default() -> Self {
        Value::unit()
    }
}

#[derive(Debug)]
enum Signal {
    Raise(RtError),
    Break(Value),
    Continue,
    Return(Value),
}

#[derive(Debug)]
enum Exit {
    Value(Value),
    Signal(Signal),
}

#[derive(Debug)]
enum Iter {
    List(Cursor, Labels),
    Map(MapCursor, Labels),
    Range {
        next: i128,
        end: i128,
        labels: Labels,
    },
    Repeat(i64),
    Forever,
    /// A `while` or `while let`; for `while let`, the labels its tests have examined so far,
    /// which its value carries (chapter 03).
    While(Labels),
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Cond,
    Body,
}

/// The values a frame has gathered so far (a node's children, a section's values, an
/// assignment's indexes), charged to the heap a slot each as they arrive (from the machine's
/// [`Credit`]) and given back when the frame is done: a program's own nesting cannot hold
/// memory the ledger does not see.
#[derive(Debug)]
struct Held {
    vals: Vec<Value>,
}

impl Held {
    fn new() -> Held {
        Held { vals: Vec::new() }
    }

    fn push(&mut self, credit: &mut Credit, heap: &Heap, v: Value) -> Result<(), Fault> {
        credit.take(heap, crate::heap::cost::SLOT)?;
        self.vals.push(v);
        Ok(())
    }

    fn len(&self) -> usize {
        self.vals.len()
    }

    /// The values, their slots given back.
    fn into_vals(self, credit: &mut Credit) -> Vec<Value> {
        credit.give(slots_of(self.vals.len()));
        self.vals
    }

    /// Drops the values, giving their slots back.
    fn release(self, credit: &mut Credit) {
        credit.give(slots_of(self.vals.len()));
    }
}

/// The heap charge of `n` gathered values.
fn slots_of(n: usize) -> u64 {
    crate::heap::cost::SLOT.saturating_mul(n as u64)
}

/// The bytes a frame credit draws from the ledger at a time.
const CREDIT_CHUNK: u64 = 2048;

/// The most a frame credit holds beyond what is in use: how far the ledger's live
/// total may run ahead of the walk's.
pub(crate) const CREDIT_SLACK: u64 = 4096;

/// The heap the values frames gather are charged from: drawn from the ledger ahead of
/// use, [`CREDIT_CHUNK`] bytes at a time, so a gathered value costs no operation on the shared
/// ledger; given back whenever more than [`CREDIT_SLACK`] bytes lie unused, and down to what
/// is in use when the stack empties. Not at checkpoints: a pooled built-in runs across one,
/// and its heap peak must be the inline run's. The ledger's live total is therefore at least
/// the walk's and at most [`CREDIT_SLACK`] above it, and its peak (which includes the credit)
/// depends only on the program and its data. With the fast paths off
/// ([`Prepared::fast_paths`]) it draws and gives back exactly what is used, as each frame's
/// own charge did.
#[derive(Debug)]
pub(crate) struct Credit {
    charge: Charge,
    used: u64,
    chunk: u64,
    slack: u64,
}

impl Credit {
    fn new(fast: bool) -> Credit {
        Credit {
            charge: Charge::none(),
            used: 0,
            chunk: if fast { CREDIT_CHUNK } else { 0 },
            slack: if fast { CREDIT_SLACK } else { 0 },
        }
    }

    /// Charges `bytes`, drawing more from the ledger when what is drawn does not cover them.
    ///
    /// # Errors
    ///
    /// [`Fault::Heap`] when the ledger cannot give what is needed (a whole chunk is tried
    /// first, then just what is missing).
    fn take(&mut self, heap: &Heap, bytes: u64) -> Result<(), Fault> {
        let need = self.used.saturating_add(bytes);
        let drawn = self.charge.bytes();
        if need > drawn {
            let short = need - drawn;
            let more = short.max(self.chunk);
            if self.charge.grow(heap, more).is_err() {
                if more == short {
                    return Err(Fault::Heap);
                }
                self.charge.grow(heap, short).map_err(|_| Fault::Heap)?;
            }
        }
        self.used = need;
        Ok(())
    }

    /// Whether `bytes` more are covered by what is drawn, so taking them touches no ledger.
    fn covers(&self, bytes: u64) -> bool {
        self.used.saturating_add(bytes) <= self.charge.bytes()
    }

    /// Gives `bytes` back; the ledger gets back what lies unused beyond the slack.
    fn give(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
        if self.charge.bytes().saturating_sub(self.used) > self.slack {
            self.charge
                .shrink_to(self.used + self.slack.min(self.chunk));
        }
    }

    /// Gives the ledger back everything not in use.
    fn settle(&mut self) {
        self.charge.shrink_to(self.used);
    }

    /// Forgets what was in use (the stack was cleared) and gives everything back.
    fn reset(&mut self) {
        self.used = 0;
        self.settle();
    }
}

/// A continuation frame: what to do with the value the walk returns next.
#[derive(Debug)]
enum K {
    /// Gathering a node's children (see [`Machine::kid`]), then [`Machine::finish`].
    Collect {
        node: NodeId,
        next: u32,
        vals: Held,
    },
    Block {
        node: NodeId,
        next: u32,
        defers: Vec<NodeId>,
    },
    Let(PatId),
    Var(u32),
    Assign {
        block: NodeId,
        stmt: u32,
        next: u32,
        vals: Held,
    },
    Defers {
        pending: Vec<NodeId>,
        exit: Exit,
    },
    Discard,
    If(NodeId, Option<NodeId>),
    IfLet(NodeId),
    And(NodeId),
    Or(NodeId),
    Coalesce(NodeId),
    AddLabels(Labels),
    Opt(u32, NodeId),
    Match(NodeId),
    Guard {
        node: NodeId,
        value: Value,
        arm: u32,
        catch: bool,
        /// The labels the arms tried so far examined, and the guards evaluated (chapter 03).
        seen: Labels,
    },
    LoopInit(NodeId),
    Loop {
        node: NodeId,
        iter: Iter,
        phase: Phase,
    },
    CallRet,
    Entry {
        func: u32,
        next: u32,
        args: CallArgs,
    },
    Task {
        task: Box<dyn Task>,
        class: Class,
        n: u64,
        loc: Loc,
    },
    Try(NodeId),
    /// The bottom of a concurrent branch's stack: its value or error is the branch's outcome.
    BranchRoot,
    /// A concurrent construct waits for its branches ([`Machine::join`]).
    Join(Box<ForkState>),
    /// A timeout's duration is being evaluated.
    TimeoutDur(NodeId),
    /// A timeout scope: the scheduler fires it by cancelling it (`scope` is its id), which
    /// becomes `Timeout`, or the `else` block.
    TimeoutScope {
        node: NodeId,
        scope: TimeoutScope,
    },
    Const(u32),
    PromptRoot,
    PromptRun {
        list: u32,
        idx: u32,
    },
    Section {
        list: u32,
        idx: u32,
        vals: Held,
    },
    PromptIf(u32, u32),
    PromptForInit {
        list: u32,
        idx: u32,
    },
    PromptFor {
        pat: PatId,
        body: u32,
        iter: Iter,
    },
    Effect,
    /// A harness call between binding its parameters and opening its frame (evaluating its
    /// declared configuration, when it has one).
    Open(Box<Opening>),
    /// The boundary of an open frame: closing it on every exit.
    FrameClose,
    /// A `with` block's configuration is being evaluated.
    WithCfg(NodeId),
    /// A call's overrides are being evaluated (after its arguments).
    Override {
        node: NodeId,
        f: Option<Value>,
        args: CallArgs,
    },
    /// A cache lookup waits for the scheduler ([`Machine::cache_answer`]).
    CacheWait(Box<crate::control::Lookup>),
    /// A cache producer's function runs.
    Produce {
        lookup: Box<crate::control::Lookup>,
        registered: bool,
    },
    /// A `memo` function's argument is being hashed.
    MemoArg {
        memo: Value,
        arg: Value,
        loc: Loc,
    },
    /// A clock reading waits for the scheduler.
    Clock {
        kind: crate::control::ClockKind,
        arg: Option<Value>,
        loc: Loc,
    },
    /// `time.sleep` waits.
    Sleep,
    /// A budget reading waits for the scheduler.
    Reading {
        kind: crate::control::ReadingKind,
        loc: Loc,
    },
    /// A package's `state` initialiser is being evaluated, for `op`.
    StateInit {
        package: Arc<str>,
        op: Box<StateOp>,
        loc: Loc,
    },
    /// `state.update`'s function runs.
    StateUpdate {
        package: Arc<str>,
        ty: u32,
        loc: Loc,
    },
    /// A `retry`'s attempt runs.
    Retry(Box<Retry>),
    /// A `retry` waits before its next attempt.
    RetrySleep(Box<Retry>),
    /// A simple callback evaluated directly, stopped at a checkpoint.
    Fast(Box<FastState>),
}

/// The host frames open and close through (a newtype for `Debug`).
#[derive(Clone)]
struct HostRef(Arc<dyn Host>);

impl std::fmt::Debug for HostRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Host")
    }
}

/// A construct's branches, kept by the machine that waits for them.
#[derive(Debug)]
pub(crate) struct ForkState {
    info: ForkInfo,
    /// The construct's node (a `par`/`race` block, or the built-in's effect node).
    node: NodeId,
    branches: Branches,
    /// The labels of the list the branches came from (they shape the result).
    own: Labels,
    /// A `par_fold`'s step and initial accumulator.
    fold: Option<FoldState>,
}

#[derive(Debug)]
enum Branches {
    /// `par { … }` and `race { … }`: expressions.
    Nodes(Vec<NodeId>),
    /// `par([…])`, `race([…])`: functions called without arguments.
    Thunks(Vec<Value>),
    /// `par_map`, `par_map_settled`: a function called on each element.
    Map { f: Value, xs: Vec<Value> },
}

/// What opening a harness frame needs, kept from the call.
#[derive(Debug)]
struct Opening {
    func: u32,
    kind: FrameKind,
    loc: Loc,
    site: u32,
    overrides: Option<Value>,
}

#[derive(Debug)]
enum Mode {
    Eval(NodeId),
    Ret(Value),
    Unwind(Signal),
    Effect(EffectRequest),
    /// Waiting for a built-in on the pool.
    Wait(Box<Waiting>),
    /// A concurrent construct for the scheduler.
    Fork(ForkInfo),
    /// A stage 11b request for the scheduler.
    Control(crate::control::ControlReq),
    /// A simple callback evaluated directly continues ([`K::Fast`]).
    Fast,
    Done,
}

/// What a built-in call paid before running ([`Machine::pay_builtin`]).
#[derive(Debug)]
struct Paid {
    regex: Option<Arc<Compiled>>,
    /// The size its `linear` output part is measured from.
    n: u64,
    pre: u64,
    scratch: Charge,
}

/// A built-in running on the pool, and what its return still needs charged.
#[derive(Debug)]
struct Waiting {
    job: JobHandle<Ran>,
    builtin: Builtin,
    n: u64,
    pre: u64,
    loc: Loc,
}

/// What a pure built-in's body produced, inline or on the pool.
#[derive(Debug)]
pub(crate) struct Ran {
    result: Result<Value, RtError>,
    debit: u64,
    work: u64,
}

/// One pure built-in call, as the debug-build work counters record it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuiltinWork {
    pub name: &'static str,
    /// The steps the call was charged (before, during and after running).
    pub steps: u64,
    /// The elementary operations its body counted.
    pub work: u64,
    /// Whether it ran on the pool.
    pub offloaded: bool,
}

/// The output part of a `linear` charge: `⌈(n + m) / 64⌉ − ⌈n / 64⌉`.
fn output_part(n: u64, m: u64) -> u64 {
    n.saturating_add(m).div_ceil(64) - n.div_ceil(64)
}

/// Runs a pure built-in's body.
#[allow(
    clippy::too_many_arguments,
    reason = "everything the body's context holds"
)]
fn run_pure(
    f: PureFn,
    p: &Prepared,
    heap: &Heap,
    cancel: &CancelToken,
    loc: Loc,
    type_args: &[u32],
    regex: Option<Arc<Compiled>>,
    steps_left: u64,
    args: &[Option<Value>],
) -> Ran {
    let mut cx = Cx {
        p,
        heap,
        loc,
        type_args,
        cancel,
        debit: 0,
        regex,
        steps_left,
        work: 0,
    };
    // The thread-local counters of the structures and comparisons (`crate::work`) are read on
    // the thread that ran the body, inline or pooled, and added to the body's own count.
    crate::work::reset();
    let result = f(&mut cx, args);
    Ran {
        result,
        debit: cx.debit,
        work: cx.work.saturating_add(crate::work::total()),
    }
}

/// Whether a value is large enough to run a built-in over it on the pool.
fn large(v: &Value, t: crate::pool::Thresholds) -> bool {
    match &v.repr {
        Repr::Str(s) => s.as_str().len() as u64 >= t.text_bytes,
        Repr::List(l) => l.len() >= t.elements,
        Repr::Map(m) => m.len() >= t.elements,
        Repr::Json(_) => v.weight() >= t.elements,
        _ => false,
    }
}

/// The evaluator's state for one evaluation.
#[derive(Debug)]
pub struct Machine {
    p: Arc<Prepared>,
    ctl: Vec<K>,
    /// The locals of every call in progress, one stack for the machine (a branch has its own):
    /// the current call's slots are `slots[base..]`.
    slots: Vec<Slot>,
    /// The bases of the calls below the current one.
    bases: Vec<usize>,
    base: usize,
    mode: Mode,
    consts: Vec<Option<Value>>,
    prompts: Vec<Vec<Section>>,
    heap: Heap,
    limits: Limits,
    steps: u64,
    next_checkpoint: u64,
    depth: u32,
    level: u32,
    yield_due: bool,
    cancel: CancelToken,
    outcome: Option<Outcome>,
    /// The effect being awaited.
    pending: Option<EffectRequest>,
    /// The open frames (stage 10).
    frames: FrameStack,
    /// A call's overrides, for the harness it is about to enter.
    pending_override: Option<Value>,
    /// The site of the call being made (for frame paths).
    site_hint: u32,
    /// The call node being dispatched (stage 12's tasks start constructs at it).
    node_hint: NodeId,
    /// Harness calls between binding their arguments and opening their frames.
    opening: u32,
    /// Where large pure built-ins run, if anywhere but here.
    offload: Option<PoolSession>,
    /// The heap the frames' gathered values are charged from.
    credit: Credit,
    /// The fast paths taken (simple callbacks evaluated directly, map entries bound without a
    /// tuple), for tests that check they ran.
    fast_count: u64,
    /// What the last in-place update displaced, held until the assignment that
    /// replaces the old value, where the general walk drops it.
    retired: Retired,
    /// The in-place updates made, for tests that check they ran.
    in_place_count: u64,
    /// The value and label stacks of a simple callback evaluated directly, kept for
    /// their capacity.
    fast_stack: Vec<Value>,
    fast_labels: Vec<Labels>,
    /// The `re` call sites' compiled patterns.
    re_cache: ReCache,
    /// The effects made so far (a cancellation point is `(effects, steps)`).
    effects: u64,
    /// The host frames are opened and closed with (the scheduler's guarded host).
    host: Option<HostRef>,
    /// The outstanding drains, for the fence on frame closes.
    fence: Option<Arc<Fence>>,
    /// A frame close the fence holds back, reported by `run`.
    fenced: Option<LedgerNode>,
    /// Whether the scheduler's cancellation of this branch has been delivered.
    cancel_seen: bool,
    /// The next timeout scope id (from 1; 0 is no scope).
    next_scope: u32,
    /// In replay: the step count this branch stops at (its recorded total).
    step_cap: Option<u64>,
    /// The entry and its arguments, entered on the first `run`.
    start: Option<(u32, CallArgs)>,
    /// What the evaluation's machines share (package state, the session store, the seed).
    shared: Arc<crate::control::Shared>,
    /// What this machine tells the scheduler as it runs (cache producers, closed frames).
    notes: Vec<crate::control::Note>,
    /// The conversations made in this branch (or this call of `par_fold`'s step).
    convs: Vec<Value>,
    #[cfg(debug_assertions)]
    work_log: Vec<BuiltinWork>,
}

/// Why an evaluation could not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartError {
    /// The entry is not a function, prompt or harness.
    NotCallable,
    /// The arguments do not fit the entry's parameters.
    Arguments,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StartError::NotCallable => "the entry is not a function the core interpreter can run",
            StartError::Arguments => "the arguments do not fit the entry's parameters",
        })
    }
}

impl std::error::Error for StartError {}

impl Machine {
    /// An evaluation of `entry` with `args`.
    ///
    /// # Errors
    ///
    /// When `entry` is not a function or prompt, or takes more arguments than given and has no
    /// defaults for the rest.
    pub fn new(
        p: Arc<Prepared>,
        entry: crate::prepare::Entry,
        args: Vec<Value>,
        limits: Limits,
        cancel: CancelToken,
    ) -> Result<Machine, StartError> {
        Machine::with_session(p, entry, args, limits, cancel, &Session::default())
    }

    /// An evaluation of `entry` with `args` in a session the host describes: its scope (what
    /// every frame is attenuated from) and the root of its frame paths. A harness entry opens
    /// its own frame from the session's scope, with its declared configuration.
    ///
    /// # Errors
    ///
    /// As [`Machine::new`].
    pub fn with_session(
        p: Arc<Prepared>,
        entry: crate::prepare::Entry,
        args: Vec<Value>,
        limits: Limits,
        cancel: CancelToken,
        session: &Session,
    ) -> Result<Machine, StartError> {
        let limits = limits.clamped();
        let item = p
            .items
            .get(entry.0 as usize)
            .ok_or(StartError::NotCallable)?;
        let PItemKind::Func(func) = item.kind else {
            return Err(StartError::NotCallable);
        };
        let f = &p.funcs[func as usize];
        if args.len() > f.params.len() {
            return Err(StartError::Arguments);
        }
        let consts = vec![None; p.items.len()];
        let fast = p.fast_paths();
        let mut m = Machine {
            p,
            ctl: Vec::new(),
            slots: Vec::new(),
            bases: Vec::new(),
            base: 0,
            mode: Mode::Done,
            consts,
            prompts: Vec::new(),
            heap: Heap::with_limit(limits.heap),
            limits,
            steps: 0,
            next_checkpoint: CHECKPOINT,
            depth: 0,
            level: 0,
            yield_due: false,
            cancel,
            outcome: None,
            pending: None,
            frames: FrameStack::new(session, limits.steps),
            pending_override: None,
            site_hint: 0,
            node_hint: 0,
            opening: 0,
            offload: None,
            credit: Credit::new(fast),
            fast_count: 0,
            retired: Retired::default(),
            in_place_count: 0,
            fast_stack: Vec::new(),
            fast_labels: Vec::new(),
            re_cache: ReCache::default(),
            effects: 0,
            host: None,
            fence: None,
            fenced: None,
            cancel_seen: false,
            next_scope: 1,
            step_cap: None,
            start: None,
            shared: Arc::new(crate::control::Shared::default()),
            notes: Vec::new(),
            convs: Vec::new(),
            #[cfg(debug_assertions)]
            work_log: Vec::new(),
        };
        let mut given: Vec<Option<Value>> = args.into_iter().map(Some).collect();
        given.resize(m.p.funcs[func as usize].params.len(), None);
        // The entry is entered on the first `run`, once the host frames open through is set:
        // an entry harness's frame is opened through the host like any other.
        m.start = Some((func, given.into()));
        Ok(m)
    }

    /// The steps charged so far.
    #[must_use]
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// The run's heap ledger.
    #[must_use]
    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    /// How many times this machine took a fast path, for tests that compare the
    /// fast paths with the general walk.
    #[doc(hidden)]
    #[must_use]
    pub fn fast_count(&self) -> u64 {
        self.fast_count
    }

    /// How many `s = list.push(s, x)` and `s = map.set(s, k, v)` calls this machine made on
    /// the slot's own value, for tests that check the in-place updates ran.
    #[doc(hidden)]
    #[must_use]
    pub fn in_place_count(&self) -> u64 {
        self.in_place_count
    }

    /// Runs pure built-ins over large inputs on `session`'s pool (chapter 01): the same
    /// results, labels and charges, while [`Machine::run`] returns [`Suspend::Wait`].
    pub fn set_offload(&mut self, session: Option<PoolSession>) {
        self.offload = session;
    }

    /// The evaluation's cancellation token.
    #[must_use]
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// Every pure built-in call so far, with its charge and its counted work (debug builds).
    #[cfg(debug_assertions)]
    #[must_use]
    pub fn work_log(&self) -> &[BuiltinWork] {
        &self.work_log
    }

    /// The prepared program being run.
    #[must_use]
    pub fn prepared(&self) -> &Arc<Prepared> {
        &self.p
    }

    /// The frame the evaluation is in now.
    #[must_use]
    pub fn frame(&self) -> &FrameCtx {
        &self.frames.top().ctx
    }

    /// Answers the effect the last [`Suspend::Effect`] asked for.
    ///
    /// For `declassify`, the host answers only whether the user agreed (`true`): the
    /// interpreter itself removes the labels, from the argument alone, so no host can remove
    /// a label from anything else. Any other answer is refused (`Denied { by: user }` for
    /// `false`).
    pub fn resume_effect(&mut self, result: Result<Value, RtError>) {
        if let Some(K::Effect) = self.ctl.last() {
            self.ctl.pop();
            let pending = self.pending.take();
            let builtin = pending.as_ref().map(|r| Arc::clone(&r.builtin));
            let result = match (pending, result) {
                (Some(req), Ok(answer)) if &*req.builtin == "declassify" => {
                    self.declassify(&req, &answer)
                }
                // A frame without `secrets` cannot run an effect whose result is labelled.
                (Some(req), Ok(answer)) if self.refuses_secret(&answer) => Err(raise(
                    &self.p,
                    Kind::Denied("sees"),
                    &format!(
                        "`{}` returned a secret into a frame whose `sees` lacks `secrets`",
                        req.builtin
                    ),
                    Labels::NONE,
                    req.loc,
                )),
                // So does a catchable error whose message or data is labelled.
                (Some(req), Err(e))
                    if e.class == ErrClass::Catchable && self.refuses_secret(&e.value) =>
                {
                    Err(raise(
                        &self.p,
                        Kind::Denied("sees"),
                        &format!(
                            "`{}` failed with a secret in a frame whose `sees` lacks `secrets`",
                            req.builtin
                        ),
                        Labels::NONE,
                        req.loc,
                    ))
                }
                (_, r) => r,
            };
            if let (Ok(v), Some(b)) = (&result, &builtin) {
                self.note_conversation(b, v);
            }
            self.mode = match result {
                Ok(v) => Mode::Ret(v),
                Err(e) => Mode::Unwind(Signal::Raise(e)),
            };
        }
    }

    fn declassify(&self, req: &EffectRequest, answer: &Value) -> Result<Value, RtError> {
        match answer.as_bool() {
            Some(true) => {
                let x = req.args.first().cloned().flatten().unwrap_or_default();
                x.declassified(&self.heap)
                    .map_err(|f| fault(&self.p, f, Labels::NONE, req.loc))
            }
            Some(false) => Err(raise(
                &self.p,
                Kind::Denied("user"),
                "the user did not declassify the value",
                Labels::NONE,
                req.loc,
            )),
            None => Err(raise(
                &self.p,
                Kind::Invalid,
                "a host answered `declassify` with something other than a Bool",
                Labels::NONE,
                req.loc,
            )),
        }
    }

    /// Runs until the next checkpoint, effect, construct or the end.
    #[allow(
        clippy::too_many_lines,
        reason = "the machine's step loop: one arm per instruction"
    )]
    pub fn run(&mut self) -> Suspend {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        if let Some((func, given)) = self.start.take() {
            self.enter_as(p, func, given, &[], Loc::default(), FrameKind::Entry);
        }
        // Concurrent branches debit the same ledgers between this machine's slices.
        self.frames.refresh(self.steps);
        loop {
            if let Some(node) = self.fenced.take() {
                return Suspend::Fence(node);
            }
            if self.yield_due {
                self.yield_due = false;
                self.check_credit();
                if self.cancel.is_cancelled() && !matches!(self.mode, Mode::Done | Mode::Effect(_))
                {
                    let loc = Loc::default();
                    let e = raise(
                        &self.p,
                        Kind::Cancelled,
                        "the evaluation was cancelled",
                        Labels::NONE,
                        loc,
                    );
                    self.mode = Mode::Unwind(Signal::Raise(e));
                } else {
                    self.frames.flush(self.steps);
                    return Suspend::Yield;
                }
            }
            match std::mem::replace(&mut self.mode, Mode::Done) {
                Mode::Eval(n) => self.eval(p, n),
                Mode::Ret(v) => self.ret(p, v),
                Mode::Unwind(s) => self.unwind(p, s),
                Mode::Fast => self.fast_resume(p),
                Mode::Effect(req) => {
                    self.ctl.push(K::Effect);
                    self.pending = Some(req.clone());
                    return Suspend::Effect(req);
                }
                Mode::Fork(info) => {
                    // A machine waiting for its branches holds no unused credit.
                    self.credit.settle();
                    self.frames.flush(self.steps);
                    return Suspend::Branches(info);
                }
                Mode::Control(req) => {
                    self.frames.flush(self.steps);
                    return Suspend::Control(crate::control::ControlRequest(req));
                }
                Mode::Wait(w) => match w.job.try_take() {
                    Some(Ok(ran)) => {
                        let Waiting {
                            builtin,
                            n,
                            pre,
                            loc,
                            ..
                        } = *w;
                        self.finish_pure(builtin, n, pre, loc, ran, true);
                    }
                    Some(Err(_)) => {
                        self.invalid("a built-in failed on the pool", Labels::NONE, w.loc);
                    }
                    None if self.cancel.is_cancelled() => {
                        // Stop waiting at once. The job runs to its end and keeps its place
                        // in the session's cap, its steps and its heap until then.
                        let e = raise(
                            &self.p,
                            Kind::Cancelled,
                            "the evaluation was cancelled",
                            Labels::NONE,
                            w.loc,
                        );
                        self.mode = Mode::Unwind(Signal::Raise(e));
                    }
                    None => {
                        let waiter = w.job.waiter();
                        self.mode = Mode::Wait(w);
                        return Suspend::Wait(waiter);
                    }
                },
                Mode::Done => {
                    if let Some(o) = self.outcome.take() {
                        self.check_credit();
                        self.credit.settle();
                        self.frames.flush(self.steps);
                        return Suspend::Done(o);
                    }
                    // An effect is outstanding and was not answered.
                    if let Some(K::Effect) = self.ctl.last() {
                        let loc = Loc::default();
                        let e = raise(
                            &self.p,
                            Kind::Unsupported,
                            "an effect was not answered",
                            Labels::NONE,
                            loc,
                        );
                        self.resume_effect(Err(e));
                        continue;
                    }
                    let e = raise(
                        &self.p,
                        Kind::Invalid,
                        "the evaluation has ended",
                        Labels::NONE,
                        Loc::default(),
                    );
                    return Suspend::Done(Outcome::Raised(e));
                }
            }
        }
    }

    // ---- accounting ----

    /// Debug builds: the frame credit's use is what the frames on the stack hold, so no path
    /// keeps a charge for values it dropped.
    fn check_credit(&self) {
        if cfg!(debug_assertions) {
            let held: u64 = self
                .ctl
                .iter()
                .map(|k| match k {
                    K::Collect { vals, .. } | K::Assign { vals, .. } | K::Section { vals, .. } => {
                        slots_of(vals.len())
                    }
                    K::Fast(state) => crate::heap::cost::SLOT.saturating_mul(state.held),
                    _ => 0,
                })
                .sum();
            assert_eq!(
                self.credit.used, held,
                "the frame credit lost track of a frame"
            );
        }
    }

    /// Debits `n` steps, or raises `Budget { which: steps }` without debiting.
    fn charge(&mut self, n: u64, loc: Loc) -> Result<(), RtError> {
        let next = self.steps.saturating_add(n);
        if next > self.frames.step_limit || self.step_cap.is_some_and(|c| next > c) {
            let mut e = raise(
                &self.p,
                Kind::Budget("steps"),
                "the step limit was reached",
                Labels::NONE,
                loc,
            );
            e.scope = self.frames.step_scope;
            return Err(e);
        }
        self.steps = next;
        if self.steps >= self.next_checkpoint {
            self.yield_due = true;
            self.next_checkpoint = (self.steps / CHECKPOINT + 1) * CHECKPOINT;
        }
        Ok(())
    }

    fn fail(&mut self, e: RtError) {
        self.mode = Mode::Unwind(Signal::Raise(e));
    }

    fn invalid(&mut self, message: &str, labels: Labels, loc: Loc) {
        let e = raise(&self.p, Kind::Invalid, message, labels, loc);
        self.fail(e);
    }

    fn fault_at(&mut self, f: Fault, labels: Labels, loc: Loc) {
        let e = fault(&self.p, f, labels, loc);
        self.fail(e);
    }

    // ---- locals ----

    fn get(&self, slot: u32) -> Option<Value> {
        self.local(slot).map(|s| s.value.clone())
    }

    /// The current call's slot `slot`, if it has one.
    fn local(&self, slot: u32) -> Option<&Slot> {
        if self.bases.is_empty() {
            return None;
        }
        self.slots.get(self.base.checked_add(slot as usize)?)
    }

    fn set(&mut self, slot: u32, value: Value) {
        let level = self.level;
        if self.bases.is_empty() {
            return;
        }
        if let Some(s) = self
            .base
            .checked_add(slot as usize)
            .and_then(|i| self.slots.get_mut(i))
        {
            *s = Slot { value, level };
        }
    }

    /// Opens the locals of a call: `n` slots, each holding `()` bound at `level`.
    fn push_env(&mut self, n: u32, level: u32) {
        self.bases.push(self.base);
        self.base = self.slots.len();
        self.slots.resize(
            self.base + n as usize,
            Slot {
                value: Value::unit(),
                level,
            },
        );
    }

    /// Closes the current call's locals.
    fn pop_env(&mut self) {
        if let Some(below) = self.bases.pop() {
            self.slots.truncate(self.base);
            self.base = below;
        }
    }

    /// The current call's slots.
    fn env_slots(&self) -> &[Slot] {
        if self.bases.is_empty() {
            return &[];
        }
        self.slots.get(self.base..).unwrap_or(&[])
    }

    // ---- patterns ----

    /// Matches `v` against pattern `pat`, binding into the current frame. Charges one step
    /// per pattern node it tests.
    fn matches(&mut self, p: &Prepared, pat: PatId, v: &Value, loc: Loc) -> Result<bool, RtError> {
        let mut seen = Labels::NONE;
        self.test(p, pat, v, loc, &mut seen)
    }

    /// [`Machine::matches`], adding to `seen` the own labels of every value node the pattern
    /// examined (chapter 03, "What the guarantee covers"): each node matched against a
    /// pattern other than `_`, a binding or an alternation (whose alternatives examine it),
    /// as far as the match went. Nodes a failed pattern never reached add nothing.
    #[allow(
        clippy::too_many_lines,
        reason = "a match with one arm per pattern kind"
    )]
    fn test(
        &mut self,
        p: &Prepared,
        pat: PatId,
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        self.charge(1, loc)?;
        let own = v.labels;
        if !matches!(
            p.pats[pat as usize],
            PPat::Wild | PPat::Bind(..) | PPat::Or(_)
        ) {
            *seen |= own;
        }
        Ok(match &p.pats[pat as usize] {
            PPat::Wild => true,
            PPat::Bind(slot, sub) => {
                if let Some(sub) = sub
                    && !self.test(p, *sub, v, loc, seen)?
                {
                    return Ok(false);
                }
                self.set(*slot, v.clone());
                true
            }
            PPat::Lit(l) => ops::eq(v, l),
            PPat::Variant(e, i, fields) => match &v.repr {
                Repr::Variant(e2, i2, _) => (e, i) == (e2, i2) && fields.is_none(),
                Repr::VariantP(vd) => {
                    if (vd.enum_, vd.index) != (*e, *i) {
                        return Ok(false);
                    }
                    match fields {
                        Some(rp) => {
                            // The payload is examined as a record pattern would be.
                            let payload = vd.payload.clone().with_labels(own);
                            *seen |= payload.labels;
                            self.record_fields(p, &rp.fields, &payload, loc, seen)?
                        }
                        None => true,
                    }
                }
                _ => false,
            },
            PPat::Tuple(ps) => match &v.repr {
                Repr::Tuple(a) if a.items.len() == ps.len() => {
                    for (q, x) in ps.iter().zip(a.items.iter()) {
                        if !self.test(p, *q, &x.clone().with_labels(own), loc, seen)? {
                            return Ok(false);
                        }
                    }
                    true
                }
                _ => false,
            },
            PPat::List {
                before,
                rest,
                after,
            } => {
                let Repr::List(l) = &v.repr else {
                    return Ok(false);
                };
                let (b, a) = (before.len() as u64, after.len() as u64);
                let n = l.len();
                let fits = if rest.is_some() {
                    n >= b + a
                } else {
                    n == b + a
                };
                if !fits {
                    return Ok(false);
                }
                for (i, q) in before.iter().enumerate() {
                    let x = l
                        .get(i as u64)
                        .cloned()
                        .unwrap_or_default()
                        .with_labels(own);
                    if !self.test(p, *q, &x, loc, seen)? {
                        return Ok(false);
                    }
                }
                for (i, q) in after.iter().enumerate() {
                    let x = l
                        .get(n - a + i as u64)
                        .cloned()
                        .unwrap_or_default()
                        .with_labels(own);
                    if !self.test(p, *q, &x, loc, seen)? {
                        return Ok(false);
                    }
                }
                if let Some(Some(slot)) = rest {
                    let middle = l
                        .slice(&self.heap, b, n - a)
                        .map_err(|f| fault(p, f, own, loc))?;
                    self.set(*slot, Value::new_list(middle).with_labels(own));
                }
                true
            }
            PPat::Record(rp) => self.record_fields(p, &rp.fields, v, loc, seen)?,
            PPat::Or(ps) => {
                for q in ps {
                    if self.test(p, *q, v, loc, seen)? {
                        return Ok(true);
                    }
                }
                false
            }
        })
    }

    fn record_fields(
        &mut self,
        p: &Prepared,
        fields: &[(Arc<str>, PatId)],
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        if !matches!(v.repr, Repr::Record(_) | Repr::Quote(_)) {
            return Ok(false);
        }
        for (name, q) in fields {
            let x = v
                .field(name)
                .unwrap_or_else(|| Value::none().with_labels(v.labels));
            if !self.test(p, *q, &x, loc, seen)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // ---- calls ----

    /// Enters function `func` with its arguments (`None` for a default).
    fn enter(
        &mut self,
        p: &Prepared,
        func: u32,
        args: CallArgs,
        captured: &[(u32, Value)],
        loc: Loc,
    ) {
        self.enter_as(p, func, args, captured, loc, FrameKind::Harness);
    }

    /// Enters `func`; a harness opens a frame of `kind` once its parameters are bound.
    fn enter_as(
        &mut self,
        p: &Prepared,
        func: u32,
        args: CallArgs,
        captured: &[(u32, Value)],
        loc: Loc,
        kind: FrameKind,
    ) {
        let overrides = self.pending_override.take();
        let f = &p.funcs[func as usize];
        if self.depth >= self.limits.call_depth {
            let e = raise(
                p,
                Kind::Budget("call_depth"),
                "the call depth limit was reached",
                Labels::NONE,
                loc,
            );
            self.fail(e);
            return;
        }
        self.depth += 1;
        self.push_env(f.slots, self.level);
        for (s, v) in captured {
            if let Some(slot) = self.slots.get_mut(self.base + *s as usize) {
                slot.value = v.clone();
            }
        }
        self.ctl.push(K::CallRet);
        if f.kind == FuncKind::Harness {
            // From here until the frame opens, the defaults and the declared configuration
            // run: effect-free (the checker refuses effects there), and refused at run time
            // too (`opening`).
            self.opening = self.opening.saturating_add(1);
            self.ctl.push(K::Open(Box::new(Opening {
                func,
                kind,
                loc,
                site: self.site_hint,
                overrides,
            })));
        }
        self.bind_params(p, func, 0, args, loc);
    }

    /// Binds parameters from `next` on, evaluating defaults as needed, then runs the body.
    fn bind_params(
        &mut self,
        p: &Prepared,
        func: u32,
        mut next: u32,
        mut args: CallArgs,
        loc: Loc,
    ) {
        let f = &p.funcs[func as usize];
        while let Some((pat, default)) = f.params.get(next as usize) {
            if let Some(v) = args.get_mut(next as usize).and_then(Option::take) {
                match self.matches(p, *pat, &v, loc) {
                    Ok(true) => next += 1,
                    Ok(false) => {
                        return self.invalid(
                            "an argument does not match its parameter",
                            v.labels,
                            loc,
                        );
                    }
                    Err(e) => return self.fail(e),
                }
            } else {
                let Some(d) = default else {
                    return self.invalid("a call without a required argument", Labels::NONE, loc);
                };
                self.ctl.push(K::Entry { func, next, args });
                self.mode = Mode::Eval(*d);
                return;
            }
        }
        self.start_body(p, func);
    }

    /// Runs `func`'s body; a harness first evaluates its declared configuration (with the
    /// parameters bound) and opens its frame.
    fn start_body(&mut self, p: &Prepared, func: u32) {
        let f = &p.funcs[func as usize];
        if f.kind != FuncKind::Harness {
            self.mode = Mode::Eval(f.body);
            return;
        }
        if let Some(c) = f.config {
            // `K::Open` stays on the stack and receives the configuration.
            self.mode = Mode::Eval(c);
            return;
        }
        match self.ctl.pop() {
            Some(K::Open(o)) => {
                self.opening = self.opening.saturating_sub(1);
                self.open_harness(p, &o, None);
            }
            _ => self.invalid(
                "a harness call lost its frame",
                Labels::NONE,
                Loc::default(),
            ),
        }
    }

    /// Calls a function value with its arguments in parameter order.
    fn invoke(&mut self, p: &Prepared, f: &Value, args: CallArgs, type_args: &[u32], loc: Loc) {
        if !f.labels.is_empty() {
            self.ctl.push(K::AddLabels(f.labels));
        }
        match &f.repr {
            Repr::Item(i) => match self.p.items.get(*i as usize).map(|it| &it.kind) {
                Some(PItemKind::Func(func)) => {
                    let func = *func;
                    self.enter(p, func, args, &[], loc);
                }
                _ => self.invalid("this item is not a function", Labels::NONE, loc),
            },
            Repr::Closure(c) => {
                self.enter(p, c.func, args, &c.captured, loc);
            }
            Repr::Builtin(b) => self.call_builtin(p, *b, &args, type_args, loc),
            Repr::Memo(_) => self.call_memo(p, f, args, loc),
            Repr::Native(n) => {
                let n = Arc::clone(n);
                self.call_native(p, &n, args, loc);
            }
            _ => self.invalid("this value is not a function", f.labels, loc),
        }
    }

    fn call_builtin(
        &mut self,
        p: &Prepared,
        b: u16,
        args: &[Option<Value>],
        type_args: &[u32],
        loc: Loc,
    ) {
        // Overrides apply to harness calls only; none may wait for a later call.
        self.pending_override = None;
        let Some(builtin) = BUILTINS.get(b as usize).copied() else {
            return self.invalid("an unknown built-in", Labels::NONE, loc);
        };
        if let Some(paid) = self.pay_builtin(builtin, args, loc) {
            self.run_builtin(p, builtin, args, type_args, loc, paid);
        }
    }

    /// What a built-in call pays before it runs, in order: its pattern compiled (a `re`
    /// built-in's program size is part of the charge), the characters sizing reads, the part of
    /// the charge the arguments fix, and its working memory, held until it finishes. `None`
    /// when a charge failed (the machine is then raising).
    fn pay_builtin(&mut self, builtin: Builtin, args: &[Option<Value>], loc: Loc) -> Option<Paid> {
        let regex = if builtin.regex() {
            match self.compiled(args, loc) {
                Ok(r) => r,
                Err(e) => {
                    self.fail(e);
                    return None;
                }
            }
        } else {
            None
        };
        let scan = builtin.scan_chars(args).div_ceil(64);
        if scan > 0
            && let Err(e) = self.charge(scan, loc)
        {
            self.fail(e);
            return None;
        }
        let sizes = builtin.sizes(args, regex.as_deref());
        let pre = steps_for(pre_work(builtin.class, sizes));
        if let Err(e) = self.charge(pre, loc) {
            self.fail(e);
            return None;
        }
        let Ok(scratch) = self.heap.alloc(sizes.scratch) else {
            self.fault_at(Fault::Heap, Labels::NONE, loc);
            return None;
        };
        Some(Paid {
            regex,
            n: sizes.n,
            pre,
            scratch,
        })
    }

    /// Runs a built-in its call has paid for ([`Machine::pay_builtin`]).
    fn run_builtin(
        &mut self,
        p: &Prepared,
        builtin: Builtin,
        args: &[Option<Value>],
        type_args: &[u32],
        loc: Loc,
        paid: Paid,
    ) {
        let Paid {
            regex,
            n,
            pre,
            scratch,
        } = paid;
        match builtin.imp {
            Imp::Pure(f) => {
                // What the frame (and every enclosing scope) has left, not only the turn.
                let steps_left = self.frames.step_limit.saturating_sub(self.steps);
                if let Some(session) = self.offload_for(builtin, args, pre, steps_left) {
                    let p = Arc::clone(&self.p);
                    let heap = self.heap.clone();
                    let cancel = self.cancel.clone();
                    let args = args.to_vec();
                    let type_args = type_args.to_vec();
                    let job = session.submit(move || {
                        // The arguments and the working memory stay charged until the job
                        // ends, whether or not anyone still waits for it.
                        let _scratch = scratch;
                        if cancel.is_cancelled() {
                            // Cancelled while it was queued: it ends without running.
                            return Ran {
                                result: Err(raise(
                                    &p,
                                    Kind::Cancelled,
                                    "the evaluation was cancelled",
                                    Labels::NONE,
                                    loc,
                                )),
                                debit: 0,
                                work: 0,
                            };
                        }
                        run_pure(
                            f, &p, &heap, &cancel, loc, &type_args, regex, steps_left, &args,
                        )
                    });
                    self.mode = Mode::Wait(Box::new(Waiting {
                        job,
                        builtin,
                        n,
                        pre,
                        loc,
                    }));
                } else {
                    let ran = run_pure(
                        f,
                        p,
                        &self.heap,
                        &self.cancel,
                        loc,
                        type_args,
                        regex,
                        steps_left,
                        args,
                    );
                    drop(scratch);
                    self.finish_pure(builtin, n, pre, loc, ran, false);
                }
            }
            Imp::Task(mk) => {
                drop(scratch);
                let mut cx = Cx {
                    p,
                    heap: &self.heap,
                    loc,
                    type_args,
                    debit: 0,
                    cancel: &self.cancel,
                    regex: None,
                    steps_left: 0,
                    work: 0,
                };
                let made = mk(&mut cx, args);
                match made {
                    Ok(mut task) => {
                        task.bind(self.node_hint, self.site_hint);
                        self.ctl.push(K::Task {
                            task,
                            class: builtin.class,
                            n,
                            loc,
                        });
                        self.drive_task(p, Resume::Start);
                    }
                    Err(e) => self.fail(e),
                }
            }
        }
    }

    /// The session to run this call on, when there is a pool and the call is large: an
    /// argument past the thresholds, a charge before running of more than
    /// [`crate::pool::OFFLOAD_STEPS`] (a heavy pattern over a short text), or a built-in that
    /// debits as it goes (an iteration over matches) when the steps left could pay for more.
    fn offload_for(
        &self,
        builtin: Builtin,
        args: &[Option<Value>],
        pre: u64,
        steps_left: u64,
    ) -> Option<PoolSession> {
        let session = self.offload.as_ref()?;
        if !builtin.offloadable() {
            return None;
        }
        let t = session.thresholds();
        let heavy = pre > t.steps || (builtin.debits_as_it_goes() && steps_left > t.steps);
        (heavy || args.iter().flatten().any(|v| large(v, t))).then(|| session.clone())
    }

    /// The compiled pattern of a `re` call (its first argument), from the call site's cache.
    fn compiled(
        &mut self,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Result<Option<Arc<Compiled>>, RtError> {
        let Some(pattern) = args
            .first()
            .and_then(Option::as_ref)
            .and_then(Value::as_text)
        else {
            return Ok(None);
        };
        self.re_cache
            .get(loc, pattern, &self.heap)
            .map(Some)
            .map_err(|_| fault(&self.p, Fault::Heap, Labels::NONE, loc))
    }

    /// Charges what a pure built-in's return still costs (the steps it debited as it worked,
    /// a `linear` built-in's output part) and returns or raises its result.
    fn finish_pure(
        &mut self,
        builtin: Builtin,
        n: u64,
        pre: u64,
        loc: Loc,
        ran: Ran,
        pooled: bool,
    ) {
        let Ran {
            result,
            debit,
            work,
        } = ran;
        let mut charged = pre;
        if debit > 0 {
            if let Err(budget) = self.charge(debit, loc) {
                return self.fail(budget);
            }
            charged += debit;
        }
        match result {
            Ok(v) => {
                if builtin.class == Class::Linear {
                    let extra = output_part(n, output_size(&v));
                    if let Err(e) = self.charge(extra, loc) {
                        return self.fail(e);
                    }
                    charged += extra;
                }
                self.log_work(builtin.name, charged, work, pooled);
                self.mode = Mode::Ret(v);
            }
            Err(mut e) => {
                self.log_work(builtin.name, charged, work, pooled);
                // A built-in that ran out of the steps left (it debits as it goes) ran out of
                // the binding scope's: its caller may catch it as it would the machine's own.
                if e.class == ErrClass::Budget
                    && e.scope == 0
                    && e.budget(&self.p).as_deref() == Some("steps")
                {
                    e.scope = self.frames.step_scope;
                }
                self.fail(e);
            }
        }
    }

    #[cfg(debug_assertions)]
    fn log_work(&mut self, name: &'static str, steps: u64, work: u64, offloaded: bool) {
        self.work_log.push(BuiltinWork {
            name,
            steps,
            work,
            offloaded,
        });
    }

    #[cfg(not(debug_assertions))]
    fn log_work(&mut self, _: &'static str, _: u64, _: u64, _: bool) {}

    /// The output part of a `linear` charge.
    fn charge_output(&mut self, n: u64, m: u64, loc: Loc) -> Result<(), RtError> {
        self.charge(output_part(n, m), loc)
    }

    /// Resumes the task on top of the stack.
    #[allow(
        clippy::too_many_lines,
        reason = "the task-resume state machine: one arm per task state"
    )]
    fn drive_task(&mut self, p: &Prepared, input: Resume) {
        let Some(K::Task {
            mut task,
            class,
            n,
            loc,
        }) = self.ctl.pop()
        else {
            return self.invalid("no task to resume", Labels::NONE, Loc::default());
        };
        let mut input = input;
        loop {
            let mut cx = Cx {
                p,
                heap: &self.heap,
                loc,
                type_args: &[],
                debit: 0,
                cancel: &self.cancel,
                regex: None,
                steps_left: 0,
                work: 0,
            };
            let step = task.resume(&mut cx, input);
            let debit = cx.debit;
            let (f, args) = match step {
                Ok(TaskStep::Call(f, args)) => (f, CallArgs::from(args)),
                Ok(TaskStep::Invoke(f, args)) => (f, args),
                Ok(TaskStep::Charge(steps)) => {
                    if let Err(e) = self.charge(steps, loc) {
                        return self.fail(e);
                    }
                    input = Resume::Charged;
                    continue;
                }
                Ok(TaskStep::Model(e)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    let req = self.effect_request(e.builtin, e.args, e.site, loc, Some(e.spec));
                    self.mode = Mode::Effect(req);
                    return;
                }
                Ok(TaskStep::Host(h)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    let req = self.effect_request(h.builtin, h.args, h.site, loc, None);
                    self.mode = Mode::Effect(req);
                    return;
                }
                Ok(TaskStep::Fit(f)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    self.frames.flush(self.steps);
                    let at = self.at_site(f.site, loc);
                    self.mode = Mode::Control(crate::control::ControlReq::Fit { at, rec: f.rec });
                    return;
                }
                Ok(TaskStep::Select(f)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    self.frames.flush(self.steps);
                    let at = self.at_site(f.site, loc);
                    self.mode = Mode::Control(crate::control::ControlReq::Select {
                        at,
                        rec: f.rec,
                        labelled: f.labelled,
                    });
                    return;
                }
                Ok(TaskStep::Fork(f)) => {
                    self.ctl.push(K::Task {
                        task,
                        class,
                        n,
                        loc,
                    });
                    let f = *f;
                    self.fork(
                        f.node,
                        f.kind,
                        Branches::Thunks(f.thunks),
                        f.limit,
                        f.own,
                        loc,
                    );
                    if let Some((step, init)) = f.fold
                        && let Some(K::Join(fs)) = self.ctl.last_mut()
                    {
                        fs.fold = Some(control::FoldState { step, init });
                    }
                    return;
                }
                Ok(TaskStep::Done(v)) => {
                    if class == Class::Linear
                        && let Err(e) = self.charge_output(n, output_size(&v), loc)
                    {
                        return self.fail(e);
                    }
                    self.mode = Mode::Ret(v);
                    return;
                }
                // A task that fails pays for the work it did, as a pure built-in does through
                // `debit`: no task gets unpaid work by failing.
                Err(e) => {
                    if debit > 0
                        && let Err(budget) = self.charge(debit, loc)
                    {
                        return self.fail(budget);
                    }
                    return self.fail(e);
                }
            };
            // The callback. A simple one is evaluated directly: its value resumes the
            // task at once, unless a checkpoint is due first.
            let end = if let Some(func) = self.fast_target(p, &f, &args) {
                self.fast_call(p, func, &f, args, loc)
            } else {
                self.ctl.push(K::Task {
                    task,
                    class,
                    n,
                    loc,
                });
                return self.invoke(p, &f, args, &[], loc);
            };
            if let FastEnd::Value(v) = end {
                input = Resume::Value(v);
                continue;
            }
            self.ctl.push(K::Task {
                task,
                class,
                n,
                loc,
            });
            match end {
                FastEnd::Raised(e) => self.fail(e),
                FastEnd::YieldAfter(v) => self.mode = Mode::Ret(v),
                FastEnd::Suspended(state) => {
                    self.ctl.push(K::Fast(state));
                    self.mode = Mode::Fast;
                }
                FastEnd::Value(_) => {}
            }
            return;
        }
    }

    // ---- evaluation ----

    /// Child `i` of a node gathered by [`K::Collect`], if it has one.
    fn kid(&self, node: NodeId, i: u32) -> Option<NodeId> {
        let i = i as usize;
        match &self.p.node(node).kind {
            PKind::Concat(xs) | PKind::Tuple(xs) | PKind::Par(xs) => xs.get(i).copied(),
            PKind::Show(x, _)
            | PKind::Field(x, _)
            | PKind::Is(x, _, _)
            | PKind::Unary(_, x)
            | PKind::ToolSet(x)
            | PKind::Raise(x) => (i == 0).then_some(*x),
            PKind::Return(x) | PKind::Break(x) => x.filter(|_| i == 0),
            PKind::List(items) => items.get(i).map(|(_, x)| *x),
            PKind::Record { parts, .. } => parts.get(i).map(|part| match part {
                PPart::Field(_, x) | PPart::Spread(x) => *x,
            }),
            PKind::Map(entries) => entries.get(i).map(|(_, x)| *x),
            PKind::Variant { payload, .. } => payload.filter(|_| i == 0),
            PKind::Binary(_, a, b) | PKind::Index(a, b) => match i {
                0 => Some(*a),
                1 => Some(*b),
                _ => None,
            },
            PKind::Call { callee, args, .. } => match callee {
                PCallee::Value(f) => {
                    if i == 0 {
                        Some(*f)
                    } else {
                        args.get(i - 1).copied()
                    }
                }
                _ => args.get(i).copied(),
            },
            PKind::Effect { args, .. } => args.get(i).copied(),
            _ => None,
        }
    }

    #[allow(clippy::too_many_lines, reason = "one arm per kind of node")]
    fn eval(&mut self, p: &Prepared, node: NodeId) {
        let n = p.node(node);
        let loc = n.loc;
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        match &n.kind {
            PKind::Const(v) | PKind::ToolName(v) => self.mode = Mode::Ret(v.clone()),
            PKind::Local(s) => match self.read_local(*s, loc) {
                Ok(v) => self.mode = Mode::Ret(v),
                Err(e) => self.fail(e),
            },
            PKind::Item(i) => match &p.items[*i as usize].kind {
                PItemKind::Func(_) => self.mode = Mode::Ret(Value::item(*i)),
                PItemKind::Const { node: c, slots } => {
                    if let Some(v) = &self.consts[*i as usize] {
                        self.mode = Mode::Ret(v.clone());
                    } else {
                        self.push_env(*slots, 0);
                        self.ctl.push(K::Const(*i));
                        self.mode = Mode::Eval(*c);
                    }
                }
                PItemKind::State { .. } => {
                    let e = raise(
                        p,
                        Kind::Unsupported,
                        "package state needs the host (stage 11)",
                        Labels::NONE,
                        loc,
                    );
                    self.fail(e);
                }
            },
            PKind::Builtin(b) => self.mode = Mode::Ret(Value::builtin(*b)),
            PKind::Unsupported(what) => {
                let e = raise(p, Kind::Unsupported, what, Labels::NONE, loc);
                self.fail(e);
            }
            PKind::Invalid(what) => {
                let e = raise(p, Kind::Invalid, what, Labels::NONE, loc);
                self.fail(e);
            }
            PKind::Closure(func) => {
                let f = &p.funcs[*func as usize];
                let mut captured = Vec::with_capacity(f.captures.len());
                for (outer, own) in &f.captures {
                    let v = self.get(*outer).unwrap_or_default();
                    // Capturing reads the local: a frame without `secrets` may not.
                    if self.refuses_secret(&v) {
                        let e = self.sees_refusal("a secret local was captured");
                        return self.fail(e);
                    }
                    captured.push((*own, v));
                }
                match Value::new_closure(&self.heap, *func, captured) {
                    Ok(v) => self.mode = Mode::Ret(v),
                    Err(f) => self.fault_at(f, Labels::NONE, loc),
                }
            }
            PKind::Block(stmts) => {
                if stmts.is_empty() {
                    self.mode = Mode::Ret(Value::unit());
                } else {
                    self.ctl.push(K::Block {
                        node,
                        next: 0,
                        defers: Vec::new(),
                    });
                    self.block_next(p, Value::unit());
                }
            }
            PKind::If(c, t, e) => {
                self.ctl.push(K::If(*t, *e));
                self.mode = Mode::Eval(*c);
            }
            PKind::IfLet { value, .. } => {
                self.ctl.push(K::IfLet(node));
                self.mode = Mode::Eval(*value);
            }
            PKind::And(a, b) => {
                self.ctl.push(K::And(*b));
                self.mode = Mode::Eval(*a);
            }
            PKind::Or(a, b) => {
                self.ctl.push(K::Or(*b));
                self.mode = Mode::Eval(*a);
            }
            PKind::Coalesce(a, b) => {
                self.ctl.push(K::Coalesce(*b));
                self.mode = Mode::Eval(*a);
            }
            PKind::OptChain(o, slot, then) => {
                self.ctl.push(K::Opt(*slot, *then));
                self.mode = Mode::Eval(*o);
            }
            PKind::Match(s, _) => {
                self.ctl.push(K::Match(node));
                self.mode = Mode::Eval(*s);
            }
            PKind::For(_, x, _) | PKind::Repeat(x, _) => {
                self.ctl.push(K::LoopInit(node));
                self.mode = Mode::Eval(*x);
            }
            PKind::While(..) | PKind::WhileLet { .. } => {
                self.ctl.push(K::Loop {
                    node,
                    iter: Iter::While(Labels::NONE),
                    phase: Phase::Cond,
                });
                self.loop_next(p, loc);
            }
            PKind::Loop(_) => {
                self.ctl.push(K::Loop {
                    node,
                    iter: Iter::Forever,
                    phase: Phase::Body,
                });
                self.loop_next(p, loc);
            }
            PKind::Continue => self.mode = Mode::Unwind(Signal::Continue),
            PKind::Break(None) => self.mode = Mode::Unwind(Signal::Break(Value::unit())),
            PKind::Return(None) => self.mode = Mode::Unwind(Signal::Return(Value::unit())),
            PKind::Try(body, _) => {
                self.ctl.push(K::Try(node));
                self.mode = Mode::Eval(*body);
            }
            PKind::Prompt(list) => {
                self.prompts.push(Vec::new());
                self.ctl.push(K::PromptRoot);
                self.ctl.push(K::PromptRun {
                    list: *list,
                    idx: 0,
                });
                self.mode = Mode::Ret(Value::unit());
            }
            PKind::Race(xs) => {
                if xs.is_empty() {
                    return self.invalid("an empty race", Labels::NONE, loc);
                }
                self.fork(
                    node,
                    ForkKind::Race,
                    Branches::Nodes(xs.to_vec()),
                    None,
                    Labels::NONE,
                    loc,
                );
            }
            PKind::Par(xs) => {
                if xs.is_empty() {
                    return self.finish(p, node, Vec::new());
                }
                self.fork(
                    node,
                    ForkKind::All,
                    Branches::Nodes(xs.to_vec()),
                    None,
                    Labels::NONE,
                    loc,
                );
            }
            PKind::Timeout(d, _, _) => {
                self.ctl.push(K::TimeoutDur(node));
                self.mode = Mode::Eval(*d);
            }
            PKind::With(config, _) => {
                self.ctl.push(K::WithCfg(node));
                self.mode = Mode::Eval(*config);
            }
            PKind::Override(call) => self.mode = Mode::Eval(*call),
            _ => match self.kid(node, 0) {
                Some(first) => {
                    self.ctl.push(K::Collect {
                        node,
                        next: 1,
                        vals: Held::new(),
                    });
                    self.mode = Mode::Eval(first);
                }
                None => self.finish(p, node, Vec::new()),
            },
        }
    }

    /// Runs the next statement of the block on top of the stack (after `last`, the previous
    /// statement's value).
    fn block_next(&mut self, p: &Prepared, last: Value) {
        let node = match self.ctl.last() {
            Some(K::Block { node, .. }) => *node,
            _ => return self.invalid("no block to continue", Labels::NONE, Loc::default()),
        };
        let pn = p.node(node);
        let PKind::Block(stmts) = &pn.kind else {
            return self.invalid("a block frame on something else", Labels::NONE, pn.loc);
        };
        loop {
            let i = match self.ctl.last_mut() {
                Some(K::Block { next, .. }) => {
                    let i = *next as usize;
                    *next += 1;
                    i
                }
                _ => return,
            };
            let Some(stmt) = stmts.get(i) else {
                // The block's value: its last statement's, when that is an expression.
                let value = match stmts.last() {
                    Some(PStmt::Expr(_)) => last,
                    _ => Value::unit(),
                };
                let Some(K::Block { defers, .. }) = self.ctl.pop() else {
                    return;
                };
                return self.exit_scope(defers, Exit::Value(value));
            };
            if let Err(e) = self.charge(1, pn.loc) {
                return self.fail(e);
            }
            match stmt {
                PStmt::Defer(b) => {
                    if let Some(K::Block { defers, .. }) = self.ctl.last_mut() {
                        defers.push(*b);
                    }
                    continue;
                }
                PStmt::Let(pat, v) => {
                    self.ctl.push(K::Let(*pat));
                    self.mode = Mode::Eval(*v);
                }
                PStmt::Var(slot, v) => {
                    self.ctl.push(K::Var(*slot));
                    self.mode = Mode::Eval(*v);
                }
                PStmt::Assign { .. } => {
                    self.ctl.push(K::Assign {
                        block: node,
                        stmt: u32::try_from(i).unwrap_or(u32::MAX),
                        next: 0,
                        vals: Held::new(),
                    });
                    self.assign_next(p);
                }
                PStmt::Expr(x) => self.mode = Mode::Eval(*x),
            }
            return;
        }
    }

    /// Leaves a scope: runs its `defer` blocks in reverse order, then continues with `exit`.
    fn exit_scope(&mut self, defers: Vec<NodeId>, exit: Exit) {
        if defers.is_empty() {
            self.mode = match exit {
                Exit::Value(v) => Mode::Ret(v),
                Exit::Signal(s) => Mode::Unwind(s),
            };
            return;
        }
        self.ctl.push(K::Defers {
            pending: defers,
            exit,
        });
        self.next_defer();
    }

    fn next_defer(&mut self) {
        let Some(K::Defers { pending, .. }) = self.ctl.last_mut() else {
            return;
        };
        if let Some(b) = pending.pop() {
            self.ctl.push(K::Discard);
            self.mode = Mode::Eval(b);
        } else {
            let Some(K::Defers { exit, .. }) = self.ctl.pop() else {
                return;
            };
            self.mode = match exit {
                Exit::Value(v) => Mode::Ret(v),
                Exit::Signal(s) => Mode::Unwind(s),
            };
        }
    }

    /// The assignment on top of the stack: gathers its index values, then its value.
    fn assign_next(&mut self, p: &Prepared) {
        let Some(K::Assign {
            block, stmt, next, ..
        }) = self.ctl.last_mut()
        else {
            return;
        };
        let (block, stmt_i) = (*block, *stmt);
        let PKind::Block(stmts) = &p.node(block).kind else {
            return;
        };
        let Some(PStmt::Assign { path, value, .. }) = stmts.get(stmt_i as usize) else {
            return;
        };
        let indexes: Vec<NodeId> = path
            .iter()
            .filter_map(|s| match s {
                PStep::Index(x) => Some(*x),
                PStep::Field(_) => None,
            })
            .collect();
        let i = *next as usize;
        *next += 1;
        if let Some(x) = indexes.get(i) {
            self.mode = Mode::Eval(*x);
        } else if i == indexes.len() {
            self.mode = Mode::Eval(*value);
        } else {
            let Some(K::Assign { vals, .. }) = self.ctl.pop() else {
                return;
            };
            let vals = vals.into_vals(&mut self.credit);
            self.assign(p, block, stmt_i, vals);
        }
    }

    /// Performs an assignment: reads the place, applies the operator, rebuilds the containers
    /// on the path (immutable values: a new value is made at each step).
    #[allow(
        clippy::too_many_lines,
        reason = "a match with one arm per assignment place and operator"
    )]
    fn assign(&mut self, p: &Prepared, block: NodeId, stmt: u32, mut vals: Vec<Value>) {
        let PKind::Block(stmts) = &p.node(block).kind else {
            return;
        };
        let Some(PStmt::Assign {
            slot,
            path,
            op,
            loc,
            ..
        }) = stmts.get(stmt as usize)
        else {
            return;
        };
        let loc = *loc;
        let Some(value) = vals.pop() else {
            return self.invalid("an assignment without a value", Labels::NONE, loc);
        };
        // The branch restriction (chapter 03): a `var` declared outside a concurrent branch
        // cannot be assigned inside it.
        let declared = self.local(*slot).map(|s| s.level);
        if declared != Some(self.level) {
            let mut e = raise(
                &self.p,
                Kind::Invalid,
                "a `var` declared outside a concurrent branch cannot be assigned inside it",
                Labels::NONE,
                loc,
            );
            // A program defect: fatal, so a sibling `race` branch cannot hide it.
            e.class = ErrClass::Fatal;
            return self.fail(e);
        }
        let Some(root) = self.get(*slot) else {
            return self.invalid("a local slot out of range", Labels::NONE, loc);
        };
        // A compound assignment, or one into a part of a container, reads the place: a frame
        // without `secrets` may not read a secret there.
        if (*op != AssignOp::Set || !path.is_empty()) && self.refuses_secret(&root) {
            let e = self.sees_refusal("a secret local was read by an assignment");
            return self.fail(e);
        }
        // Walk down the path, keeping each container.
        let mut chain = vec![root];
        let mut idx = vals.into_iter();
        let mut keys: Vec<Value> = Vec::new();
        for (i, step) in path.iter().enumerate() {
            let cur = chain.last().cloned().unwrap_or_default();
            // A plain `=` does not read the place it writes (a map key may be new).
            let reads = *op != AssignOp::Set || i + 1 < path.len();
            let next = match step {
                PStep::Field(name) => cur.field(name),
                PStep::Index(_) if !reads => {
                    keys.push(idx.next().unwrap_or_default());
                    Some(Value::unit())
                }
                PStep::Index(_) => {
                    let k = idx.next().unwrap_or_default();
                    if let Repr::Map(m) = &cur.repr
                        && let Err(e) = self.charge(ops::key_charge(m.len(), &k), loc)
                    {
                        return self.fail(e);
                    }
                    let got = self.index_value(&cur, &k, loc);
                    keys.push(k);
                    match got {
                        Ok(v) => Some(v),
                        Err(e) => return self.fail(e),
                    }
                }
            };
            let Some(next) = next else {
                return self.invalid(
                    "an assignment to a field the value does not have",
                    cur.labels,
                    loc,
                );
            };
            chain.push(next);
        }
        let old = chain.pop().unwrap_or_default();
        let new = if *op == AssignOp::Set {
            value
        } else {
            let bop = match op {
                AssignOp::Add => BinOp::Add,
                AssignOp::Sub => BinOp::Sub,
                AssignOp::Mul => BinOp::Mul,
                _ => BinOp::Div,
            };
            // `s += t` reads and writes the whole local: the last use of its value.
            let made = if bop == BinOp::Add && path.is_empty() && p.fast_paths() {
                self.add_in_place(p, *slot, old, &value, loc, false)
            } else {
                self.binary(p, bop, &old, &value, loc)
            };
            match made {
                Ok(v) => v,
                Err(e) => return self.fail(e),
            }
        };
        // Rebuild from the leaf up.
        let mut acc = new;
        let mut keys = keys.into_iter().rev();
        for step in path.iter().rev() {
            let container = chain.pop().unwrap_or_default();
            let rebuilt = match step {
                PStep::Field(name) => self.with_field(&container, name, acc, loc),
                PStep::Index(_) => {
                    let k = keys.next().unwrap_or_default();
                    if let Repr::Map(m) = &container.repr
                        && let Err(e) = self.charge(ops::key_charge(m.len(), &k), loc)
                    {
                        return self.fail(e);
                    }
                    self.with_index(&container, &k, acc, loc)
                }
            };
            match rebuilt {
                Ok(v) => acc = v,
                Err(e) => return self.fail(e),
            }
        }
        self.set(*slot, acc);
        // What an in-place update of this statement's call displaced is given back here, where
        // the walk drops the old value.
        self.retired.clear();
        self.mode = Mode::Ret(Value::unit());
    }

    fn with_field(&self, r: &Value, name: &str, v: Value, loc: Loc) -> Result<Value, RtError> {
        if matches!(r.repr, Repr::Computed(_)) {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a `Computed` is read, never assigned into: only an evaluator makes one",
                r.labels,
                loc,
            ));
        }
        if matches!(r.repr, Repr::Quote(_)) {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a `Quote` is read, never assigned into: only a check against evidence makes one",
                r.labels,
                loc,
            ));
        }
        let Repr::Record(rd) = &r.repr else {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a field assignment on something that is not a record",
                r.labels,
                loc,
            ));
        };
        let Some(i) = rd.layout.index(name) else {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "no such field",
                r.labels,
                loc,
            ));
        };
        let mut items = rd.items.to_vec();
        items[i] = v;
        Value::new_record(&self.heap, Arc::clone(&rd.layout), items)
            .map(|x| x.with_labels(r.labels))
            .map_err(|f| fault(&self.p, f, r.labels, loc))
    }

    fn with_index(&self, c: &Value, k: &Value, v: Value, loc: Loc) -> Result<Value, RtError> {
        // Which element changed depends on the index, and for a map on every key the index
        // was compared with (and what is inside a composite key).
        let labels = c.labels
            | k.quick()
            | match &c.repr {
                Repr::Map(m) => m.probe(k).1,
                _ => Labels::NONE,
            };
        let out = match (&c.repr, &k.repr) {
            (Repr::List(l), Repr::Int(i)) => {
                let i = u64::try_from(*i).map_err(|_| {
                    raise(
                        &self.p,
                        Kind::Invalid,
                        "a list index out of range",
                        labels,
                        loc,
                    )
                })?;
                l.set(&self.heap, i, v).map(Value::new_list)
            }
            (Repr::Map(m), _) => m.insert(&self.heap, k.clone(), v).map(Value::new_map),
            _ => Err(Fault::Invalid(
                "an index assignment on something that is not a list or map".to_owned(),
            )),
        };
        out.map(|x| x.with_labels(labels))
            .map_err(|f| fault(&self.p, f, labels, loc))
    }

    /// A local's value: refused when it is a secret the frame may not see (a `with` block that
    /// dropped `secrets` cannot read one its enclosing scope holds).
    fn read_local(&self, slot: u32, loc: Loc) -> Result<Value, RtError> {
        match self.get(slot) {
            Some(v) if self.refuses_secret(&v) => Err(self.sees_refusal("a secret local was read")),
            Some(v) => Ok(v),
            None => Err(raise(
                &self.p,
                Kind::Invalid,
                "a local slot out of range",
                Labels::NONE,
                loc,
            )),
        }
    }

    /// The value of an `Index` node: `c[k]`, with its charge beyond the node's step (indexing
    /// `Json` looks through the node, `linear` in its size; a map's key comparisons walk the
    /// key).
    fn index_node(&mut self, c: &Value, k: &Value, loc: Loc) -> Result<Value, RtError> {
        let extra = match &c.repr {
            Repr::Json(_) => steps_for(ops::size(c)),
            Repr::Map(m) => ops::key_charge(m.len(), k),
            _ => 0,
        };
        self.charge(extra, loc)?;
        self.index_value(c, k, loc)
    }

    /// `c[k]`.
    fn index_value(&self, c: &Value, k: &Value, loc: Loc) -> Result<Value, RtError> {
        // A map lookup (a hit or a miss) depends on every key on its path, composite keys'
        // parts included.
        let labels = c.labels
            | k.quick()
            | match &c.repr {
                Repr::Map(m) => m.probe(k).1,
                _ => Labels::NONE,
            };
        match (&c.repr, &k.repr) {
            (Repr::List(l), Repr::Int(i)) => u64::try_from(*i)
                .ok()
                .and_then(|i| l.get(i))
                .map(|v| v.clone().with_labels(labels))
                .ok_or_else(|| {
                    raise(
                        &self.p,
                        Kind::Invalid,
                        "a list index out of range",
                        labels,
                        loc,
                    )
                }),
            (Repr::Map(m), _) => m
                .get_entry(k)
                .map(|(stored, v)| v.clone().with_labels(labels | stored.quick()))
                .ok_or_else(|| {
                    raise(
                        &self.p,
                        Kind::NotFound,
                        "no such key in the map",
                        labels,
                        loc,
                    )
                }),
            (Repr::Json(_), _) => Ok(crate::json::index(c, k).with_labels(labels)),
            _ => Err(raise(
                &self.p,
                Kind::Invalid,
                "`[…]` on something that is not a list, map or JSON",
                labels,
                loc,
            )),
        }
    }

    /// A binary operator on two values, with its charges beyond the node's step.
    fn binary(
        &mut self,
        p: &Prepared,
        op: BinOp,
        a: &Value,
        b: &Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        let labels = a.labels | b.labels;
        let deep = a.quick() | b.quick();
        let err = |m: &str, l: Labels| raise(p, Kind::Invalid, m, l, loc);
        match op {
            BinOp::Eq | BinOp::Ne => {
                if !(ops::is_scalar(a) && ops::is_scalar(b)) {
                    self.charge(a.weight().saturating_add(b.weight()).div_ceil(64), loc)?;
                }
                let same = ops::eq(a, b);
                Ok(Value::bool(if op == BinOp::Eq { same } else { !same }).with_labels(deep))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if !(ops::is_scalar(a) && ops::is_scalar(b)) {
                    self.charge(a.weight().saturating_add(b.weight()).div_ceil(64), loc)?;
                }
                ops::ordered(op, a, b)
                    .map(|r| Value::bool(r).with_labels(labels))
                    .ok_or_else(|| err("these values are not ordered", labels))
            }
            BinOp::In => {
                let found = match &b.repr {
                    Repr::List(l) => {
                        self.charge(steps_for(b.weight().saturating_add(a.weight())), loc)?;
                        let mut found = false;
                        l.for_each(&mut |x| found = found || ops::eq(x, a));
                        found
                    }
                    Repr::Map(m) => {
                        self.charge(ops::key_charge(m.len(), a), loc)?;
                        m.get_entry(a).is_some()
                    }
                    Repr::Range(r) => a.as_int().is_some_and(|x| ops::in_range(x, r)),
                    Repr::Str(s) => {
                        let part = a
                            .as_text()
                            .ok_or_else(|| err("`in` on text needs text", labels))?;
                        self.charge(steps_for(s.chars().saturating_add(ops::size(a))), loc)?;
                        s.as_str().contains(part)
                    }
                    _ => return Err(err("`in` needs a list, map, range or text", labels)),
                };
                Ok(Value::bool(found).with_labels(deep))
            }
            BinOp::Range | BinOp::RangeInclusive => match (a.as_int(), b.as_int()) {
                (Some(x), Some(y)) => {
                    Value::new_range(&self.heap, x, y, op == BinOp::RangeInclusive)
                        .map(|v| v.with_labels(labels))
                        .map_err(|f| fault(p, f, labels, loc))
                }
                _ => Err(err("a range needs two Ints", labels)),
            },
            BinOp::Add if matches!((&a.repr, &b.repr), (Repr::Str(_), Repr::Str(_))) => {
                let (x, y) = (a.as_text().unwrap_or(""), b.as_text().unwrap_or(""));
                let m = match (&a.repr, &b.repr) {
                    (Repr::Str(s), Repr::Str(t)) => s.chars().saturating_add(t.chars()),
                    _ => 0,
                };
                self.charge(steps_for(m), loc)?;
                if x.len() + y.len() > crate::value::MAX_STR_BYTES {
                    return Err(fault(
                        p,
                        Fault::TooLarge("a string longer than 16 MiB"),
                        labels,
                        loc,
                    ));
                }
                let mut s = String::with_capacity(x.len() + y.len());
                s.push_str(x);
                s.push_str(y);
                Value::new_text(&self.heap, s)
                    .map(|v| v.with_labels(labels))
                    .map_err(|f| fault(p, f, labels, loc))
            }
            BinOp::Add if matches!((&a.repr, &b.repr), (Repr::List(_), Repr::List(_))) => {
                let (Repr::List(x), Repr::List(y)) = (&a.repr, &b.repr) else {
                    return Err(err("list `+`", labels));
                };
                self.charge(
                    steps_for(ops::log_work(x.len().saturating_add(y.len()))),
                    loc,
                )?;
                x.concat(&self.heap, y)
                    .map(|l| Value::new_list(l).with_labels(labels))
                    .map_err(|f| fault(p, f, labels, loc))
            }
            _ => ops::arith(op, a, b)
                .map(|v| v.with_labels(labels))
                .map_err(|e| err(&e.message(op), labels)),
        }
    }

    /// Builds the value of a node from its gathered children.
    #[allow(clippy::too_many_lines, reason = "one arm per kind of node")]
    fn finish(&mut self, p: &Prepared, node: NodeId, vals: Vec<Value>) {
        let n = p.node(node);
        let loc = n.loc;
        let result: Result<Value, RtError> = match &n.kind {
            PKind::Concat(_) => {
                let m: u64 = vals.iter().map(ops::size).sum();
                if let Err(e) = self.charge(steps_for(m), loc) {
                    return self.fail(e);
                }
                let labels = vals.iter().fold(Labels::NONE, |l, v| l | v.labels);
                let bytes: usize = vals.iter().map(|v| v.as_text().map_or(0, str::len)).sum();
                if bytes > crate::value::MAX_STR_BYTES {
                    return self.fault_at(
                        Fault::TooLarge("a string longer than 16 MiB"),
                        labels,
                        loc,
                    );
                }
                let mut s = String::with_capacity(bytes);
                for v in &vals {
                    s.push_str(v.as_text().unwrap_or(""));
                }
                Value::new_text(&self.heap, s)
                    .map(|v| v.with_labels(labels))
                    .map_err(|f| fault(p, f, labels, loc))
            }
            PKind::Show(_, spec) => {
                let v = vals.into_iter().next().unwrap_or_default();
                let n_in = v.weight();
                if let Err(e) = self.charge(steps_for(n_in), loc) {
                    return self.fail(e);
                }
                let text = match spec {
                    Some(spec) => ops::format(p, &v, spec),
                    None => Ok(ops::show(p, &v)),
                };
                match text {
                    Ok(t) => {
                        if let Err(e) = self.charge_output(n_in, t.chars().count() as u64, loc) {
                            return self.fail(e);
                        }
                        Value::new_text(&self.heap, t)
                            .map(|x| x.with_labels(v.quick()))
                            .map_err(|f| fault(p, f, v.quick(), loc))
                    }
                    Err(m) => Err(raise(p, Kind::Invalid, &m, Labels::NONE, loc)),
                }
            }
            PKind::Tuple(_) => {
                Value::new_tuple(&self.heap, vals).map_err(|f| fault(p, f, Labels::NONE, loc))
            }
            PKind::List(items) => {
                let mut list = List::empty();
                let mut own = Labels::NONE;
                let mut out: Result<(), Fault> = Ok(());
                for ((spread, _), v) in items.iter().zip(vals) {
                    if out.is_err() {
                        break;
                    }
                    if *spread {
                        let Repr::List(l) = &v.repr else {
                            out = Err(Fault::Invalid(
                                "a spread of something that is not a list".to_owned(),
                            ));
                            break;
                        };
                        // The spliced list's own labels decide the result's shape.
                        own |= v.labels;
                        if let Err(e) = self.charge(
                            steps_for(ops::log_work(list.len().saturating_add(l.len()))),
                            loc,
                        ) {
                            return self.fail(e);
                        }
                        match list.concat(&self.heap, l) {
                            Ok(x) => list = x,
                            Err(f) => out = Err(f),
                        }
                    } else {
                        match list.push(&self.heap, v) {
                            Ok(x) => list = x,
                            Err(f) => out = Err(f),
                        }
                    }
                }
                out.map(|()| Value::new_list(list).with_labels(own))
                    .map_err(|f| fault(p, f, own, loc))
            }
            PKind::Record { layout, parts } => {
                let mut items = vec![Value::none(); layout.names.len()];
                for (part, v) in parts.iter().zip(vals) {
                    match part {
                        PPart::Field(slot, _) => {
                            if let Some(x) = items.get_mut(*slot as usize) {
                                *x = v;
                            }
                        }
                        PPart::Spread(_) => {
                            for (i, name) in layout.names.iter().enumerate() {
                                if let Some(x) = v.field(name) {
                                    items[i] = x;
                                }
                            }
                        }
                    }
                }
                Value::new_record(&self.heap, Arc::clone(layout), items)
                    .map_err(|f| fault(p, f, Labels::NONE, loc))
            }
            PKind::Map(entries) => {
                let mut m = Map::empty();
                let mut out = Ok(());
                for ((k, _), v) in entries.iter().zip(vals) {
                    match m.insert(&self.heap, k.clone(), v) {
                        Ok(x) => m = x,
                        Err(f) => {
                            out = Err(f);
                            break;
                        }
                    }
                }
                out.map(|()| Value::new_map(m))
                    .map_err(|f| fault(p, f, Labels::NONE, loc))
            }
            PKind::Variant { enum_, index, .. } => Value::new_variant(
                &self.heap,
                *enum_,
                *index,
                p.variant_weight(*enum_, *index),
                vals.into_iter().next(),
            )
            .map_err(|f| fault(p, f, Labels::NONE, loc)),
            PKind::Unary(op, _) => {
                unary_value(p, *op, &vals.into_iter().next().unwrap_or_default(), loc)
            }
            PKind::Binary(op, _, _) => {
                let mut it = vals.into_iter();
                let (a, b) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
                match Machine::in_place_target(p, node) {
                    Some(t) if *op == BinOp::Add => self.add_in_place(p, t.slot, a, &b, loc, true),
                    _ => self.binary(p, *op, &a, &b, loc),
                }
            }
            PKind::Index(_, _) => {
                let mut it = vals.into_iter();
                let (c, k) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
                self.index_node(&c, &k, loc)
            }
            PKind::Field(_, name) => {
                field_value(p, &vals.into_iter().next().unwrap_or_default(), name, loc)
            }
            PKind::Is(_, e, i) => {
                let v = vals.into_iter().next().unwrap_or_default();
                let is = match &v.repr {
                    Repr::Variant(e2, i2, _) => (e2, i2) == (e, i),
                    Repr::VariantP(vd) => (vd.enum_, vd.index) == (*e, *i),
                    _ => false,
                };
                Ok(Value::bool(is).with_labels(v.labels))
            }
            PKind::Raise(_) => {
                let v = vals.into_iter().next().unwrap_or_default();
                return self.fail(RtError {
                    value: v,
                    class: ErrClass::Catchable,
                    scope: 0,
                });
            }
            PKind::Return(_) => {
                let v = vals.into_iter().next().unwrap_or_default();
                self.mode = Mode::Unwind(Signal::Return(v));
                return;
            }
            PKind::Break(_) => {
                let v = vals.into_iter().next().unwrap_or_default();
                self.mode = Mode::Unwind(Signal::Break(v));
                return;
            }
            PKind::Par(_) => {
                Value::new_tuple(&self.heap, vals).map_err(|f| fault(p, f, Labels::NONE, loc))
            }
            PKind::ToolSet(_) => Ok(vals.into_iter().next().unwrap_or_default()),
            PKind::Call {
                callee,
                order,
                config,
                ..
            } => {
                let mut vals = vals;
                let f = match callee {
                    PCallee::Value(_) => {
                        if vals.is_empty() {
                            return self.invalid("a call without its callee", Labels::NONE, loc);
                        }
                        Some(vals.remove(0))
                    }
                    _ => None,
                };
                let args = arrange(order, vals);
                if let Some(c) = config {
                    // The overrides are evaluated after the arguments, in the caller's frame.
                    self.ctl.push(K::Override { node, f, args });
                    self.mode = Mode::Eval(*c);
                    return;
                }
                self.dispatch(p, node, f, args);
                return;
            }
            PKind::Effect {
                name,
                order,
                type_args,
                ..
            } => {
                let args = arrange(order, vals).into_vec();
                if self.opening > 0 {
                    let e = raise(
                        p,
                        Kind::Invalid,
                        &format!(
                            "`{name}` in a harness's parameter defaults or configuration, \
                             which run before its frame opens and must be effect-free"
                        ),
                        Labels::NONE,
                        loc,
                    );
                    return self.fail(e);
                }
                if crate::frame::meta::answers(name) {
                    let limit = self.limits.heap;
                    match crate::frame::meta::answer(p, &self.heap, &self.frames, limit, name) {
                        Ok(v) => self.mode = Mode::Ret(v),
                        Err(f) => self.fault_at(f, Labels::NONE, loc),
                    }
                    return;
                }
                if let Some(item) = crate::frame::gate(name)
                    && !self.frames.top().ctx.scope.sees.has(item)
                {
                    let e = raise(
                        p,
                        Kind::Denied("sees"),
                        &format!("this frame's `sees` lacks `{}`", item.name()),
                        Labels::NONE,
                        loc,
                    );
                    return self.fail(e);
                }
                if let Some(kind) = control(name) {
                    return self.fork_call(p, node, kind, &args, loc);
                }
                if let Some(i) = crate::control::internal(name) {
                    let type_args = type_args.clone();
                    return self.internal(p, node, i, args, &type_args, loc);
                }
                if let Some(e) = self.outside_conversation(name, &args, loc) {
                    return self.fail(e);
                }
                if let Some(e) = self.authored_main(name, &args, loc) {
                    return self.fail(e);
                }
                // A `model` or `think` built-in that asks a model runs as a task (stage 12).
                let secrets = self.frames.top().ctx.scope.sees.has(SeesItem::Secrets);
                let sampling = self.frames.top().ctx.settings.sampling.clone();
                match crate::model::effect_task(
                    &self.p,
                    &self.heap,
                    name,
                    &args,
                    type_args,
                    node,
                    n.site,
                    secrets,
                    sampling.as_ref(),
                    loc,
                ) {
                    Ok(Some(task)) => {
                        self.ctl.push(K::Task {
                            task,
                            class: Class::Const,
                            n: 0,
                            loc,
                        });
                        self.drive_task(p, Resume::Start);
                        return;
                    }
                    Ok(None) => {}
                    // The rendering a refused call did is paid for: at least its arguments'
                    // weight, so a request refused as too long costs what rendering it did.
                    Err(e) => {
                        let w = args
                            .iter()
                            .flatten()
                            .fold(0u64, |w, v| w.saturating_add(v.weight()));
                        if let Err(b) = self.charge(steps_for(w), loc) {
                            return self.fail(b);
                        }
                        return self.fail(e);
                    }
                }
                let req = self.effect_request(Arc::clone(name), args, n.site, loc, None);
                self.mode = Mode::Effect(req);
                return;
            }
            _ => Err(raise(
                p,
                Kind::Invalid,
                "a node the evaluator cannot finish",
                Labels::NONE,
                loc,
            )),
        };
        match result {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(e) => self.fail(e),
        }
    }

    /// An effect request at `site` in the current frame and branch, with the next occurrence.
    fn effect_request(
        &mut self,
        builtin: Arc<str>,
        args: Vec<Option<Value>>,
        site: u32,
        loc: Loc,
        model: Option<Arc<crate::model::ModelSpec>>,
    ) -> EffectRequest {
        self.frames.flush(self.steps);
        let hash = self
            .p
            .hashes
            .get(loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let occurrence = self.frames.next_occ(site);
        self.effects += 1;
        EffectRequest {
            builtin,
            args,
            site: (hash, site),
            loc,
            frame: self.frames.top().ctx.clone(),
            branch: self.frames.branch_path(),
            occurrence,
            in_defer: self.ctl.iter().any(|k| matches!(k, K::Defers { .. })),
            model,
        }
    }

    /// Calls a function the interpreter made (stage 12), as a task.
    fn call_native(
        &mut self,
        p: &Prepared,
        n: &Arc<crate::value::NativeData>,
        args: CallArgs,
        loc: Loc,
    ) {
        let args: Vec<Value> = args
            .into_vec()
            .into_iter()
            .map(Option::unwrap_or_default)
            .collect();
        let task = crate::model::native_task(n, args);
        self.ctl.push(K::Task {
            task,
            class: Class::Const,
            n: 0,
            loc,
        });
        self.drive_task(p, Resume::Start);
    }

    /// Makes the call `node` describes, with its callee value (for a call of a value) and its
    /// arguments in parameter order.
    fn dispatch(&mut self, p: &Prepared, node: NodeId, f: Option<Value>, args: CallArgs) {
        let n = p.node(node);
        let loc = n.loc;
        let PKind::Call {
            callee, type_args, ..
        } = &n.kind
        else {
            return self.invalid("a call node that is not a call", Labels::NONE, loc);
        };
        self.site_hint = n.site;
        self.node_hint = node;
        {
            {
                match callee {
                    PCallee::Item(i) => match &p.items[*i as usize].kind {
                        PItemKind::Func(func) => self.enter(p, *func, args, &[], loc),
                        _ => self.invalid(
                            "a call of an item that is not a function",
                            Labels::NONE,
                            loc,
                        ),
                    },
                    PCallee::Builtin(b) => match Machine::in_place_target(p, node) {
                        Some(target) => self.call_in_place(p, *b, target, args, type_args, loc),
                        None => self.call_builtin(p, *b, &args, type_args, loc),
                    },
                    PCallee::Value(_) => {
                        let f = f.unwrap_or_default();
                        self.invoke(p, &f, args, type_args, loc);
                    }
                    PCallee::Missing(name) => {
                        let e = raise(
                            p,
                            Kind::Unsupported,
                            &format!("the built-in `{name}` arrives with a later stage"),
                            Labels::NONE,
                            loc,
                        );
                        self.fail(e);
                    }
                }
            }
        }
    }

    // ---- returning a value to the frame below ----

    #[allow(clippy::too_many_lines, reason = "one arm per kind of frame")]
    fn ret(&mut self, p: &Prepared, v: Value) {
        let Some(k) = self.ctl.pop() else {
            self.outcome = Some(Outcome::Returned(v));
            self.mode = Mode::Done;
            return;
        };
        match k {
            K::Collect {
                node,
                next,
                mut vals,
            } => {
                if let Err(f) = vals.push(&mut self.credit, &self.heap, v) {
                    vals.release(&mut self.credit);
                    return self.fault_at(f, Labels::NONE, p.node(node).loc);
                }
                if let Some(x) = self.kid(node, next) {
                    self.ctl.push(K::Collect {
                        node,
                        next: next + 1,
                        vals,
                    });
                    self.mode = Mode::Eval(x);
                } else {
                    let vals = vals.into_vals(&mut self.credit);
                    self.finish(p, node, vals);
                }
            }
            K::Block { node, next, defers } => {
                self.ctl.push(K::Block { node, next, defers });
                self.block_next(p, v);
            }
            K::Let(pat) => {
                let loc = Loc::default();
                match self.matches(p, pat, &v, loc) {
                    Ok(true) => self.block_next(p, Value::unit()),
                    Ok(false) => self.invalid("a `let` pattern did not match", v.labels, loc),
                    Err(e) => self.fail(e),
                }
            }
            K::Var(slot) => {
                self.set(slot, v);
                self.block_next(p, Value::unit());
            }
            K::Assign {
                block,
                stmt,
                next,
                mut vals,
            } => {
                if let Err(f) = vals.push(&mut self.credit, &self.heap, v) {
                    vals.release(&mut self.credit);
                    return self.fault_at(f, Labels::NONE, Loc::default());
                }
                self.ctl.push(K::Assign {
                    block,
                    stmt,
                    next,
                    vals,
                });
                self.assign_next(p);
            }
            K::Discard => self.next_defer(),
            K::Defers { .. } => self.invalid(
                "a value returned to a defer frame",
                Labels::NONE,
                Loc::default(),
            ),
            K::If(then, else_) => match v.as_bool() {
                // The value carries the condition's own labels (chapter 03).
                Some(true) => self.branch(then, v.labels),
                Some(false) => match else_ {
                    Some(e) => self.branch(e, v.labels),
                    None => self.mode = Mode::Ret(Value::unit().with_labels(v.labels)),
                },
                None => self.invalid(
                    "an `if` condition that is not a Bool",
                    v.labels,
                    Loc::default(),
                ),
            },
            K::IfLet(node) => {
                let pn = p.node(node);
                let PKind::IfLet {
                    pat,
                    unwrap,
                    then,
                    else_,
                    ..
                } = &pn.kind
                else {
                    return;
                };
                let mut seen = Labels::NONE;
                let hit = self.test_let(p, *pat, *unwrap, &v, pn.loc, &mut seen);
                match hit {
                    Ok(true) => self.branch(*then, seen),
                    Ok(false) => match else_ {
                        Some(e) => self.branch(*e, seen),
                        None => self.mode = Mode::Ret(Value::unit().with_labels(seen)),
                    },
                    Err(e) => self.fail(e),
                }
            }
            K::And(b) => self.short(Short::And, b, v),
            K::Or(b) => self.short(Short::Or, b, v),
            K::Coalesce(b) => self.short(Short::Coalesce, b, v),
            K::AddLabels(l) => self.mode = Mode::Ret(v.with_labels(l)),
            K::Opt(slot, then) => {
                if v.is_none() {
                    self.mode = Mode::Ret(v);
                } else {
                    self.ctl.push(K::AddLabels(v.labels));
                    self.set(slot, v);
                    self.mode = Mode::Eval(then);
                }
            }
            K::Match(node) => self.match_arm(p, node, v, 0, false, Labels::NONE),
            K::Guard {
                node,
                value,
                arm,
                catch,
                seen,
            } => {
                // Every guard result evaluated decides the value (chapter 03).
                let seen = seen | v.labels;
                match v.as_bool() {
                    Some(true) => {
                        let body = arm_of(p, node, arm, catch).map(|a| a.body);
                        match body {
                            Some(b) => self.branch(b, seen),
                            None => {
                                self.invalid("an arm out of range", Labels::NONE, Loc::default());
                            }
                        }
                    }
                    _ => self.match_arm(p, node, value, arm + 1, catch, seen),
                }
            }
            K::LoopInit(node) => {
                let pn = p.node(node);
                let iter = match &pn.kind {
                    PKind::Repeat(..) => match v.as_int() {
                        Some(n) => Ok(Iter::Repeat(n.max(0))),
                        None => Err(raise(
                            p,
                            Kind::Invalid,
                            "`repeat` needs an Int",
                            v.labels,
                            pn.loc,
                        )),
                    },
                    _ => match &v.repr {
                        Repr::List(l) => Ok(Iter::List(l.cursor(), v.labels)),
                        Repr::Map(m) => Ok(Iter::Map(m.cursor(), v.labels)),
                        Repr::Range(r) => Ok(Iter::Range {
                            next: i128::from(r.start),
                            end: i128::from(r.end) + i128::from(r.inclusive),
                            labels: v.labels,
                        }),
                        _ => Err(raise(
                            p,
                            Kind::Invalid,
                            "`for` iterates lists, ranges and maps",
                            v.labels,
                            pn.loc,
                        )),
                    },
                };
                match iter {
                    Ok(iter) => {
                        self.ctl.push(K::Loop {
                            node,
                            iter,
                            phase: Phase::Body,
                        });
                        self.loop_next(p, pn.loc);
                    }
                    Err(e) => self.fail(e),
                }
            }
            K::Loop {
                node,
                mut iter,
                phase,
            } => {
                let pn = p.node(node);
                if phase == Phase::Cond {
                    let go = match &pn.kind {
                        PKind::While(..) => match v.as_bool() {
                            Some(b) => Ok(b),
                            None => Err(raise(
                                p,
                                Kind::Invalid,
                                "a `while` condition that is not a Bool",
                                v.labels,
                                pn.loc,
                            )),
                        },
                        PKind::WhileLet { pat, unwrap, .. } => {
                            let mut seen = Labels::NONE;
                            let hit = self.test_let(p, *pat, *unwrap, &v, pn.loc, &mut seen);
                            if let Iter::While(acc) = &mut iter {
                                *acc |= seen;
                            }
                            hit
                        }
                        _ => Ok(false),
                    };
                    match go {
                        Ok(true) => {
                            let body = match &pn.kind {
                                PKind::While(_, b) | PKind::WhileLet { body: b, .. } => *b,
                                _ => return,
                            };
                            self.ctl.push(K::Loop {
                                node,
                                iter,
                                phase: Phase::Body,
                            });
                            self.mode = Mode::Eval(body);
                        }
                        Ok(false) => {
                            let labels = match iter {
                                Iter::While(acc) => acc,
                                _ => Labels::NONE,
                            };
                            self.mode = Mode::Ret(Value::unit().with_labels(labels));
                        }
                        Err(e) => self.fail(e),
                    }
                } else {
                    self.ctl.push(K::Loop { node, iter, phase });
                    self.loop_next(p, pn.loc);
                }
            }
            K::CallRet => {
                self.pop_env();
                self.depth = self.depth.saturating_sub(1);
                self.mode = Mode::Ret(v);
            }
            K::Open(o) => {
                self.opening = self.opening.saturating_sub(1);
                self.open_harness(p, &o, Some(&v));
            }
            K::WithCfg(node) => self.open_block(p, node, &v),
            K::Override { node, f, args } => {
                self.pending_override = Some(v);
                self.dispatch(p, node, f, args);
            }
            K::FrameClose => {
                if self.fence_holds() {
                    self.ctl.push(K::FrameClose);
                    self.mode = Mode::Ret(v);
                    return;
                }
                self.close_top(FrameOutcome::Returned);
                if self.refuses_secret(&v) {
                    let e = self.sees_refusal("a harness returned a secret");
                    return self.fail(e);
                }
                self.mode = Mode::Ret(v);
            }
            K::Entry { func, next, args } => {
                let pat = p.funcs[func as usize]
                    .params
                    .get(next as usize)
                    .map(|(pat, _)| *pat);
                let loc = Loc::default();
                match pat.map(|pat| self.matches(p, pat, &v, loc)) {
                    Some(Ok(true)) => self.bind_params(p, func, next + 1, args, loc),
                    Some(Ok(false)) | None => {
                        self.invalid("a default does not match its parameter", v.labels, loc);
                    }
                    Some(Err(e)) => self.fail(e),
                }
            }
            K::Task {
                task,
                class,
                n,
                loc,
            } => {
                self.ctl.push(K::Task {
                    task,
                    class,
                    n,
                    loc,
                });
                self.drive_task(p, Resume::Value(v));
            }
            K::Try(_) => self.mode = Mode::Ret(v),
            K::BranchRoot => {
                self.outcome = Some(Outcome::Returned(v));
                self.mode = Mode::Done;
            }
            K::MemoArg { memo, arg, loc } => self.memo_lookup(&memo, arg, &v, loc),
            K::Produce { lookup, registered } => self.produced(&lookup, registered, v),
            K::StateInit { package, op, loc } => self.state_initialised(&package, *op, v, loc),
            K::StateUpdate { package, ty, loc } => self.state_updated(&package, ty, v, loc),
            // Which attempt's value this is depended on the retry's arguments.
            K::Retry(r) => self.mode = Mode::Ret(v.with_labels(r.labels())),
            K::CacheWait(_) | K::Clock { .. } | K::Sleep | K::Reading { .. } | K::RetrySleep(_) => {
                self.invalid(
                    "a value returned to a built-in waiting for the scheduler",
                    Labels::NONE,
                    Loc::default(),
                );
            }
            K::Join(_) => self.invalid(
                "a value returned to a construct waiting for its branches",
                Labels::NONE,
                Loc::default(),
            ),
            K::TimeoutDur(node) => self.enter_timeout(p, node, &v),
            K::TimeoutScope { .. } => self.mode = Mode::Ret(v),
            K::Const(i) => {
                self.pop_env();
                self.consts[i as usize] = Some(v.clone());
                self.mode = Mode::Ret(v);
            }
            K::PromptRoot => {
                let sections = self.prompts.pop().unwrap_or_default();
                match Value::new_prompt(&self.heap, sections) {
                    Ok(v) => self.mode = Mode::Ret(v),
                    Err(f) => self.fault_at(f, Labels::NONE, Loc::default()),
                }
            }
            K::PromptRun { list, idx } => self.prompt_next(p, list, idx),
            K::Section {
                list,
                idx,
                mut vals,
            } => {
                if let Err(f) = vals.push(&mut self.credit, &self.heap, v) {
                    vals.release(&mut self.credit);
                    return self.fault_at(f, Labels::NONE, Loc::default());
                }
                self.section_next(p, list, idx, vals);
            }
            K::PromptIf(then, else_) => match v.as_bool() {
                Some(true) => self.push_prompt_run(then),
                Some(false) => self.push_prompt_run(else_),
                None => self.invalid("a prompt `if` that is not a Bool", v.labels, Loc::default()),
            },
            K::PromptForInit { list, idx } => {
                let Some(PPrompt::For(pat, _, body)) = p.prompts[list as usize].get(idx as usize)
                else {
                    return;
                };
                let iter = match &v.repr {
                    Repr::List(l) => Iter::List(l.cursor(), v.labels),
                    Repr::Map(m) => Iter::Map(m.cursor(), v.labels),
                    Repr::Range(r) => Iter::Range {
                        next: i128::from(r.start),
                        end: i128::from(r.end) + i128::from(r.inclusive),
                        labels: v.labels,
                    },
                    _ => {
                        return self.invalid(
                            "a prompt `for` over something that is not iterable",
                            v.labels,
                            Loc::default(),
                        );
                    }
                };
                self.ctl.push(K::PromptFor {
                    pat: *pat,
                    body: *body,
                    iter,
                });
                self.prompt_for_next(p);
            }
            K::PromptFor { pat, body, iter } => {
                self.ctl.push(K::PromptFor { pat, body, iter });
                self.prompt_for_next(p);
            }
            K::Effect => self.invalid("an effect frame out of order", Labels::NONE, Loc::default()),
            K::Fast(_) => self.invalid(
                "a value returned to a callback evaluated directly",
                Labels::NONE,
                Loc::default(),
            ),
        }
    }

    /// The next iteration of the loop on top of the stack.
    fn loop_next(&mut self, p: &Prepared, loc: Loc) {
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        let Some(K::Loop { node, iter, phase }) = self.ctl.last_mut() else {
            return;
        };
        let node = *node;
        let pn = p.node(node);
        let item = match iter {
            Iter::List(c, labels) => c.next().map(|v| v.with_labels(*labels)),
            Iter::Map(c, labels) => {
                let labels = *labels;
                match c.next() {
                    Some((k, v)) => {
                        let (k, v) = (k.with_labels(labels), v.with_labels(labels));
                        if let Some(pair) = pair_pattern(p, pn)
                            && crate::value::Meta::of([&k, &v]).check().is_ok()
                        {
                            return self.bind_pair(p, pair, &k, &v, labels, loc);
                        }
                        match Value::new_tuple(&self.heap, vec![k, v]) {
                            Ok(t) => Some(t),
                            Err(f) => return self.fault_at(f, labels, loc),
                        }
                    }
                    None => None,
                }
            }
            Iter::Range { next, end, labels } => {
                if *next < *end {
                    let v = i64::try_from(*next).unwrap_or(i64::MAX);
                    *next += 1;
                    Some(Value::int(v).with_labels(*labels))
                } else {
                    None
                }
            }
            Iter::Repeat(left) => {
                if *left > 0 {
                    *left -= 1;
                    Some(Value::unit())
                } else {
                    None
                }
            }
            Iter::Forever => Some(Value::unit()),
            Iter::While(_) => {
                *phase = Phase::Cond;
                let cond = match &pn.kind {
                    PKind::While(c, _) => *c,
                    PKind::WhileLet { value, .. } => *value,
                    _ => return,
                };
                self.mode = Mode::Eval(cond);
                return;
            }
        };
        let Some(item) = item else {
            self.ctl.pop();
            self.mode = Mode::Ret(Value::unit());
            return;
        };
        match &pn.kind {
            PKind::For(pat, _, body) => match self.matches(p, *pat, &item, loc) {
                Ok(true) => self.mode = Mode::Eval(*body),
                Ok(false) => self.invalid("a `for` pattern did not match", item.labels, loc),
                Err(e) => self.fail(e),
            },
            PKind::Repeat(_, body) | PKind::Loop(body) => self.mode = Mode::Eval(*body),
            _ => self.invalid("a loop frame on something else", Labels::NONE, loc),
        }
    }

    /// Binds a map entry to a `for` loop's pattern of two bindings or `_` without building the
    /// tuple the walk would build to destructure: the tuple's heap is charged from the
    /// frame credit while the pattern is tested, then the tuple pattern's step and each part's
    /// ([`Machine::test`], as [`Machine::matches`] would), each part carrying the map's own
    /// labels, as the tuple's elements do.
    fn bind_pair(
        &mut self,
        p: &Prepared,
        pair: Pair,
        k: &Value,
        v: &Value,
        labels: Labels,
        loc: Loc,
    ) {
        self.fast_count += 1;
        let tuple = crate::heap::cost::AGG + 2 * crate::heap::cost::SLOT;
        if let Err(f) = self.credit.take(&self.heap, tuple) {
            return self.fault_at(f, labels, loc);
        }
        let mut seen = Labels::NONE;
        let bound = self
            .charge(1, loc)
            .and_then(|()| self.test(p, pair.key, k, loc, &mut seen))
            .and_then(|_| self.test(p, pair.value, v, loc, &mut seen));
        self.credit.give(tuple);
        match bound {
            Ok(_) => self.mode = Mode::Eval(pair.body),
            Err(e) => self.fail(e),
        }
    }

    /// The left side `v` of an `and`, `or` or `??` has returned: it is the value, or the right
    /// side `b` is evaluated and gets its labels (which side was taken depends on it).
    fn short(&mut self, short: Short, b: NodeId, v: Value) {
        if short.decides(&v) {
            self.mode = Mode::Ret(v);
        } else {
            self.ctl.push(K::AddLabels(v.labels));
            self.mode = Mode::Eval(b);
        }
    }

    /// Evaluates the branch `body`, whose value gets `labels`: what decided that it was taken
    /// (chapter 03, "What the guarantee covers"). With no labels, no frame is pushed.
    fn branch(&mut self, body: NodeId, labels: Labels) {
        if !labels.is_empty() {
            self.ctl.push(K::AddLabels(labels));
        }
        self.mode = Mode::Eval(body);
    }

    /// Tests the pattern of an `if let` or `while let`, adding the examined labels to `seen`.
    /// With `unwrap`, the scrutinee is an option, and whether it is present is examined first.
    fn test_let(
        &mut self,
        p: &Prepared,
        pat: PatId,
        unwrap: bool,
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        if unwrap {
            *seen |= v.labels;
            if v.is_none() {
                return Ok(false);
            }
        }
        self.test(p, pat, v, loc, seen)
    }

    /// Tries arms from `arm` on, for a `match` or a `catch`; `seen` holds the labels the arms
    /// already tried examined and the guards they evaluated, which the chosen arm's value
    /// carries (chapter 03).
    fn match_arm(
        &mut self,
        p: &Prepared,
        node: NodeId,
        value: Value,
        mut arm: u32,
        catch: bool,
        mut seen: Labels,
    ) {
        let loc = p.node(node).loc;
        loop {
            let Some(a) = arm_of(p, node, arm, catch) else {
                if catch {
                    // No arm caught it: it propagates.
                    let e = RtError {
                        value,
                        class: ErrClass::Catchable,
                        scope: 0,
                    };
                    return self.fail(e);
                }
                return self.invalid("no `match` arm matched", value.labels, loc);
            };
            match self.test(p, a.pat, &value, loc, &mut seen) {
                Ok(true) => {
                    if let Some(g) = a.guard {
                        self.ctl.push(K::Guard {
                            node,
                            value,
                            arm,
                            catch,
                            seen,
                        });
                        self.mode = Mode::Eval(g);
                    } else {
                        self.branch(a.body, seen);
                    }
                    return;
                }
                Ok(false) => arm += 1,
                Err(e) => return self.fail(e),
            }
        }
    }

    // ---- prompts ----

    fn push_prompt_run(&mut self, list: u32) {
        self.ctl.push(K::PromptRun { list, idx: 0 });
        self.mode = Mode::Ret(Value::unit());
    }

    /// Continues the prompt part list `list` at `idx` (the frame was popped).
    fn prompt_next(&mut self, p: &Prepared, list: u32, idx: u32) {
        let Some(part) = p.prompts[list as usize].get(idx as usize) else {
            // This list is done: return to the frame below.
            self.mode = Mode::Ret(Value::unit());
            return;
        };
        match part {
            PPrompt::Format(t, ty) => {
                match Section::new(
                    &self.heap,
                    ratio_ir::SectionKind::Data,
                    Some((Arc::clone(t), *ty)),
                    Box::default(),
                ) {
                    Ok(section) => {
                        if let Some(acc) = self.prompts.last_mut() {
                            acc.push(section);
                        }
                    }
                    Err(f) => return self.fault_at(f, Labels::NONE, Loc::default()),
                }
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.mode = Mode::Ret(Value::unit());
            }
            PPrompt::Section(..) => {
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.section_next(p, list, idx, Held::new());
            }
            PPrompt::If(c, then, else_) => {
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.ctl.push(K::PromptIf(*then, *else_));
                self.mode = Mode::Eval(*c);
            }
            PPrompt::For(_, iter, _) => {
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.ctl.push(K::PromptForInit { list, idx });
                self.mode = Mode::Eval(*iter);
            }
        }
    }

    fn section_next(&mut self, p: &Prepared, list: u32, idx: u32, vals: Held) {
        let Some(PPrompt::Section(kind, xs)) = p.prompts[list as usize].get(idx as usize) else {
            return;
        };
        if let Some(x) = xs.get(vals.len()) {
            self.ctl.push(K::Section { list, idx, vals });
            self.mode = Mode::Eval(*x);
            return;
        }
        let vals = vals.into_vals(&mut self.credit);
        let loc = p.node(xs.first().copied().unwrap_or(0)).loc;
        let mut built: Vec<Section> = Vec::new();
        // `include` splices the included prompt's sections: copying them is charged, steps in
        // proportion to what it copies and heap for each section. Each is marked as included,
        // so its `context` renders framed as data (chapter 05, framing rule 6), however deep. A
        // `priority` clause's splice adds no mark and removes none: a section the clause wraps
        // renders as written in place, and an included one stays as it was.
        if matches!(
            kind,
            ratio_ir::SectionKind::Include | ratio_ir::SectionKind::IncludeInline
        ) && let Some(Repr::Prompt(inner)) = vals.first().map(|v| &v.repr)
        {
            let labels = vals.first().map_or(Labels::NONE, |v| v.labels);
            let work = inner
                .sections
                .iter()
                .fold(0u64, |w, s| w.saturating_add(1 + s.values.len() as u64));
            if let Err(e) = self.charge(steps_for(work), loc) {
                return self.fail(e);
            }
            for s in &inner.sections {
                let values = s
                    .values
                    .iter()
                    .map(|v| v.clone().with_labels(labels))
                    .collect();
                match Section::new(&self.heap, s.kind, s.format.clone(), values) {
                    Ok(section) => {
                        let section = section.with_priority(s.priority).with_kept(s.kept);
                        let mark = *kind == ratio_ir::SectionKind::Include || s.included;
                        built.push(if mark {
                            section.into_included()
                        } else {
                            section
                        });
                    }
                    Err(f) => return self.fault_at(f, labels, loc),
                }
            }
        } else {
            match Section::new(&self.heap, *kind, None, vals.into_boxed_slice()) {
                Ok(section) => built.push(section),
                Err(f) => return self.fault_at(f, Labels::NONE, loc),
            }
        }
        if let Some(acc) = self.prompts.last_mut() {
            acc.extend(built);
        }
        self.mode = Mode::Ret(Value::unit());
    }

    fn prompt_for_next(&mut self, p: &Prepared) {
        let loc = Loc::default();
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        let Some(K::PromptFor { pat, body, iter }) = self.ctl.last_mut() else {
            return;
        };
        let (pat, body) = (*pat, *body);
        let item = match iter {
            Iter::List(c, labels) => c.next().map(|v| v.with_labels(*labels)),
            Iter::Map(c, labels) => {
                let labels = *labels;
                c.next().and_then(|(k, v)| {
                    Value::new_tuple(
                        &self.heap,
                        vec![k.with_labels(labels), v.with_labels(labels)],
                    )
                    .ok()
                })
            }
            Iter::Range { next, end, labels } => {
                if *next < *end {
                    let v = i64::try_from(*next).unwrap_or(i64::MAX);
                    *next += 1;
                    Some(Value::int(v).with_labels(*labels))
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some(item) = item else {
            self.ctl.pop();
            self.mode = Mode::Ret(Value::unit());
            return;
        };
        match self.matches(p, pat, &item, loc) {
            Ok(true) => self.push_prompt_run(body),
            Ok(false) => self.invalid("a prompt `for` pattern did not match", item.labels, loc),
            Err(e) => self.fail(e),
        }
    }

    // ---- unwinding ----

    #[allow(clippy::too_many_lines, reason = "one arm per kind of frame")]
    fn unwind(&mut self, p: &Prepared, mut s: Signal) {
        // An in-place update is made only when nothing can fail before its assignment.
        debug_assert!(
            self.retired.is_empty(),
            "an unwind between an in-place update and its assignment"
        );
        self.retired.clear();
        loop {
            let Some(k) = self.ctl.pop() else {
                match s {
                    Signal::Raise(e) => self.outcome = Some(Outcome::Raised(e)),
                    Signal::Return(v) => self.outcome = Some(Outcome::Returned(v)),
                    Signal::Break(_) | Signal::Continue => {
                        let e = raise(
                            &self.p,
                            Kind::Invalid,
                            "`break` or `continue` outside a loop",
                            Labels::NONE,
                            Loc::default(),
                        );
                        self.outcome = Some(Outcome::Raised(e));
                    }
                }
                self.mode = Mode::Done;
                return;
            };
            match k {
                K::Collect { vals, .. } | K::Assign { vals, .. } | K::Section { vals, .. } => {
                    vals.release(&mut self.credit);
                }
                // A simple callback's frames: what its nodes hold, then its call (`CallRet`).
                K::Fast(state) => {
                    self.credit
                        .give(crate::heap::cost::SLOT.saturating_mul(state.held));
                    self.pop_env();
                    self.depth = self.depth.saturating_sub(1);
                }
                K::Block { defers, .. } if !defers.is_empty() => {
                    return self.exit_scope(defers, Exit::Signal(s));
                }
                K::Defers { pending, exit } => {
                    // A `defer` block raised or jumped: the first error is kept, and the
                    // remaining defers still run.
                    let exit = match (exit, s) {
                        (Exit::Signal(Signal::Raise(first)), _) => {
                            Exit::Signal(Signal::Raise(first))
                        }
                        (_, s) => Exit::Signal(s),
                    };
                    self.ctl.push(K::Defers { pending, exit });
                    return self.next_defer();
                }
                K::Loop { node, iter, phase } => match s {
                    Signal::Break(v) => {
                        let value = if matches!(self.p.node(node).kind, PKind::Loop(_)) {
                            v
                        } else {
                            Value::unit()
                        };
                        self.mode = Mode::Ret(value);
                        return;
                    }
                    Signal::Continue => {
                        let loc = self.p.node(node).loc;
                        self.ctl.push(K::Loop { node, iter, phase });
                        return self.loop_next(p, loc);
                    }
                    other => return self.unwind_on(other),
                },
                K::CallRet => {
                    self.pop_env();
                    self.depth = self.depth.saturating_sub(1);
                    match s {
                        Signal::Return(v) => {
                            self.mode = Mode::Ret(v);
                            return;
                        }
                        Signal::Raise(e) => return self.unwind_on(Signal::Raise(e)),
                        Signal::Break(_) | Signal::Continue => {
                            let e = raise(
                                &self.p,
                                Kind::Invalid,
                                "`break` or `continue` crossed a call",
                                Labels::NONE,
                                Loc::default(),
                            );
                            return self.unwind_on(Signal::Raise(e));
                        }
                    }
                }
                K::Const(_) => {
                    self.pop_env();
                }
                K::Task {
                    task,
                    class,
                    n,
                    loc,
                } => {
                    if let Signal::Raise(e) = s {
                        if task.catches() && e.class == ErrClass::Catchable {
                            self.ctl.push(K::Task {
                                task,
                                class,
                                n,
                                loc,
                            });
                            return self.drive_task(p, Resume::Raised(e));
                        }
                        return self.unwind_on(Signal::Raise(e));
                    }
                }
                K::Try(node) => {
                    if let Signal::Raise(e) = s {
                        if e.class != ErrClass::Catchable {
                            return self.unwind_on(Signal::Raise(e));
                        }
                        let PKind::Try(_, catch) = &p.node(node).kind else {
                            return;
                        };
                        match catch {
                            PCatch::Bind(slot, body) => {
                                self.set(*slot, e.value);
                                self.mode = Mode::Eval(*body);
                            }
                            PCatch::Arms(_) => {
                                self.match_arm(p, node, e.value, 0, true, Labels::NONE);
                            }
                        }
                        return;
                    }
                }
                K::BranchRoot => {
                    let e = match s {
                        Signal::Raise(e) => e,
                        Signal::Return(_) | Signal::Break(_) | Signal::Continue => raise(
                            &self.p,
                            Kind::Invalid,
                            "`return`, `break` or `continue` cannot leave a concurrent branch",
                            Labels::NONE,
                            Loc::default(),
                        ),
                    };
                    self.outcome = Some(Outcome::Raised(e));
                    self.mode = Mode::Done;
                    return;
                }
                K::Join(_) => {}
                K::Produce { lookup, registered } => {
                    let e = match &s {
                        Signal::Raise(e) => e.clone(),
                        // A jump out of the producer's function fails it too.
                        _ => raise(
                            &self.p,
                            Kind::Invalid,
                            "a jump",
                            Labels::NONE,
                            Loc::default(),
                        ),
                    };
                    self.produce_failed(&lookup, registered, &e);
                }
                K::Retry(r) => {
                    if let Signal::Raise(e) = s {
                        return self.retry_raised(r, e);
                    }
                }
                K::StateInit { .. } => {
                    self.pop_env();
                }
                K::TimeoutScope { node, scope } => {
                    if let Signal::Raise(e) = &s
                        && e.class == ErrClass::Cancelled
                        && e.scope == scope.id
                    {
                        return self.timed_out(p, node);
                    }
                }
                K::FrameClose => {
                    if self.fence_holds() {
                        self.ctl.push(K::FrameClose);
                        self.mode = Mode::Unwind(s);
                        return;
                    }
                    let index = self.frames.index();
                    let outcome = match &s {
                        Signal::Raise(e) if e.class == ErrClass::Cancelled => {
                            FrameOutcome::Cancelled
                        }
                        Signal::Raise(_) => FrameOutcome::Raised,
                        _ => FrameOutcome::Returned,
                    };
                    // An error leaving an authored harness carries none of its text as
                    // trusted (stage 21).
                    let authored = self.p.is_authored(&self.frames.top().ctx.origin);
                    self.close_top(outcome);
                    let s = match s {
                        Signal::Raise(e) if authored => {
                            Signal::Raise(crate::error::from_authored(&self.p, e))
                        }
                        s => s,
                    };
                    return self.unwind_on(self.crossing(s, index));
                }
                K::PromptRoot => {
                    self.prompts.pop();
                }
                K::Open(o) => {
                    self.opening = self.opening.saturating_sub(1);
                    // An error raised while an authored harness's defaults or declared
                    // configuration are evaluated, before its frame opens, is rewritten as
                    // one leaving its frame would be (stage 21).
                    if self.p.is_authored(&self.p.harness_origin(o.func)) {
                        s = match s {
                            Signal::Raise(e) => {
                                Signal::Raise(crate::error::from_authored(&self.p, e))
                            }
                            other => other,
                        };
                    }
                }
                _ => {}
            }
        }
    }

    fn unwind_on(&mut self, s: Signal) {
        self.mode = Mode::Unwind(s);
    }

    // ---- frames (stage 10) ----

    /// Whether `v` holds a secret and the current frame's `sees` lacks `secrets`. A clear
    /// summary passes in O(1); a set one falls back to the leaf scan.
    fn refuses_secret(&self, v: &Value) -> bool {
        !self.frames.top().ctx.scope.sees.has(SeesItem::Secrets)
            && !v.quick().is_empty()
            && !v.scan().is_empty()
    }

    /// Whether anything a new frame received (its bound parameters, configuration values and
    /// settings) holds a secret its `sees` does not allow.
    fn frame_refuses(&self, values: &[Option<&Value>], settings: bool, params: bool) -> bool {
        if self.frames.top().ctx.scope.sees.has(SeesItem::Secrets) {
            return false;
        }
        let s = &self.frames.top().ctx.settings;
        let from_settings = settings
            && [
                &s.model,
                &s.effort,
                &s.thinking,
                &s.sampling,
                &s.system,
                &s.system_append,
                &s.title,
            ]
            .into_iter()
            .flatten()
            .any(|v| self.refuses_secret(v));
        let from_params = params
            && self
                .env_slots()
                .iter()
                .any(|slot| self.refuses_secret(&slot.value));
        from_settings || from_params || values.iter().flatten().any(|v| self.refuses_secret(v))
    }

    fn sees_refusal(&self, what: &str) -> RtError {
        raise(
            &self.p,
            Kind::Denied("sees"),
            &format!("{what} into a frame whose `sees` lacks `secrets`"),
            Labels::NONE,
            Loc::default(),
        )
    }

    /// A signal leaving the frame that was `index` (now closed): a `Budget` of that frame's
    /// own becomes catchable by its caller (chapter 03), and a secret the caller may not see
    /// is refused.
    fn crossing(&self, s: Signal, index: u32) -> Signal {
        match s {
            Signal::Raise(mut e) => {
                if e.class == ErrClass::Budget && e.scope == index && index > 0 {
                    e.class = ErrClass::Catchable;
                    e.scope = 0;
                }
                if e.class == ErrClass::Catchable && self.refuses_secret(&e.value) {
                    Signal::Raise(self.sees_refusal("an error carrying a secret crossed"))
                } else {
                    Signal::Raise(e)
                }
            }
            Signal::Return(v) if self.refuses_secret(&v) => {
                Signal::Raise(self.sees_refusal("a secret was returned"))
            }
            Signal::Break(v) if self.refuses_secret(&v) => {
                Signal::Raise(self.sees_refusal("a secret was carried out of a block"))
            }
            s => s,
        }
    }

    /// Opens a frame of `kind` with `request`, then runs `body` in it; a refusal raises in
    /// the caller's frame.
    fn open_frame(
        &mut self,
        kind: FrameKind,
        (request, settings): (Request, Settings),
        name: &Arc<str>,
        site: u32,
        loc: Loc,
        origin: crate::frame::FrameOrigin,
    ) -> bool {
        // The meets are charged for the work they do (bounded by the configuration's list
        // limits, chapter 07).
        let work = self.frames.open_work(&request);
        if let Err(e) = self.charge(work, loc) {
            self.fail(e);
            return false;
        }
        let gate = crate::frame::stack::AuthoredGate {
            authored: self.p.is_authored(&origin),
            task_entry: self.p.is_task_entry(&origin),
        };
        match self.frames.open(
            self.steps, kind, &request, settings, name, site, loc, origin, gate,
        ) {
            Ok(()) => {
                // An entry with `context: main` whose configuration sets `system` replaces
                // the main conversation's whole system prompt, and one that sets
                // `system_append` adds to the engine's own (the host applies either before
                // the turn's first model call there); with neither the engine keeps its own.
                // `system_append` anywhere else, or beside `system`, is refused (the checker
                // refuses it first, `C0046`; this holds whatever reaches here regardless).
                match self.main_system(kind) {
                    Ok(Some(m)) => self.frames.set_main_system(m),
                    Ok(None) => {}
                    Err(e) => {
                        self.frames.close(self.steps);
                        let e = raise(&self.p, e.0, &e.1, Labels::NONE, loc);
                        self.fail(e);
                        return false;
                    }
                }
                // The host checks the child against its own record of the parent.
                let Some(HostRef(host)) = self.host.clone() else {
                    return true;
                };
                let refused = match self.frames.below_top() {
                    Some(parent) => host.open_frame(parent, &self.frames.top().ctx).err(),
                    None => None,
                };
                let Some(e) = refused else {
                    return true;
                };
                self.frames.close(self.steps);
                let e = self.host_error(e, loc);
                self.fail(e);
                false
            }
            Err(o) => {
                let mut e = if o.refusal.depth {
                    raise(
                        &self.p,
                        Kind::Budget("depth"),
                        &o.refusal.message,
                        Labels::NONE,
                        loc,
                    )
                } else {
                    raise(
                        &self.p,
                        Kind::Denied("attenuation"),
                        &o.refusal.message,
                        Labels::NONE,
                        loc,
                    )
                };
                if o.refusal.depth {
                    e.scope = o.scope;
                }
                self.fail(e);
                false
            }
        }
    }

    /// What the just-opened top frame, of `kind`, does to the main conversation's system
    /// prompt: `system` replaces it and `system_append` adds to it, on an entry's own frame
    /// with `context: main` only. `Err` is the error kind and message to raise.
    fn main_system(
        &self,
        kind: FrameKind,
    ) -> Result<Option<crate::frame::MainSystem>, (Kind<'static>, String)> {
        let top = &self.frames.top().ctx;
        let entry_main =
            kind == FrameKind::Entry && top.scope.context == crate::frame::Context::Main;
        let s = &top.settings;
        // An authored frame that is not a `@task` entry never touches the main system prompt
        // (stage 21; `FrameStack::open` already refuses it `context: main`, so this holds
        // whatever reaches here).
        if (s.system_append.is_some() || (entry_main && s.system.is_some()))
            && self.p.is_authored(&top.origin)
            && !self.p.is_task_entry(&top.origin)
        {
            return Err((
                Kind::Denied("attenuation"),
                "an authored harness that is not a `@task` entry may not set the main \
                 conversation's system prompt"
                    .to_owned(),
            ));
        }
        let (v, append) = match (&s.system, &s.system_append) {
            (_, Some(_)) if !entry_main => {
                return Err((
                    Kind::Invalid,
                    "`system_append` is only for an entry's own frame with `context: main`"
                        .to_owned(),
                ));
            }
            (Some(_), Some(_)) => {
                return Err((
                    Kind::Invalid,
                    "`system` and `system_append` on one frame".to_owned(),
                ));
            }
            (None, Some(v)) => (v, true),
            (Some(v), None) if entry_main => (v, false),
            (_, None) => return Ok(None),
        };
        let text =
            crate::model::main_system(&self.p, v).map_err(|m| (Kind::Denied("secrecy"), m))?;
        Ok(Some(if append {
            crate::frame::MainSystem::Append(text)
        } else {
            crate::frame::MainSystem::Replace(text)
        }))
    }

    /// Reads a configuration value (`None`: nothing configured), or raises `Invalid`.
    fn config(&mut self, v: Option<&Value>, loc: Loc) -> Option<(Request, Settings)> {
        let Some(v) = v else {
            return Some((Request::default(), Settings::default()));
        };
        // Reading the lists is paid for before it is done (their length is bounded too).
        if let Err(e) = self.charge(crate::frame::config_work(v), loc) {
            self.fail(e);
            return None;
        }
        match crate::frame::read_config(&self.p, v) {
            Ok(c) => Some(c),
            Err(m) => {
                let e = raise(&self.p, Kind::Invalid, &m, v.labels, loc);
                self.fail(e);
                None
            }
        }
    }

    /// Opens a harness's frame (the declared configuration evaluated, when it has one) and
    /// runs its body.
    fn open_harness(&mut self, p: &Prepared, o: &Opening, declared: Option<&Value>) {
        let f = &p.funcs[o.func as usize];
        let Some((req, settings)) = self.config(declared, o.loc) else {
            return;
        };
        let Some((over, over_settings)) = self.config(o.overrides.as_ref(), o.loc) else {
            return;
        };
        let merged = (Request::merge(req, over), over_settings.over(&settings));
        let origin = match (o.kind, p.harness_origin(o.func)) {
            (
                FrameKind::Entry,
                crate::frame::FrameOrigin::Harness {
                    package,
                    entry_hash,
                    key,
                },
            ) => crate::frame::FrameOrigin::Entry {
                package,
                entry_hash,
                key,
            },
            (_, origin) => origin,
        };
        if !self.open_frame(o.kind, merged, &f.name, o.site, o.loc, origin) {
            return;
        }
        // Every parameter (given or defaulted), every configuration value and the settings
        // the frame inherited are what it receives: none may be a secret it may not see.
        if self.frame_refuses(&[declared, o.overrides.as_ref()], true, true) {
            self.close_top(FrameOutcome::Raised);
            let e = self.sees_refusal("a secret argument, setting or configuration value went");
            return self.fail(e);
        }
        self.ctl.push(K::FrameClose);
        self.mode = Mode::Eval(f.body);
    }

    /// Opens a `with` block's frame and runs its body.
    fn open_block(&mut self, p: &Prepared, node: NodeId, cfg: &Value) {
        let n = p.node(node);
        let PKind::With(_, body) = n.kind else {
            return self.invalid("a `with` frame on something else", Labels::NONE, n.loc);
        };
        let Some(config) = self.config(Some(cfg), n.loc) else {
            return;
        };
        let hash = p
            .hashes
            .get(n.loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let origin = crate::frame::FrameOrigin::Block {
            site: (hash, n.site),
        };
        if self.open_frame(
            FrameKind::Block,
            config,
            &Arc::from("with"),
            n.site,
            n.loc,
            origin,
        ) {
            if self.frame_refuses(&[Some(cfg)], true, false) {
                self.close_top(FrameOutcome::Raised);
                let e = self.sees_refusal("a secret setting or configuration value went");
                return self.fail(e);
            }
            self.ctl.push(K::FrameClose);
            self.mode = Mode::Eval(body);
        }
    }
}

/// The control built-ins the scheduler runs instead of a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    Par,
    Race,
    ParMap,
    ParMapSettled,
    Timeout,
}

fn control(name: &str) -> Option<Control> {
    Some(match name {
        "par" => Control::Par,
        "race" => Control::Race,
        "par_map" => Control::ParMap,
        "par_map_settled" => Control::ParMapSettled,
        "timeout" => Control::Timeout,
        _ => return None,
    })
}

/// A `limit:` argument: at least 1 (`Err` with its labels otherwise).
fn branch_limit(v: Option<Value>) -> Result<Option<u32>, Labels> {
    match v {
        None => Ok(None),
        Some(v) if v.is_none() => Ok(None),
        Some(v) => match v.as_int().and_then(|n| u32::try_from(n).ok()) {
            Some(n) if n >= 1 => Ok(Some(n)),
            _ => Err(v.labels),
        },
    }
}

/// Concurrent constructs, timeouts and what the scheduler needs (stage 11a).
impl Machine {
    /// A control built-in: `par([…])`, `race([…])`, `par_map`, `par_map_settled`, `timeout`.
    fn fork_call(
        &mut self,
        p: &Prepared,
        node: NodeId,
        c: Control,
        args: &[Option<Value>],
        loc: Loc,
    ) {
        let arg = |i: usize| args.get(i).cloned().flatten();
        match c {
            Control::Timeout => {
                let d = arg(0).unwrap_or_default();
                let Repr::Duration(us) = d.repr else {
                    return self.invalid("`timeout` takes a Duration", d.labels, loc);
                };
                let f = arg(1).unwrap_or_default();
                self.push_timeout(node, us);
                self.invoke(p, &f, CallArgs::none(), &[], loc);
            }
            Control::Par | Control::Race => {
                let fs = arg(0).unwrap_or_default();
                let Some(items) = fs.elements() else {
                    return self.invalid("a list of functions was expected", fs.labels, loc);
                };
                let lim = if c == Control::Par { arg(1) } else { None };
                let lim = match branch_limit(lim) {
                    Ok(l) => l,
                    Err(l) => return self.invalid("`limit` must be at least 1", l, loc),
                };
                if items.is_empty() {
                    if c == Control::Race {
                        return self.invalid("an empty race", fs.labels, loc);
                    }
                    self.mode = Mode::Ret(Value::new_list(List::empty()).with_labels(fs.labels));
                    return;
                }
                let kind = if c == Control::Par {
                    ForkKind::All
                } else {
                    ForkKind::Race
                };
                self.fork(node, kind, Branches::Thunks(items), lim, fs.labels, loc);
            }
            Control::ParMap | Control::ParMapSettled => {
                let xs = arg(0).unwrap_or_default();
                let Some(items) = xs.elements() else {
                    return self.invalid("`par_map` takes a list", xs.labels, loc);
                };
                let f = arg(1).unwrap_or_default();
                let lim = match branch_limit(arg(2)) {
                    Ok(l) => l.or(Some(4)),
                    Err(l) => return self.invalid("`limit` must be at least 1", l, loc),
                };
                // Reading an element adds the list's own labels.
                let own = xs.labels;
                let items: Vec<Value> = items.into_iter().map(|x| x.with_labels(own)).collect();
                if items.is_empty() {
                    self.mode = Mode::Ret(Value::new_list(List::empty()).with_labels(own));
                    return;
                }
                let kind = if c == Control::ParMap {
                    ForkKind::All
                } else {
                    ForkKind::Settled
                };
                self.fork(node, kind, Branches::Map { f, xs: items }, lim, own, loc);
            }
        }
    }

    /// Suspends for the scheduler to run `branches`.
    fn fork(
        &mut self,
        node: NodeId,
        kind: ForkKind,
        branches: Branches,
        limit: Option<u32>,
        own: Labels,
        loc: Loc,
    ) {
        if !self.frames.branch_within_bounds() {
            return self.invalid(
                "concurrent constructs nested too deeply for their branch paths to be recorded",
                own,
                loc,
            );
        }
        let count = match &branches {
            Branches::Nodes(xs) => xs.len(),
            Branches::Thunks(fs) => fs.len(),
            Branches::Map { xs, .. } => xs.len(),
        };
        let site = self.p.node(node).site;
        let occurrence = self.frames.next_occ(site);
        let info = ForkInfo {
            kind,
            count: u32::try_from(count).unwrap_or(u32::MAX),
            limit,
            site,
            occurrence,
            frame: self.frames.top().ctx.clone(),
            loc,
        };
        self.ctl.push(K::Join(Box::new(ForkState {
            info: info.clone(),
            node,
            branches,
            own,
            fold: None,
        })));
        self.mode = Mode::Fork(info);
    }

    /// Suspends for the scheduler to run a `par_fold`: `f` over `xs` as branches, and `step`
    /// in a machine of its own ([`Machine::spawn_step`]).
    #[allow(clippy::too_many_arguments, reason = "a fold's parts")]
    fn fork_fold(
        &mut self,
        node: NodeId,
        f: Value,
        xs: Vec<Value>,
        limit: Option<u32>,
        own: Labels,
        loc: Loc,
        init: Value,
        step: Value,
        completion: bool,
    ) {
        self.fork(
            node,
            ForkKind::Fold { completion },
            Branches::Map { f, xs },
            limit,
            own,
            loc,
        );
        if let Some(K::Join(fs)) = self.ctl.last_mut() {
            fs.fold = Some(FoldState { step, init });
        }
    }

    /// Branch `idx` of the construct this machine waits for, as a machine of its own: the
    /// same program, heap ledger, frames (with the branch element on its path), locals (which
    /// it may read but not assign) and limits, and its own step count.
    #[must_use]
    pub fn spawn(&self, idx: u32) -> Option<Machine> {
        let Some(K::Join(fs)) = self.ctl.last() else {
            return None;
        };
        let i = idx as usize;
        let frames = self.frames.child(fs.info.site, fs.info.occurrence, idx);
        let mut m = self.spawn_with(frames);
        let loc = fs.info.loc;
        let p: &Prepared = &self.p;
        match &fs.branches {
            Branches::Nodes(xs) => m.mode = Mode::Eval(*xs.get(i)?),
            Branches::Thunks(fs) => m.invoke(p, fs.get(i)?, CallArgs::none(), &[], loc),
            Branches::Map { f, xs } => m.invoke(p, f, CallArgs::one(xs.get(i)?.clone()), &[], loc),
        }
        Some(m)
    }

    /// A machine for a branch (or a fold's step) with these frames.
    fn spawn_with(&self, frames: FrameStack) -> Machine {
        Machine {
            p: Arc::clone(&self.p),
            ctl: vec![K::BranchRoot],
            slots: self.env_slots().to_vec(),
            bases: vec![0],
            base: 0,
            mode: Mode::Done,
            consts: self.consts.clone(),
            prompts: Vec::new(),
            heap: self.heap.clone(),
            limits: self.limits,
            steps: 0,
            next_checkpoint: CHECKPOINT,
            depth: self.depth,
            level: self.level + 1,
            yield_due: false,
            cancel: self.cancel.clone(),
            outcome: None,
            pending: None,
            frames,
            pending_override: None,
            site_hint: 0,
            node_hint: 0,
            opening: 0,
            offload: self.offload.clone(),
            credit: Credit::new(self.p.fast_paths()),
            fast_count: 0,
            retired: Retired::default(),
            in_place_count: 0,
            fast_stack: Vec::new(),
            fast_labels: Vec::new(),
            re_cache: ReCache::default(),
            effects: 0,
            host: self.host.clone(),
            fence: self.fence.clone(),
            fenced: None,
            cancel_seen: false,
            next_scope: 1,
            step_cap: None,
            start: None,
            shared: Arc::clone(&self.shared),
            notes: Vec::new(),
            convs: Vec::new(),
            #[cfg(debug_assertions)]
            work_log: Vec::new(),
        }
    }

    /// Answers the construct this machine waits for. `branch_steps` are the steps its
    /// branches were charged (already debited on the ledgers by them).
    pub fn join(&mut self, joined: Joined, branch_steps: u64) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        self.steps = self.steps.saturating_add(branch_steps);
        self.frames.absorb(self.steps, branch_steps);
        if self.steps >= self.next_checkpoint {
            self.yield_due = true;
            self.next_checkpoint = (self.steps / CHECKPOINT + 1) * CHECKPOINT;
        }
        let Some(K::Join(fs)) = self.ctl.pop() else {
            return self.invalid(
                "no construct waits for its branches",
                Labels::NONE,
                Loc::default(),
            );
        };
        let ForkState {
            info, node, own, ..
        } = *fs;
        let loc = info.loc;
        let result = match joined {
            Joined::Failed(e) => Err(e),
            Joined::Won(v) => Ok(v),
            Joined::Values(vals) => {
                if matches!(self.p.node(node).kind, PKind::Par(_)) {
                    return self.finish(p, node, vals);
                }
                self.branch_list(vals, own, loc)
            }
            Joined::Settled(rs) => {
                let mut items = Vec::with_capacity(rs.len());
                let mut out = Ok(());
                for r in rs {
                    let (ok, v) = match r {
                        Ok(v) => (true, v),
                        Err(e) => (false, e.value),
                    };
                    match crate::builtins::result_variant(&self.p, &self.heap, ok, v, loc) {
                        Ok(v) => items.push(v),
                        Err(e) => {
                            out = Err(e);
                            break;
                        }
                    }
                }
                out.and_then(|()| self.branch_list(items, own, loc))
            }
        };
        match result {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(e) => self.fail(e),
        }
    }

    fn branch_list(&self, vals: Vec<Value>, own: Labels, loc: Loc) -> Result<Value, RtError> {
        List::from_vec(&self.heap, vals)
            .map(|l| Value::new_list(l).with_labels(own))
            .map_err(|f| fault(&self.p, f, own, loc))
    }

    /// Delivers the scheduler's cancellation of this branch (`scope` 0), or of its timeout
    /// scope `scope`, at the point it is suspended: an effect it awaits is answered
    /// `Cancelled`, a construct it waits for is failed with it, and anything else unwinds
    /// with it. `defer` blocks then run, and observe it.
    pub fn cancel_branch(&mut self, scope: u32) {
        if self.outcome.is_some() {
            return;
        }
        if scope == 0 {
            if self.cancel_seen {
                return;
            }
            self.cancel_seen = true;
        }
        let mut e = raise(
            &self.p,
            Kind::Cancelled,
            if scope == 0 {
                "the branch was cancelled"
            } else {
                "the timeout elapsed"
            },
            Labels::NONE,
            Loc::default(),
        );
        e.scope = scope;
        match self.ctl.last() {
            Some(K::Effect) => self.resume_effect(Err(e)),
            Some(K::Join(_)) => self.join(Joined::Failed(e), 0),
            _ => self.mode = Mode::Unwind(Signal::Raise(e)),
        }
    }

    /// The timeout scopes active in this machine, outermost first.
    #[must_use]
    pub fn timeouts(&self) -> Vec<TimeoutScope> {
        self.ctl
            .iter()
            .filter_map(|k| match k {
                K::TimeoutScope { scope, .. } => Some(*scope),
                _ => None,
            })
            .collect()
    }

    /// The effects made so far.
    #[must_use]
    pub fn effects(&self) -> u64 {
        self.effects
    }

    /// The top frame's branch path (`c12#0.b2/c30#1.b0`; empty outside concurrent branches).
    #[must_use]
    pub fn branch_path(&self) -> String {
        self.frames.branch_path()
    }

    /// The session's frame's ledger node (the turn's).
    pub(crate) fn session_node(&self) -> LedgerNode {
        self.frames.session_node()
    }

    /// The path of the open frame whose ledger node is `node`.
    pub(crate) fn path_of(&self, node: LedgerNode) -> Option<Arc<str>> {
        self.frames.path_of(node)
    }

    /// The ledger nodes of the frames open in this machine.
    pub(crate) fn open_nodes(&self) -> Vec<LedgerNode> {
        self.frames.nodes()
    }

    /// In replay: the branch stops at `steps`, its recorded total, with `Budget { which:
    /// steps }` if it would pass it (chapter 01: a replay raises at the recorded steps
    /// exhaustion, whatever its siblings spent meanwhile; a branch that completed never
    /// reaches its cap).
    pub(crate) fn cap_steps(&mut self, steps: u64) {
        self.step_cap = Some(steps);
    }

    /// In replay: each frame opens with the room the recording had (`rooms`, by its path).
    pub(crate) fn set_rooms(&mut self, rooms: crate::frame::stack::Rooms) {
        self.frames.set_rooms(rooms);
    }

    /// Frames open and close through `host` (the scheduler's guarded host), which checks
    /// each against its own record of the parent.
    pub(crate) fn set_host(&mut self, host: Arc<dyn Host>) {
        self.host = Some(HostRef(host));
    }

    /// The outstanding drains a frame close must wait for.
    pub(crate) fn set_fence(&mut self, fence: Arc<Fence>) {
        self.fence = Some(fence);
    }

    fn push_timeout(&mut self, node: NodeId, micros: i64) {
        let id = self.next_scope;
        self.next_scope = self.next_scope.saturating_add(1);
        self.ctl.push(K::TimeoutScope {
            node,
            scope: TimeoutScope {
                id,
                micros: micros.max(0),
                frame: self.frames.top().ctx.node,
            },
        });
    }

    fn enter_timeout(&mut self, p: &Prepared, node: NodeId, d: &Value) {
        let pn = p.node(node);
        let (Repr::Duration(us), PKind::Timeout(_, body, _)) = (&d.repr, &pn.kind) else {
            return self.invalid("`with timeout` takes a Duration", d.labels, pn.loc);
        };
        self.push_timeout(node, *us);
        self.mode = Mode::Eval(*body);
    }

    /// A timeout scope was fired: its `else` block, or `Timeout`.
    fn timed_out(&mut self, p: &Prepared, node: NodeId) {
        let pn = p.node(node);
        if let PKind::Timeout(_, _, Some(e)) = pn.kind {
            self.mode = Mode::Eval(e);
            return;
        }
        let e = raise(
            p,
            Kind::Timeout,
            "the timeout elapsed",
            Labels::NONE,
            pn.loc,
        );
        self.fail(e);
    }

    /// Whether the fence holds the top frame's close (it owns outstanding drains); `run`
    /// then reports [`Suspend::Fence`].
    fn fence_holds(&mut self) -> bool {
        let node = self.frames.top().ctx.node;
        if self.fence.as_ref().is_some_and(|f| f.holds(node)) {
            self.fenced = Some(node);
            return true;
        }
        false
    }

    /// Closes the top frame, telling the host.
    fn close_top(&mut self, outcome: FrameOutcome) {
        if let Some(HostRef(h)) = &self.host {
            h.close_frame(&self.frames.top().ctx, outcome);
        }
        let path = Arc::clone(&self.frames.top().ctx.path);
        if self.frames.close(self.steps).is_some() {
            self.notes.push(crate::control::Note::FrameClosed(path));
        }
    }

    /// The error a host's answer raises.
    pub(crate) fn host_error(&self, e: crate::host::HostError, loc: Loc) -> RtError {
        use crate::host::HostError as H;
        let p = &self.p;
        match e {
            H::Denied { by, message } => {
                raise(p, Kind::Denied(by.name()), &message, Labels::NONE, loc)
            }
            H::ToolFailed { message, data } => raise_with(
                p,
                Kind::ToolFailed,
                Value::text(&message.value).with_labels(message.labels),
                Some(data),
                loc,
            ),
            H::ModelFailed { message } => raise_with(
                p,
                Kind::ModelFailed,
                Value::text(&message.value).with_labels(message.labels),
                None,
                loc,
            ),
            H::Timeout { message } => raise(p, Kind::Timeout, &message, Labels::NONE, loc),
            H::NotFound { message } => raise(p, Kind::NotFound, &message, Labels::NONE, loc),
            H::Unsupported { message } => raise(p, Kind::Unsupported, &message, Labels::NONE, loc),
            H::Invalid { message } => raise(p, Kind::Invalid, &message, Labels::NONE, loc),
            H::RateLimited { message } => raise(p, Kind::RateLimited, &message, Labels::NONE, loc),
            H::Cancelled(o) => raise(
                p,
                Kind::Cancelled,
                &format!("the call was cancelled ({})", o.name()),
                Labels::NONE,
                loc,
            ),
        }
    }

    /// `Budget { which }` for a refusal by `node`'s ledger: catchable once it leaves the frame
    /// whose cap it was.
    pub(crate) fn budget_error(
        &self,
        which: crate::frame::BudgetKind,
        node: LedgerNode,
        loc: Loc,
    ) -> RtError {
        let mut e = raise(
            &self.p,
            Kind::Budget(which.name()),
            &format!("the `{}` budget ran out", which.name()),
            Labels::NONE,
            loc,
        );
        e.scope = self.frames.index_of(node);
        e
    }

    /// A `Replay` divergence (never catchable).
    pub(crate) fn replay_error(&self, message: &str, loc: Loc) -> RtError {
        raise(&self.p, Kind::Replay, message, Labels::NONE, loc)
    }
}

/// The value of a `Unary` node.
fn unary_value(p: &Prepared, op: UnOp, v: &Value, loc: Loc) -> Result<Value, RtError> {
    let labels = v.labels;
    let r = match (op, &v.repr) {
        (UnOp::Not, Repr::Bool(b)) => Some(Value::bool(!b)),
        (UnOp::Neg, Repr::Int(i)) => i.checked_neg().map(Value::int),
        (UnOp::Neg, Repr::Float(f)) => Some(Value::float(-f)),
        (UnOp::Neg, Repr::Duration(d)) => d.checked_neg().map(Value::duration),
        (UnOp::Neg, Repr::Money(m)) => m.checked_neg().map(Value::money),
        _ => None,
    };
    r.map(|r| r.with_labels(labels))
        .ok_or_else(|| raise(p, Kind::Invalid, "negation overflowed", labels, loc))
}

/// The value of a `Field` node: a record's field (a missing optional field is `none`, with the
/// record's labels).
fn field_value(p: &Prepared, v: &Value, name: &str, loc: Loc) -> Result<Value, RtError> {
    match &v.repr {
        Repr::Record(_) | Repr::Computed(_) | Repr::Quote(_) => Ok(v
            .field(name)
            .unwrap_or_else(|| Value::none().with_labels(v.labels))),
        _ => Err(raise(
            p,
            Kind::Invalid,
            "a field read on something that is not a record",
            v.labels,
            loc,
        )),
    }
}

/// `and`, `or` and `??`, which evaluate their right side only when the left one does not decide.
#[derive(Clone, Copy)]
enum Short {
    And,
    Or,
    Coalesce,
}

impl Short {
    /// Whether the left side `v` is the value (the walk's `K::And`, `K::Or` and `K::Coalesce`,
    /// and the direct evaluation of simple callbacks).
    fn decides(self, v: &Value) -> bool {
        match self {
            Short::And => v.as_bool() == Some(false),
            Short::Or => v.as_bool() == Some(true),
            Short::Coalesce => !v.is_none(),
        }
    }
}

/// A `for` loop's pattern of two parts, each a binding or `_`, and its body.
#[derive(Clone, Copy)]
struct Pair {
    key: PatId,
    value: PatId,
    body: NodeId,
}

/// The pattern of the `for` loop `pn` when it binds a map entry without needing the tuple,
/// with the fast paths on: a tuple pattern of two bindings or `_`.
fn pair_pattern(p: &Prepared, pn: &crate::prepare::PNode) -> Option<Pair> {
    if !p.fast_paths() {
        return None;
    }
    let PKind::For(pat, _, body) = pn.kind else {
        return None;
    };
    let PPat::Tuple(parts) = p.pats.get(pat as usize)? else {
        return None;
    };
    let plain = |q: &PatId| {
        matches!(
            p.pats.get(*q as usize),
            Some(PPat::Wild | PPat::Bind(_, None))
        )
    };
    match &**parts {
        [key, value] if plain(key) && plain(value) => Some(Pair {
            key: *key,
            value: *value,
            body,
        }),
        _ => None,
    }
}

fn arm_of(p: &Prepared, node: NodeId, arm: u32, catch: bool) -> Option<&crate::prepare::PArm> {
    match &p.node(node).kind {
        PKind::Match(_, arms) if !catch => arms.get(arm as usize),
        PKind::Try(_, PCatch::Arms(arms)) if catch => arms.get(arm as usize),
        _ => None,
    }
}

/// The arguments in parameter order (`None` for a default) from those written: up to three
/// inline.
fn arrange(order: &[ArgFrom], written: Vec<Value>) -> CallArgs {
    let mut written: Vec<Option<Value>> = written.into_iter().map(Some).collect();
    let mut take = |o: &ArgFrom| match o {
        ArgFrom::Written(i) => written.get_mut(*i as usize).and_then(Option::take),
        ArgFrom::Default => None,
    };
    match order {
        [] => CallArgs::none(),
        [a] => CallArgs::Inline([take(a), None, None], 1),
        [a, b] => {
            let a = take(a);
            CallArgs::Inline([a, take(b), None], 2)
        }
        [a, b, c] => {
            let a = take(a);
            let b = take(b);
            CallArgs::Inline([a, b, take(c)], 3)
        }
        _ => CallArgs::Spilled(order.iter().map(take).collect()),
    }
}
