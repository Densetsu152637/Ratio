//! The public types of the evaluator: limits, cancellation, outcomes, suspensions and the
//! built-in call context.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::Waker;

use ratio_ir::Loc;

use crate::builtins::Compiled;
use crate::error::{Kind, RtError, raise};
use crate::fork::ForkInfo;
use crate::frame::{FrameCtx, NodeId as LedgerNode};
use crate::heap::Heap;
use crate::host::EffectKey;
use crate::labels::Labels;
use crate::pool::Waiter;
use crate::prepare::Prepared;
use crate::value::{Fault, Value};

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
    pub(super) flag: AtomicBool,
    pub(super) wakers: Mutex<Vec<Waker>>,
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
    /// The Ratio tools a `model.chat` offers (R-HL/S1); empty for every other effect.
    pub ratio_tools: Vec<crate::host::RatioTool>,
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
    /// A frame missing from the replay prefix. Once live, call
    /// [`Machine::resume_frame_open`] and run the machine again.
    FrameOpen(String),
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

pub(super) fn fault(p: &Prepared, f: Fault, labels: Labels, loc: Loc) -> RtError {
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
