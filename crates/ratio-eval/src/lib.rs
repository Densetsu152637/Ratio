//! Ratio's core interpreter: stage 6 of the implementation plan (chapter 10), the second half.
//!
//! [`prepare`] turns a lowered [`ratio_ir::Program`] into its [`Prepared`] form, and
//! [`evaluate`] runs an entry of it as a [`Future`](std::future::Future) ([`Evaluation`]):
//! the pure language, with run-time **secrecy labels** on every value and their propagation
//! through every operator and through `Json` ([`Value`], [`Labels`]), label summaries
//! ([`sink::check`]), persistent lists and maps ([`List`], [`Map`]), steps, heap and
//! call-depth accounting ([`Limits`]), cost-class charging of built-ins ([`builtins`]), a
//! yield at every 1,000-step checkpoint, cancellation ([`CancelToken`]), and the error rules of
//! chapter 03 (`Budget` and `Cancelled` cannot be caught; `defer` runs on every exit). Effects
//! are explicit suspensions of the [`Machine`] ([`Suspend::Effect`]), which stage 11's host
//! answers.
//!
//! Stage 7 adds the `text` and `re` built-ins (the latter over a linear-time regex engine) and
//! the bounded [`Pool`] large pure built-ins run on, with at most [`JOBS_IN_FLIGHT`] jobs per
//! session, while the machine waits ([`Suspend::Wait`]).
//!
//! Stage 11a adds the [`host`] boundary (the [`Host`](host::Host) trait, the sink
//! [`Guard`](host::Guard) every evaluation wraps its host in), the scheduler that runs
//! concurrent branches with real concurrency under the width ([`Evaluation`]), the
//! [`ScriptedHost`](scripted::ScriptedHost) test host, the [`tape`] (record and verified
//! replay), per-branch random generators ([`rng`]) and, behind the `host-tests` feature, the
//! host contract suite (`host_tests`).

#![allow(
    clippy::many_single_char_names,
    clippy::similar_names,
    reason = "interpreter code names values, patterns and nodes briefly (v, p, n, k)"
)]
#![allow(
    clippy::match_same_arms,
    reason = "the evaluator keeps one arm per kind of node or value, even where two agree"
)]

pub mod args;
pub mod builtins;
#[cfg(test)]
mod computed_tests;
pub mod control;
// Temporary module-wide exemption from `clippy::too_many_lines`: the open pull requests
// (#66, #72) own these files, so their long functions cannot take a per-function allow yet.
// An attribute on a module also covers its other files; their long functions carry their own
// reasoned allow as well, so only the owned files depend on this one.
// Narrow each to a per-function `#[allow(.., reason = ..)]` or split it once those land.
#[allow(
    clippy::too_many_lines,
    reason = "files held by open pull requests; narrow after they land"
)]
mod driver;
mod drop;
mod error;
pub mod fork;
mod formal;
pub mod frame;
mod heap;
// Temporary module-wide exemption from `clippy::too_many_lines`: the open pull requests
// (#66, #72) own these files, so their long functions cannot take a per-function allow yet.
// An attribute on a module also covers its other files; their long functions carry their own
// reasoned allow as well, so only the owned files depend on this one.
// Narrow each to a per-function `#[allow(.., reason = ..)]` or split it once those land.
#[allow(
    clippy::too_many_lines,
    reason = "files held by open pull requests; narrow after they land"
)]
pub mod host;
mod json;
mod jsonedit;
mod labels;
mod machine;
pub mod model;
#[cfg(test)]
mod offload_tests;
mod ops;
mod plist;
mod pmap;
mod pool;
mod prepare;
pub mod prompt;
#[cfg(test)]
mod properties;
mod ratio_tools;
mod re;
pub mod rng;
mod schema;
pub mod scripted;
pub mod sink;
mod stack;
pub mod suite;
// Temporary module-wide exemption from `clippy::too_many_lines`: the open pull requests
// (#66, #72) own these files, so their long functions cannot take a per-function allow yet.
// An attribute on a module also covers its other files; their long functions carry their own
// reasoned allow as well, so only the owned files depend on this one.
// Narrow each to a per-function `#[allow(.., reason = ..)]` or split it once those land.
#[allow(
    clippy::too_many_lines,
    reason = "files held by open pull requests; narrow after they land"
)]
pub mod tape;
pub mod testing;
mod value;
pub mod work;

