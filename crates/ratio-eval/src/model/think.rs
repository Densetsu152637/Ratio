//! The `think` built-ins that call back into the program (chapter 06, `think`): voting,
//! sampling with early stopping, debate, critique-and-revise loops, iteration, checks and
//! search. Each is a task; those that run callbacks concurrently start the scheduler's
//! constructs (`par` over bound calls, `par_fold` for early stopping), so their branches are
//! admitted, keyed and taped like a program's own.
//!
//! Choices chapter 06 leaves open (proposed errata): `n` for sampling is at most
//! [`MAX_SAMPLES`](common::MAX_SAMPLES); an early-stopping fold runs at most `n − m` samples
//! at once (`m` the majority) for `self_consistency` and `⌈n / 2⌉` for `best_of`, in completion
//! order, so it can stop before every sample has started; a loop with no `max_rounds` stops at
//! [`MAX_ROUNDS`](common::MAX_ROUNDS); `Stop.budget` is not read (a frame's own budget still
//! bounds the loop).

mod beam;
mod checks;
mod common;
mod confidence;
mod consensus;
mod debate;
mod guard;
mod labelling;
mod lookup;
mod mcts;
mod refine;
mod sampling;
mod tally;
mod tree;
mod until;
mod vote;

pub(crate) use beam::beam_search;
pub(crate) use checks::check;
pub(crate) use confidence::Confidence;
pub(crate) use consensus::{Consensus, uncertainty};
pub(crate) use debate::debate;
pub(crate) use guard::{GuardTask, Scan, loop_guard};
pub(crate) use lookup::NeedsLookup;
pub(crate) use mcts::mcts;
pub(crate) use refine::refine;
pub(crate) use tree::tree_search;
pub(crate) use until::until;
pub(crate) use vote::{best_of, self_consistency, vote};
