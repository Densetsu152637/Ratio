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

// The in-crate golden harness also uses the integration tests' shared helpers.
#[cfg(test)]
extern crate self as ratio_eval;

pub mod args;
pub mod builtins;
#[cfg(all(test, feature = "r6-token-pilot"))]
mod checked_token_tests;
pub mod commitments;
#[cfg(test)]
mod computed_tests;
pub mod context_policy;
pub mod control;
mod driver;
mod drop;
mod error;
pub mod fork;
mod formal;
pub mod frame;
mod heap;
pub mod host;
mod json;
mod jsonedit;
mod labels;
mod machine;
pub mod model;
#[cfg(test)]
mod offload_tests;
mod ops;
pub mod overlay;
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
pub mod tape;
pub mod testing;
pub mod trusted_patch;
mod value;
pub mod vision;
pub mod work;

#[cfg(feature = "host-tests")]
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
pub use prepare::{
    DeclareError, Entry, LoadedPackage, LoadedProgram, MAX_DECLARED_BYTES, MAX_DECLARED_PACKAGES,
    PrepareError, Prepared, SlotSelectionError, WorkflowValueError, prepare,
};
pub use value::{Fault, Image, MAX_DEPTH, MAX_ELEMS, MAX_STR_BYTES, Str, Value};

/// Starts an evaluation of `entry` with `args`.
///
/// # Errors
///
/// When `entry` is not a function the core interpreter can run, the arguments do not fit,
/// or the program requires a host that supports typed subagent reports.
pub fn evaluate(
    prepared: Arc<Prepared>,
    entry: Entry,
    args: Vec<Value>,
    limits: Limits,
    cancel: CancelToken,
) -> Result<Evaluation, StartError> {
    require_typed_report_host(&prepared, &host::NoHost)?;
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
    require_typed_report_host(&prepared, &host::NoHost)?;
    Machine::with_session(prepared, entry, args, limits, cancel, session).map(Evaluation::new)
}

/// Starts an evaluation of `entry` in `session` whose effects `host` answers. The
/// interpreter wraps `host` in the sink [`Guard`](host::Guard) (no host can opt out of it);
/// to record or replay the turn, pass a [`tape::TapeHost`] as the host and give the evaluation
/// the same tape host ([`Evaluation::with_tape`]).
///
/// # Errors
///
/// When the entry or arguments are invalid, or the host lacks a capability the program
/// requires for Ratio tools or typed subagent reports.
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
    require_typed_report_host(&prepared, host.as_ref())?;
    Machine::with_session(prepared, entry, args, limits, cancel, session)
        .map(|m| Evaluation::with_host(m, host))
}

/// Starts a hosted execution with a host-approved overlay for the prepared entry closure.
///
/// The host must obtain the exact approved pin from its native approval flow before creating
/// an approved overlay.
///
/// # Errors
///
/// As [`evaluate_with`]. Also returns an error if the overlay does not match the
/// entry closure or its values exceed the execution heap limit.
#[allow(
    clippy::too_many_arguments,
    reason = "matches evaluate_with plus the selected overlay"
)]
pub fn evaluate_with_overlay(
    prepared: Arc<Prepared>,
    entry: Entry,
    args: Vec<Value>,
    limits: Limits,
    cancel: CancelToken,
    session: &frame::Session,
    host: Arc<dyn host::Host>,
    overlay: &overlay::ApprovedOverlay,
) -> Result<Evaluation, StartError> {
    let mut evaluation = evaluate_with(prepared, entry, args, limits, cancel, session, host)?;
    evaluation.machine().install_overlay(overlay)?;
    Ok(evaluation)
}

fn require_typed_report_host(prepared: &Prepared, host: &dyn host::Host) -> Result<(), StartError> {
    if prepared.needs_typed_agent_reports() && !host.offers_typed_agent_reports() {
        return Err(StartError::TypedAgentReports);
    }
    Ok(())
}

/// The value as compact JSON, without its type (as the conformance runner prints results):
/// records and maps as objects, lists and tuples as arrays, variants by `snake_case` name.
#[must_use]
pub fn to_json_text(prepared: &Prepared, value: &Value) -> String {
    let mut out = String::new();
    json::write(prepared, value, &mut out);
    out
}