#[cfg(feature = "host-tests")]
// Temporary module-wide exemption from `clippy::too_many_lines`: the open pull requests
// (#66, #72) own these files, so their long functions cannot take a per-function allow yet.
// An attribute on a module also covers its other files; their long functions carry their own
// reasoned allow as well, so only the owned files depend on this one.
// Narrow each to a per-function `#[allow(.., reason = ..)]` or split it once those land.
#[allow(
    clippy::too_many_lines,
    reason = "files held by open pull requests; narrow after they land"
)]
pub mod host_tests;

use std::sync::Arc;

pub use driver::{Evaluation, Finished, block_on};
pub use error::{Class as ErrorClass, RtError};
pub use heap::{Heap, HeapLedger};
pub use json::{JSON_FROM_STR_HEAP, MAX_JSON_DEPTH};
pub use labels::Labels;
pub use machine::{
    BuiltinWork, CHECKPOINT, CancelToken, Cancelled, EffectRequest, Limits, Machine, Outcome,
    StartError, Suspend,
};
pub use plist::List;
pub use pmap::Map;
pub use pool::{
    JOBS_IN_FLIGHT, OFFLOAD_ELEMENTS, OFFLOAD_STEPS, OFFLOAD_TEXT_BYTES, Pool, PoolSession,
    Thresholds, Waiter,
};
pub use prepare::{Entry, LoadedPackage, LoadedProgram, PrepareError, Prepared, prepare};
pub use value::{Fault, MAX_DEPTH, MAX_ELEMS, MAX_STR_BYTES, Str, Value};

/// Starts an evaluation of `entry` with `args`.
///
/// # Errors
///
/// When `entry` is not a function the core interpreter can run, or the arguments do not fit.
pub fn evaluate(
    prepared: Arc<Prepared>,
    entry: Entry,
    args: Vec<Value>,
    limits: Limits,
    cancel: CancelToken,
) -> Result<Evaluation, StartError> {
    Machine::new(prepared, entry, args, limits, cancel).map(Evaluation::new)
}

/// Starts an evaluation of `entry` with `args` in a session the host describes (its scope and
/// the root of its frame paths; stage 10). An entry that is a harness opens its own frame from
/// the session's scope.
///
/// # Errors
///
/// As [`evaluate`].
pub fn evaluate_in(
    prepared: Arc<Prepared>,
    entry: Entry,
    args: Vec<Value>,
    limits: Limits,
    cancel: CancelToken,
    session: &frame::Session,
) -> Result<Evaluation, StartError> {
    Machine::with_session(prepared, entry, args, limits, cancel, session).map(Evaluation::new)
}

/// Starts an evaluation of `entry` in `session` whose effects `host` answers. The
/// interpreter wraps `host` in the sink [`Guard`](host::Guard) (no host can opt out of it);
/// to record or replay the turn, pass a [`tape::TapeHost`] as the host and give the evaluation
/// the same tape host ([`Evaluation::with_tape`]).
///
/// # Errors
///
/// As [`evaluate`].
pub fn evaluate_with(
    prepared: Arc<Prepared>,
    entry: Entry,
    args: Vec<Value>,
    limits: Limits,
    cancel: CancelToken,
    session: &frame::Session,
    host: Arc<dyn host::Host>,
) -> Result<Evaluation, StartError> {
    // A program that declares Ratio tools needs a host that offers their schemas beside the
    // engine's (`HOST_API_VERSION` 7, R-HL/S1): refused at load, before anything runs.
    if !prepared.tools.is_empty() && !host.offers_ratio_tools() {
        return Err(StartError::RatioTools);
    }
    Machine::with_session(prepared, entry, args, limits, cancel, session)
        .map(|m| Evaluation::with_host(m, host))
}

/// The value as compact JSON, without its type (as the conformance runner prints results):
/// records and maps as objects, lists and tuples as arrays, variants by `snake_case` name.
#[must_use]
pub fn to_json_text(prepared: &Prepared, value: &Value) -> String {
    let mut out = String::new();
    json::write(prepared, value, &mut out);
    out
}
