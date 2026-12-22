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
//!
//! **Layout.** This file holds the [`Machine`] state; the walk is split by responsibility into
//! the modules below, each an `impl Machine` block. The core dispatches stay one place each:
//! [`Machine::run`] (`lifecycle`) on the machine's mode, [`Machine::eval`] (`eval`) on the kind
//! of node, [`Machine::finish`] (`finish`) on the kind of node whose children are gathered,
//! [`Machine::ret`] (`ret`) on the kind of continuation frame, and [`Machine::unwind`]
//! (`unwind`) on the kind of frame a signal reaches. Their arms of more than a few lines are
//! named methods beside them. `state` holds the private types of the walk (`K`, `Mode`, the credit),
//! `types` the public ones, and `helpers` the free functions the walk shares. The rest of the
//! walk, by responsibility: `env` (accounting, locals), `pattern`, `call`, `builtin` (running
//! and paying for built-ins), `task` (resumable built-in tasks), `assign`, `branch` (loops,
//! short-circuit operators, match arms), `dispatch` (calls and effect requests), `prompt`,
//! `frame` (host frames and `with` blocks) and `fork` (concurrent constructs and timeouts).
//! The built-ins the machine answers itself: `control` (their dispatch and shared types),
//! `random`, `clock`, `retry`, `cache`, `package_state`, `fold` and `conversation`. The
//! direct evaluation of simple callbacks lives in `fast`, and the in-place update of a
//! collection a built-in is about to replace in `inplace`.

use std::sync::Arc;

use crate::builtins::{CallArgs, ReCache};
use crate::fork::Fence;
use crate::frame::NodeId as LedgerNode;
use crate::frame::stack::FrameStack;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::Retired;
use crate::pool::PoolSession;
use crate::prepare::{NodeId, Prepared};
use crate::value::{Section, Value};

mod assign;
mod branch;
mod builtin;
mod cache;
mod call;
mod clock;
mod control;
mod conversation;
mod dispatch;
mod env;
mod eval;
mod fast;
mod finish;
mod fold;
mod fork;
mod frame;
mod helpers;
mod inplace;
mod lifecycle;
mod package_state;
mod pattern;
mod prompt;
mod random;
mod ret;
mod retry;
mod state;
mod task;
mod types;
mod unwind;

pub(crate) use control::{Reading, record};
pub use state::BuiltinWork;
pub(crate) use state::Credit;
use state::{HostRef, K, Mode, Slot};
pub use types::{CHECKPOINT, CancelToken, Cancelled, EffectRequest, Limits, Outcome, Suspend};
pub(crate) use types::{Cx, fault_pub};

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
    resuming: bool,
    consts: Vec<Option<Value>>,
    pub(crate) overlay_pin: Option<crate::overlay::Pin>,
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
    /// The program declares Ratio tools (R-HL/S1) and the host does not offer their schemas
    /// beside the engine's ([`crate::host::Host::offers_ratio_tools`]).
    RatioTools,
    /// The selected overlay does not belong to the entry's prepared closure.
    OverlayMismatch,
    /// The overlay's runtime data does not fit the execution heap limit.
    OverlayTooLarge,
    /// The program uses typed subagent reports and the host cannot collect them.
    TypedAgentReports,
}

impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            StartError::NotCallable => "the entry is not a function the core interpreter can run",
            StartError::Arguments => "the arguments do not fit the entry's parameters",
            StartError::OverlayMismatch => "the overlay does not match the prepared entry closure",
            StartError::OverlayTooLarge => "the overlay does not fit the execution heap limit",
            StartError::TypedAgentReports => concat!(
                "the program uses typed subagent reports, which the host does not offer ",
                "(HOST_API_VERSION 9)",
            ),
            StartError::RatioTools => {
                "the program declares Ratio tools, and the host does not offer their schemas \
                 beside the engine's tools (HOST_API_VERSION 7)"
            }
        })
    }
}

impl std::error::Error for StartError {}
