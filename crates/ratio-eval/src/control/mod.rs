//! Stage 11b's built-ins of `control`, `rand`, `time` and `state` (chapter 06), and what the
//! machine and the scheduler share to run them.
//!
//! The machine answers most of them itself: `rand` draws from its frame's branch generator,
//! `state` reads and writes the turn's package state, `cancelled()` reads its branch. The rest
//! suspend it for the scheduler ([`crate::Suspend::Control`]): a cache lookup (`cached`,
//! `once`, a `memo` function's call), which may have to wait for another branch's producer; a
//! clock reading (`time.now`, `time.since`, `time.today`) and a budget reading
//! (`budget_left`, `spent`), which are recorded on the tape; and a wait (`time.sleep`, a
//! `retry`'s backoff). `par_fold` is a concurrent construct of the scheduler, like `par_map`,
//! with its `step` run in a machine of its own.

pub(crate) mod digest;
pub(crate) mod graph;

pub mod store;

use std::sync::{Arc, Mutex, PoisonError};

use crate::error::RtError;
use crate::host::EffectKey;
use crate::labels::Labels;
use crate::value::Value;

pub use store::{SessionStore, StoreError};

/// The built-ins the interpreter runs itself, never a host: by name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Internal {
    RandInt,
    RandFloat,
    RandBool,
    RandChoice,
    RandSample,
    RandShuffle,
    RandUuid,
    TimeNow,
    TimeSince,
    TimeToday,
    TimeSleep,
    StateGet,
    StateSet,
    StateUpdate,
    StateReset,
    Cached,
    Once,
    Memo,
    ParFold,
    Retry,
    Cancelled,
    BudgetLeft,
    Spent,
}

/// The built-in `name` runs inside the interpreter.
pub(crate) fn internal(name: &str) -> Option<Internal> {
    use Internal as I;
    Some(match name {
        "rand.int" => I::RandInt,
        "rand.float" => I::RandFloat,
        "rand.bool" => I::RandBool,
        "rand.choice" => I::RandChoice,
        "rand.sample" => I::RandSample,
        "rand.shuffle" => I::RandShuffle,
        "rand.uuid" => I::RandUuid,
        "time.now" => I::TimeNow,
        "time.since" => I::TimeSince,
        "time.today" => I::TimeToday,
        "time.sleep" => I::TimeSleep,
        "state.get" => I::StateGet,
        "state.set" => I::StateSet,
        "state.update" => I::StateUpdate,
        "state.reset" => I::StateReset,
        "cached" => I::Cached,
        "once" => I::Once,
        "memo" => I::Memo,
        "par_fold" => I::ParFold,
        "retry" => I::Retry,
        "cancelled" => I::Cancelled,
        "budget_left" => I::BudgetLeft,
        "spent" => I::Spent,
        _ => return None,
    })
}

/// The `@pure` built-ins that are nevertheless run as internal effects (they need the frame,
/// the branch and an occurrence): the preparation turns their calls into effect nodes.
pub(crate) fn scheduled(name: &str) -> bool {
    matches!(name, "par_fold" | "memo")
}

/// Where a cache entry lives (`CacheScope`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    Turn,
    Frame,
    Session,
}

/// What kind of lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LookupKind {
    Cached(Scope),
    Once,
    Memo,
}

impl LookupKind {
    /// Whether the entry is persisted in the session's store.
    pub(crate) fn persistent(self) -> bool {
        matches!(self, LookupKind::Cached(Scope::Session) | LookupKind::Once)
    }
}

/// A cache lookup a machine suspends with.
#[derive(Clone, Debug)]
pub(crate) struct Lookup {
    pub kind: LookupKind,
    /// The entry's internal name: BLAKE3 over its package, kind, scope (and frame path for
    /// `frame` scope), key (or `memo`'s function id and argument digest) and type digest.
    pub key: graph::KeyDigest,
    /// The labels of what decided the lookup (the key's, `ttl`'s and `scope`'s; a `memo`
    /// argument's, deeply): every result of the lookup carries them.
    pub labels: Labels,
    /// The lookup itself, as an effect key: `at` on the tape.
    pub at: EffectKey,
    /// The frame it is made in (a `frame`-scoped entry dies with it).
    pub frame: Arc<str>,
    pub ttl: Option<i64>,
    /// `T` (for a persistent entry, whose JSON is decoded at it).
    pub ty: Option<u32>,
    pub package: Arc<str>,
    /// `T`'s digest, hex (a persistent entry's record names it).
    pub type_hex: String,
    /// The function to call on a miss, and its argument (`memo`).
    pub f: Value,
    pub arg: Option<Value>,
    pub loc: ratio_ir::Loc,
}

