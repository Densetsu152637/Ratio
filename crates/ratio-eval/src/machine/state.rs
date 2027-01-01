//! The machine's private state: slots, signals, credit, continuation frames (`K`) and modes.

use std::sync::Arc;

use ratio_ir::Loc;

use super::control::{Retry, StateOp};
use super::fast::FastState;
use super::fold::FoldState;
use super::types::{CancelToken, Cx, EffectRequest};
use crate::builtins::{Builtin, CallArgs, Class, Compiled, PureFn, Resume, Task};
use crate::error::RtError;
use crate::fork::{ForkInfo, TimeoutScope};
use crate::frame::FrameKind;
use crate::heap::{Charge, Heap};
use crate::host::Host;
use crate::labels::Labels;
use crate::plist::Cursor;
use crate::pmap::MapCursor;
use crate::pool::JobHandle;
use crate::prepare::{NodeId, PatId, Prepared};
use crate::value::{Fault, Repr, Value};

#[derive(Clone, Debug, Default)]
pub(super) struct Slot {
    pub(super) value: Value,
    /// The branch level the slot was bound at (for the branch restriction on `var`s).
    pub(super) level: u32,
}

impl Default for Value {
    fn default() -> Self {
        Value::unit()
    }
}

#[derive(Debug)]
pub(super) enum Signal {
    Raise(RtError),
    Break(Value),
    Continue,
    Return(Value),
}

#[derive(Debug)]
pub(super) enum Exit {
    Value(Value),
    Signal(Signal),
}

#[derive(Debug)]
pub(super) enum Iter {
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
pub(super) enum Phase {
    Cond,
    Body,
}

/// The values a frame has gathered so far (a node's children, a section's values, an
/// assignment's indexes), charged to the heap a slot each as they arrive (from the machine's
/// [`Credit`]) and given back when the frame is done: a program's own nesting cannot hold
/// memory the ledger does not see.
#[derive(Debug)]
pub(super) struct Held {
    pub(super) vals: Vec<Value>,
}

impl Held {
    pub(super) fn new() -> Held {
        Held { vals: Vec::new() }
    }

    pub(super) fn push(&mut self, credit: &mut Credit, heap: &Heap, v: Value) -> Result<(), Fault> {
        credit.take(heap, crate::heap::cost::SLOT)?;
        self.vals.push(v);
        Ok(())
    }

    pub(super) fn len(&self) -> usize {
        self.vals.len()
    }

    /// The values, their slots given back.
    pub(super) fn into_vals(self, credit: &mut Credit) -> Vec<Value> {
        credit.give(slots_of(self.vals.len()));
        self.vals
    }

