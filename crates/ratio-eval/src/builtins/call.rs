//! How a callback-taking built-in is called, resumed and stepped.

use std::fmt::Debug;

use crate::error::RtError;
use crate::machine::Cx;
use crate::value::Value;

/// What a callback-taking built-in is told when it resumes.
#[derive(Debug)]
pub(crate) enum Resume {
    /// The first resumption: the task starts.
    Start,
    /// The callback returned this value.
    Value(Value),
    /// A private refinement begin was verified against the host journal.
    RefinementBegan(Box<crate::commitments::refinement::VerifiedBegin>),
    /// The callback raised (only for tasks that catch).
    Raised(RtError),
    /// The steps a [`TaskStep::Charge`] asked for were debited, or a [`TaskStep::Fit`]'s
    /// decision was recorded (live) or found equal to the tape's (replay).
    Charged,
}

/// A call's arguments in parameter order (`None` for a default): up to three held inline, so a
/// callback's or a short call's arguments need no allocation, and more in a vector.
#[derive(Debug)]
pub(crate) enum CallArgs {
    /// Up to three arguments held inline, with how many are set.
    Inline([Option<Value>; 3], u8),
    /// More than three arguments, in a vector.
    Spilled(Vec<Option<Value>>),
}

impl CallArgs {
    /// No arguments.
    pub(crate) const fn none() -> CallArgs {
        CallArgs::Inline([None, None, None], 0)
    }

    /// One argument.
    pub(crate) fn one(a: Value) -> CallArgs {
        CallArgs::Inline([Some(a), None, None], 1)
    }

    /// Two arguments.
    pub(crate) fn two(a: Value, b: Value) -> CallArgs {
        CallArgs::Inline([Some(a), Some(b), None], 2)
    }

    /// The arguments as a vector (for an effect's request).
    pub(crate) fn into_vec(self) -> Vec<Option<Value>> {
        match self {
            CallArgs::Inline(vals, n) => vals.into_iter().take(usize::from(n)).collect(),
            CallArgs::Spilled(v) => v,
        }
    }
}

impl From<Vec<Option<Value>>> for CallArgs {
    fn from(v: Vec<Option<Value>>) -> CallArgs {
        if v.len() > 3 {
            return CallArgs::Spilled(v);
        }
        let n = u8::try_from(v.len()).unwrap_or(3);
        let mut it = v.into_iter();
        CallArgs::Inline(
            [
                it.next().flatten(),
                it.next().flatten(),
                it.next().flatten(),
            ],
            n,
        )
    }
}

impl From<Vec<Value>> for CallArgs {
    fn from(v: Vec<Value>) -> CallArgs {
        if v.len() > 3 {
            return CallArgs::Spilled(v.into_iter().map(Some).collect());
        }
        let n = u8::try_from(v.len()).unwrap_or(3);
        let mut it = v.into_iter();
        CallArgs::Inline([it.next(), it.next(), it.next()], n)
    }
}

impl std::ops::Deref for CallArgs {
    type Target = [Option<Value>];

    fn deref(&self) -> &[Option<Value>] {
        match self {
            CallArgs::Inline(vals, n) => &vals[..usize::from(*n)],
            CallArgs::Spilled(v) => v,
        }
    }
}

impl std::ops::DerefMut for CallArgs {
    fn deref_mut(&mut self) -> &mut [Option<Value>] {
        match self {
            CallArgs::Inline(vals, n) => &mut vals[..usize::from(*n)],
            CallArgs::Spilled(v) => v,
        }
    }
}

/// What a callback-taking built-in asks for next.
#[derive(Debug)]
pub(crate) enum TaskStep {
    /// Call a function value with these arguments and resume with its result.
    Call(Value, Vec<Value>),
    /// [`TaskStep::Call`] with the arguments inline (the walks of `list` and `map`).
    Invoke(Value, CallArgs),
    /// The task is finished: this is the built-in's result.
    Done(Value),
    /// Debit these steps (a charge known only once the callbacks have run), then resume with
    /// [`Resume::Charged`].
    Charge(u64),
    /// Make a model call, an effect of the built-in's own (stage 12), and resume with its
    /// answer.
    Model(Box<crate::model::Effect>),
    /// Make a plain host call, an effect as the program would make it by writing the call
    /// (`model.chat` and `tools.dispatch_all` for `model.loop`), at the task's call site, and
    /// resume with its answer.
    Host(Box<HostStep>),
    /// Run another interpreter task and resume with its result under the same frame.
    Subtask(Box<dyn Task>),
    /// Start a concurrent construct (stage 12) and resume with its result.
    Fork(Box<crate::model::Fork>),
    /// The `fit` decision of a `model.fit` (slice C): recorded on the tape live, compared with
    /// the tape's in replay; the task resumes with [`Resume::Charged`] once it agrees.
    Fit(Box<FitStep>),
    /// The choice of a `model.examples` (slice X): recorded on the tape live, compared with the
    /// tape's in replay; the task resumes with [`Resume::Charged`] once it agrees.
    Select(Box<SelectStep>),
}

/// A plain host call a task makes: the built-in it names and its arguments in that built-in's
/// parameter order, at the task's own call site.
#[derive(Debug)]
pub(crate) struct HostStep {
    /// The built-in the call names.
    pub builtin: std::sync::Arc<str>,
    /// The call's arguments in that built-in's parameter order.
    pub args: Vec<Option<Value>>,
    /// The call site the effect is recorded at.
    pub site: u32,
}

/// A `model.examples`' choice, at the call's site.
#[derive(Debug)]
pub(crate) struct SelectStep {
    /// The call site the choice is recorded at.
    pub site: u32,
    /// The choice as the tape records it.
    pub rec: crate::tape::SelectRec,
    /// The pool holds labelled data, so a headless tape names its digest with the session's key.
    pub labelled: bool,
}

/// A `model.fit`'s decision, at the call's site.
#[derive(Debug)]
pub(crate) struct FitStep {
    /// The call site the decision is recorded at.
    pub site: u32,
    /// The decision as the tape records it.
    pub rec: crate::tape::FitRec,
}

/// A built-in that calls back into the program: a small state machine the evaluator drives,
/// so the program's code runs on the evaluator's own (heap-allocated) stack.
pub(crate) trait Task: Send + Debug {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError>;
    /// Whether a catchable error the callback raises is given to the task.
    fn catches(&self) -> bool {
        false
    }
    /// The call node it was made at (for the constructs and effects it starts).
    fn bind(&mut self, _node: crate::prepare::NodeId, _site: u32) {}
}