/// How the scheduler answers a lookup.
#[derive(Debug)]
pub(crate) enum CacheAnswer {
    /// A hit: the stored value (the machine adds the lookup's labels).
    Value(Value),
    /// A hit on a persistent entry: its labelled JSON, decoded at `T`.
    /// The labels are added to the decoded value's: in replay, those of the tape's entry and
    /// of this session's own entry for the key (replay may add labels, never remove them).
    Stored(String, Labels),
    /// A miss: compute, as the key's producer (`registered`), or, to avoid a wait-for cycle,
    /// without becoming one.
    Compute {
        registered: bool,
    },
    Fail(RtError),
}

/// What a machine tells the scheduler as it runs (read after every slice).
#[derive(Debug)]
pub(crate) enum Note {
    /// A producer's `f` returned: the value, and for a persistent entry its labelled JSON.
    Produced {
        key: graph::KeyDigest,
        at: EffectKey,
        value: Value,
        json: Option<Value>,
    },
    /// A producer's `f` raised (or was cancelled).
    Failed {
        key: graph::KeyDigest,
        at: EffectKey,
        cancelled: bool,
    },
    /// A frame closed: its `frame`-scoped entries go.
    FrameClosed(Arc<str>),
}

/// A clock reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockKind {
    Now,
    /// `time.since(t)`: the reading, from which the machine subtracts `t`.
    Since,
    /// `time.today(tz)`: the reading and the local offset.
    Today,
}

/// A budget reading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadingKind {
    Left,
    Spent,
}

/// What a machine suspends for, besides host effects and constructs.
#[derive(Debug)]
pub(crate) enum ControlReq {
    Cache(Box<Lookup>),
    Clock {
        at: EffectKey,
        kind: ClockKind,
    },
    Sleep {
        micros: i64,
    },
    Reading {
        at: EffectKey,
        kind: ReadingKind,
    },
    /// A `model.fit`'s decision (slice C).
    Fit {
        at: EffectKey,
        rec: crate::tape::FitRec,
    },
    /// A `model.examples`' choice (slice X).
    Select {
        at: EffectKey,
        rec: crate::tape::SelectRec,
        labelled: bool,
    },
}

/// A request to the scheduler ([`crate::Suspend::Control`]); opaque to hosts.
#[derive(Debug)]
pub struct ControlRequest(pub(crate) ControlReq);

/// One package's state during a turn.
#[derive(Clone, Debug)]
pub(crate) struct StateSlot {
    /// The current value, once read or written.
    pub value: Value,
    /// Whether it was written this turn.
    pub changed: Changed,
}

/// How a package's state was written in a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Changed {
    No,
    /// Set (or updated) at this type.
    Set(u32),
    /// Back to the initialiser.
    Reset,
}

/// What the machines of one evaluation share: the packages' state, the session store, and the
/// notices the turn leaves for the host.
#[derive(Debug, Default)]
pub(crate) struct Shared {
    pub store: Option<Arc<SessionStore>>,
    pub state: Mutex<std::collections::HashMap<Arc<str>, StateSlot>>,
    /// The turn's seed, for the `rand` generators.
    pub seed: [u8; 32],
    pub notices: Mutex<Vec<String>>,
    /// The main conversation's handles `context.main()` returned in this turn (stage 21: an
    /// authored frame that is not a `@task` entry may not reach them).
    pub main_convs: Mutex<Vec<Value>>,
    /// The Ratio tools (R-HL/S1) the last `model.chat` on each conversation offered, by its
    /// handle: the only ones a dispatch of that reply's calls routes to.
    pub ratio_offers: Mutex<RatioOffers>,
    /// The calls (conversation handle, call id) to an offered Ratio tool whose arguments, as
    /// the model wrote them, repeat a key: the JSON reader keeps one value, so such a call is
    /// refused rather than run on a value the transcript does not show alone (R-HL/S1).
    pub ratio_repeats: Mutex<std::collections::HashSet<(i64, Arc<str>)>>,
}

/// Per conversation handle, the Ratio tools its last `model.chat` offered: name and harness.
pub(crate) type RatioOffers = std::collections::HashMap<i64, Vec<(Arc<str>, u32)>>;

impl Shared {
    pub(crate) fn notice(&self, text: String) {
        let mut n = self.notices.lock().unwrap_or_else(PoisonError::into_inner);
        if n.len() < 64 {
            n.push(text);
        }
    }
}