    /// Drops the values, giving their slots back.
    pub(super) fn release(self, credit: &mut Credit) {
        credit.give(slots_of(self.vals.len()));
    }
}

/// The heap charge of `n` gathered values.
pub(super) fn slots_of(n: usize) -> u64 {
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
    pub(super) charge: Charge,
    pub(super) used: u64,
    pub(super) chunk: u64,
    pub(super) slack: u64,
}

impl Credit {
    pub(super) fn new(fast: bool) -> Credit {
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
    pub(super) fn take(&mut self, heap: &Heap, bytes: u64) -> Result<(), Fault> {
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
    pub(super) fn covers(&self, bytes: u64) -> bool {
        self.used.saturating_add(bytes) <= self.charge.bytes()
    }

    /// Gives `bytes` back; the ledger gets back what lies unused beyond the slack.
    pub(super) fn give(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
        if self.charge.bytes().saturating_sub(self.used) > self.slack {
            self.charge
                .shrink_to(self.used + self.slack.min(self.chunk));
        }
    }

    /// Gives the ledger back everything not in use.
    pub(super) fn settle(&mut self) {
        self.charge.shrink_to(self.used);
    }

    /// Forgets what was in use (the stack was cleared) and gives everything back.
    pub(super) fn reset(&mut self) {
        self.used = 0;
        self.settle();
    }
}

/// A continuation frame: what to do with the value the walk returns next.
#[derive(Debug)]
pub(super) enum K {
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
    PromptRoot {
        trusted: bool,
    },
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
pub(super) struct HostRef(pub(super) Arc<dyn Host>);

impl std::fmt::Debug for HostRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Host")
    }
}

/// A construct's branches, kept by the machine that waits for them.
#[derive(Debug)]
pub(crate) struct ForkState {
    pub(super) info: ForkInfo,
    /// The construct's node (a `par`/`race` block, or the built-in's effect node).
    pub(super) node: NodeId,
    pub(super) branches: Branches,
    /// The labels of the list the branches came from (they shape the result).
    pub(super) own: Labels,
    /// A `par_fold`'s step and initial accumulator.
    pub(super) fold: Option<FoldState>,
}

#[derive(Debug)]
pub(super) enum Branches {
    /// `par { … }` and `race { … }`: expressions.
    Nodes(Vec<NodeId>),
    /// `par([…])`, `race([…])`: functions called without arguments.
    Thunks(Vec<Value>),
    /// `par_map`, `par_map_settled`: a function called on each element.
    Map { f: Value, xs: Vec<Value> },
}

/// What opening a harness frame needs, kept from the call.
#[derive(Debug)]
pub(super) struct Opening {
    pub(super) func: u32,
    pub(super) kind: FrameKind,
    pub(super) loc: Loc,
    pub(super) site: u32,
    pub(super) overrides: Option<Value>,
    /// A turn's original argument, held out of configuration evaluation until the entry
    /// frame grants attachment visibility.
    pub(super) turn: Option<Value>,
}

#[derive(Debug)]
pub(super) enum Mode {
    Eval(NodeId),
    Ret(Value),
    /// Verified input for the task parked on top of the stack.
    ResumeTask(Resume),
    Unwind(Signal),
    Effect(EffectRequest),
    /// Waiting for a built-in on the pool.
    Wait(Box<Waiting>),
    /// A concurrent construct for the scheduler.
    Fork(ForkInfo),
    /// A stage 11b request for the scheduler.
    Control(crate::control::ControlReq),
    /// A frame awaiting the resume barrier.
    FrameOpen(String, Box<super::frame::FrameOpening>),
    /// A frame released by the scheduler after the barrier.
    OpenFrame(Box<super::frame::FrameOpening>),
    /// A simple callback evaluated directly continues ([`K::Fast`]).
    Fast,
    Done,
}

/// What a built-in call paid before running ([`Machine::pay_builtin`]).
#[derive(Debug)]
pub(super) struct Paid {
    pub(super) regex: Option<Arc<Compiled>>,
    /// The size its `linear` output part is measured from.
    pub(super) n: u64,
    pub(super) pre: u64,
    pub(super) scratch: Charge,
}

/// A built-in running on the pool, and what its return still needs charged.
#[derive(Debug)]
pub(super) struct Waiting {
    pub(super) job: JobHandle<Ran>,
    pub(super) builtin: Builtin,
    pub(super) n: u64,
    pub(super) pre: u64,
    pub(super) loc: Loc,
}

/// What a pure built-in's body produced, inline or on the pool.
#[derive(Debug)]
pub(crate) struct Ran {
    pub(super) result: Result<Value, RtError>,
    pub(super) debit: u64,
    pub(super) work: u64,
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
pub(super) fn output_part(n: u64, m: u64) -> u64 {
    n.saturating_add(m).div_ceil(64) - n.div_ceil(64)
}

/// Runs a pure built-in's body.
#[allow(
    clippy::too_many_arguments,
    reason = "everything the body's context holds"
)]
pub(super) fn run_pure(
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
pub(super) fn large(v: &Value, t: crate::pool::Thresholds) -> bool {
    match &v.repr {
        Repr::Str(s) => s.as_str().len() as u64 >= t.text_bytes,
        Repr::List(l) => l.len() >= t.elements,
        Repr::Map(m) => m.len() >= t.elements,
        Repr::Json(_) => v.weight() >= t.elements,
        _ => false,
    }
}
