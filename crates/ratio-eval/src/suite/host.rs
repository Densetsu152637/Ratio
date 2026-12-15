//! Where each run's host answers from.

use std::sync::Arc;

use crate::frame::{FrameOrigin, Scope};
use crate::host::Host;

use super::spec::{Suite, Task};

/// A run's recorded tape, by task id and run index (`None` when there is none).
pub type Tapes = Arc<dyn Fn(&str, u32) -> Option<String> + Send + Sync>;

/// Where each run's host answers from.
#[derive(Clone)]
#[non_exhaustive]
pub enum RunHost {
    /// The testing host, from the task's `ratio_fixtures.model`; with `keep`, each run's tape is
    /// returned in its result.
    Scripted {
        /// Whether each run's tape is returned in its result.
        keep: bool,
    },
    /// Recorded tapes, replayed strictly: `tapes(task id, run index)` gives each one's text.
    Replay(Tapes),
    /// A host of the caller's own, one per run (a live engine's).
    ///
    /// `run` makes its runs **one at a time**, in task id then run index order, and calls `make`
    /// once for each, just before the run starts. An engine that wants parallel runs builds the
    /// `RunResult`s itself (that is not supported through this variant yet).
    ///
    /// Ratio builds the run's `Session` itself, with the scope of [`LiveRun::scope`] and the root
    /// `turn`: the host cannot widen the scope or the budget, which Ratio's ledgers enforce. Ratio
    /// records the run's tape over the host, so usage is read as for the scripted path, and
    /// captures the run's `eval.score`, `eval.label` and `eval.expect` calls as the program makes
    /// them, so a host cannot forge them. It does everything else itself too: the entry's
    /// argument, the outcome, the scoring and the report. With `keep`, each run's tape is
    /// returned in its result.
    ///
    /// A replay of the tape labels replies by the testing host's source rules, so a live host
    /// whose rules label differently can give a replay report that differs from the live one.
    Live {
        /// Makes the host of each run.
        make: LiveHosts,
        /// Whether each run's tape is returned in its result.
        keep: bool,
    },
}

/// What a live run is: the facts a host needs to set up the run's host, as the scripted path
/// sets up its own.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct LiveRun<'a> {
    /// The suite being run (its name, limits and budget).
    pub suite: &'a Suite,
    /// The task this run answers: its id, text, raw line and `ratio_fixtures`.
    pub task: &'a Task,
    /// The run's index, from 0.
    pub index: u32,
    /// The run's seed: [`run_seed`](super::run_seed) of the suite's name, the task's id and `index`.
    pub seed: [u8; 32],
    /// The scope the run's session has: unattended, `sees` only `secrets`, and the suite's
    /// `budget`. Ratio builds the session with it; a host's own records must be within it.
    pub scope: Scope,
    /// The origin of the entry that is about to start. The host must tell its session the entry
    /// has started (for `ScriptedHost`, `start_entry(origin)`), or the entry cannot open its
    /// frame.
    pub origin: FrameOrigin,
}

/// The host a caller gives one live run.
///
/// It answers the whole host contract, including the headless task's operations: `eval.task`
/// (an `EvalTask` of the task's `id`, `text` and `raw`), `eval.is_headless` (true) and
/// `eval.fixture` from the task's `ratio_fixtures`. `TestingHost::headless` is the reference.
/// Ratio captures `eval.score`, `eval.label` and `eval.expect` itself, on their way to the host.
pub struct LiveHost {
    /// The host the entry runs against.
    pub host: Arc<dyn Host>,
}

impl LiveHost {
    /// A live run's host.
    #[must_use]
    pub fn new(host: Arc<dyn Host>) -> LiveHost {
        LiveHost { host }
    }
}

/// Makes the host of each live run.
pub type LiveHosts = Arc<dyn Fn(&LiveRun<'_>) -> Result<LiveHost, String> + Send + Sync>;

impl std::fmt::Debug for RunHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunHost::Scripted { keep } => write!(f, "Scripted {{ keep: {keep} }}"),
            RunHost::Replay(_) => f.write_str("Replay"),
            RunHost::Live { keep, .. } => write!(f, "Live {{ keep: {keep} }}"),
        }
    }
}
