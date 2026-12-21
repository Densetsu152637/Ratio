//! Scored suites and baseline comparisons: a package run over a task set, each
//! run scored by an independent scorer, aggregated into a report whose numbers are formatted
//! deterministically, and two reports compared task by task.
//!
//! **The suite file** (JSON): `{ suite, entry: "turn" | "task", tasks, runs (1 to 20), scorer:
//! "<path>#<function>" | "self", pass_at, limits?: { steps }, budget?: { cost, tokens } }`.
//! `tasks` names a JSON Lines file of `{ id, text, ratio_fixtures?, expected? }`. A run is the
//! package's `@turn` entry with the task's text as the turn's message, or its `@task` entry with
//! it as the brief, against a host per run ([`RunHost`]): the testing host answering from the
//! task's `ratio_fixtures.model` (a `[ScriptedReply]`), or a recorded tape replayed strictly.
//!
//! **The scorer** is a public `fn(task: EvalTask, run: RunRecord) -> Float` of a separate
//! package, pinned in the report by its closure hash, so the harness under test cannot grade
//! itself; `"self"` explicitly uses the mean of the run's own `eval.score`s instead. It runs in
//! its own frame (no tools, `sees` empty), its model calls charged to a scoring ledger reported
//! apart. A score outside 0..1 or `NaN` makes the run an error.
//!
//! **The report**: per run its score, `pass` (score ≥ `pass_at`), tokens, cost, calls, steps,
//! wall time and error or stop reason; per suite the pass rate (the mean over tasks of each
//! task's passing share) with a Wilson 95 % interval over tasks × runs, the share of tasks
//! passing in every run, mean and median tokens and cost per task, cost per passing run, and
//! p50 and p90 wall time. Tasks are in id order, runs in index order; the same tapes give the
//! same report apart from wall times ([`SuiteReport::to_json`] with `walls: false`).
//!
//! **Comparison** ([`compare`]): only reports with the same task set, scorer, `runs`,
//! `pass_at`, `limits` and `budget`. A task passes when strictly more than half its runs pass
//! (a tie does not). The result lists the tasks improved, regressed and unchanged, the exact
//! two-sided sign test on the discordant tasks, and the ratios of mean cost and mean tokens with
//! a paired bootstrap 95 % interval (10,000 resamples, seeded from the two reports' digests). It
//! reports numbers, never a verdict.

mod comparison;
mod entry;
mod host;
mod json;
mod notes;
mod report;
mod runner;
mod score;
mod spec;
mod stats;
mod summary;
mod task;
#[cfg(test)]
mod tests;

pub use comparison::{Comparison, RESAMPLES, compare, sign_test};
pub use entry::{run_seed, scorer_seed};
pub use host::{LiveHost, LiveHosts, LiveRun, RunHost, Tapes};
pub use report::{RunResult, SuiteReport, TaskResult};
pub use runner::run;
pub use spec::{EntryKind, MAX_RUNS, Scorer, ScorerSpec, Suite, Task, parse_tasks};
pub use stats::{Stats, wilson};
pub use summary::Summary;
