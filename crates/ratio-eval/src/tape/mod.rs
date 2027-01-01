//! The effect tape (chapter 01, "The effect tape" and "The turn sequence"; stage 11a).
//!
//! [`TapeHost`] wraps a host. In **record** mode it forwards every call and writes the tape:
//! an entry for each input-bearing effect (its key, request digest and response, with labels),
//! every scheduling event of the turn numbered on one turn-global sequence, and the turn's
//! reply digest. In **replay** mode it answers input-bearing effects from the tape by key,
//! after checking the request digest; the scheduler takes every scheduling decision from it;
//! and output-only effects are suppressed. Replay checks the tape against the tape alone
//! first: it rebuilds the ledgers from the recorded events in sequence order and verifies
//! each admission, refusal and completion against them, the step totals against the limit,
//! every blob against its digest, and every cancellation outcome against the entries.
//! Successful private refinement receipts additionally require read-only evidence from the
//! host journal, including discarded successes after cancellation. Locked model replies
//! require a recorded constrained mechanism, normal completion and no tool calls. These
//! effects never fall through to live calls during replay.
//!
//! **Format** ([`TAPE_VERSION`] 10; versions 8 and 9 still read). JSON Lines, uncompressed; compression (`.jsonl.zst`) is a
//! property of the file, which the host applies when it writes or reads it. The first line is
//! the header; then, in recorded order, blob lines, entry lines and event lines; the last line
//! is the end of the turn.
//!
//! ```text
//! {"tape":8,"ratio":"0.2.0","ir":2,"mode":"default","headless":false,"seed":"…","root":"turn","caps":{…},"width":16}
//! {"blob":"<blake3 hex>","data":"<the encoded value>"}            a body above 1 KiB, once
//! {"blob":"r:<redaction digest>","redacted":true}                  a labelled body, headless
//! {"e":"<key>","q":"<request digest>","v":<value>}                 an entry (or "x": error,
//!                                                                  or "b": blob name, "l": labels;
//!                                                                  a program's count is
//!                                                                  `{"method":…,"tokens":…}`)
//! {"seq":1,"ev":"admit","key":"…","frame":"turn","held":{…},"max":…,"model":{…,"structured":"none","logprobs":false}}
//! {"seq":2,"ev":"cap","node":"<key>","frame":"turn","caps":{…}}   a cascade's budget node
//! {"seq":3,"ev":"refuse","key":"…","frame":"<key>","which":"tokens","by":"cap"}
//! {"seq":4,"ev":"fit","key":"…","units":5,"budget":900,"trims":[[0,"dropped"],[3,"truncated"]],"tokens":871}
//! {"seq":5,"ev":"select","key":"…","pool":"<blake3 hex>","n":6,"chosen":[4,1,2]}
//! {"out":"<key>","d":"<digest>"}                                   full mode: an output effect
//! {"end":"<reply digest>"}
//! ```
//!
//! # Version 10 lines
//!
//! Version 10 adds these events (stage 27, resume by replay), numbered on the turn sequence
//! like every event:
//!
//! ```text
//! {"seq":n,"ev":"issue","key":"<key>","b":"<builtin>"}          before a call with no admission
//! {"seq":n,"ev":"timer","branch":"<path>","scope":k,"us":t}     a `with timeout` scope entered
//! {"seq":n,"ev":"sleep","branch":"<path>","effects":e,"steps":s,"us":t}   a sleep or backoff
//! {"seq":n,"ev":"resume","us":t}                                 a resumed turn's join
//! {"seq":n,"ev":"interrupted","key":"<key>","how":"answered"|"failed"|"reissued"}
//! {"seq":n,"ev":"agent_refuse","key":"<key>","limiter":"<frame>"}
//! {"seq":n,"ev":"honoured","key":"<key>"}                        a prefix approval honoured
//! {"seq":n,"ev":"ended","key":"<key>","outcome":"interrupted"}  a cancelled open call
//! ```
//!
//! `us` is the wall time in microseconds since the turn started (monotonic over the tape); a
//! full replay ignores it. A recording writes `issue` (with `b`, the built-in's name as the
//! request digest names it) immediately before it starts an operation, an approval, a
//! `declassify` or a program's count, so every input-bearing call leaves a line before it is
//! issued: on load, every entry whose request digest is not `cache` must follow an `admit` of its
//! key or an `issue`. A recording writes `timer` when a branch enters a `with timeout` scope and
//! `sleep` when a `time.sleep` or a retry's backoff starts. The other lines are written only by a
//! resumed turn. Their load rules (`verify`): an `issue` names a call of a frame already open, is
//! never admitted, and is issued again only after an `interrupted … "reissued"`; a `timer`'s
//! `(branch, scope)` and a `sleep`'s point are named once, a `timeout` follows its scope's `timer`,
//! and `us` never decreases; `interrupted` and the `interrupted` outcome follow a `resume`, name
//! a call open at it ([`open`]) once per `resume`, and are followed by `complete` events charging
//! every reservation the call still held all it held, before its entry or its next admission;
//! a key open at a `resume` is admitted or issued again only after `reissued`; `answered` and
//! `failed` need the key's entry (`failed` a `ToolFailed` with `data.interrupted: true`);
//! `honoured` follows a `resume`, once per key, and names an approval or `declassify` (an
//! `issue` whose `b` says so) answered with a Boolean before that `resume` and never ended.
//!
//! Values are written by [`codec`] with their labels; a replayed value carries the union of
//! its recorded labels and those the replaying host's source rules give it
//! ([`Host::source_labels`]): replay can add labels, never remove them.
//! Image inputs contribute their ordered identifiers through rendered requests. An effect
//! answer containing an image cannot be recorded because replay cannot restore the image.

mod agent_refusal;
pub(crate) mod codec;
mod floor;
#[cfg(test)]
mod floor_tests;
pub(crate) mod json;
pub(crate) mod open;
mod prefix;
mod prefix_cursor;
pub mod reconciliation;
mod recording_sink;
mod refinement;
mod resolver;
mod resumable;
mod resume;
pub(crate) mod resume_clock;
mod resume_runtime;
#[cfg(test)]
mod variant_tests;
#[cfg(test)]
mod workflow_tests;

pub use resolver::{ApprovalResolution, InterruptedAnswer, Resolution, Resolver};
pub use resume::{ResumeError, ResumeOptions};

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use json::J;
use prefix::{OpenCall, Verification};
use recording_sink::SinkState;

use crate::frame::{
    Amounts, BudgetKind, Caps, Card, FrameCtx, Ledgers, ModelCall, NodeId, Prices, Structured,
};
use crate::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolCompletion,
    ToolDeliveryReceipt, ToolInvocation, ToolOutcome, ToolRun, ToolStartReceipt, ToolStartRequest,
    ToolTake,
};
use crate::labels::Labels;
use crate::machine::{EffectRequest, Outcome};
use crate::prepare::Prepared;
use crate::value::Value;

/// The version of the tape format: its header, entry encoding and label encoding
/// (chapter 10, "Versions"). A tape is replayable only when this and `IR_VERSION` match.
///
/// Version 2 (stage 11b) adds the events `fold`, `cache_miss`, `cache_wait`, `cache_hit`,
/// `cache_cycle`, `cache_done`, `cache_promote`, `cache_leave`, `clock`, `reading` and `state`,
/// and entries with the request digest `cache` (a session-cache hit's value): a reader of
/// version 1 refuses such a tape by its version rather than as malformed.
///
/// Version 3 (stage 12) adds the `frame` event's `system` field (an entry's main-conversation
/// system prompt: whether it replaces the host's or is appended to it, and its digest) and the entries of streamed model calls (`{ deltas, finish,
/// usage }`, every delta with its boundaries, under the stream's key).
///
/// Version 4 (slice R) adds the `cap` event, a cascade's `budget` node: its name (the key
/// of the cascade's first model call), the frame it is opened under and its caps (`tokens`,
/// `cost` and `model_calls` only). The cascade's admissions and refusals name the node as their
/// `frame`; a refusal the node itself gave says `"by":"cap"`. On load the node is rebuilt under
/// its frame's like a frame's node, every admission naming it is checked against it and its
/// ancestors and its key against the node's frame, `"by":"cap"` against which node refused,
/// and a node named twice, not by a call of its frame, below an unknown frame, or with another
/// cap is refused; in replay the program's `budget` must equal
/// the event's caps, and each attempt's recorded admission must name the node; a rated entry's
/// `model` must be the name the replaying host resolves. A rated model call's entry (a cascade's
/// attempt, `model.generate_rated`) is `{ text, tokens?, usage: { input, output, cost },
/// model }`; on load, a token list of more than 65,536 entries, or a log probability that is not
/// finite or is above 0, is refused.
///
/// Version 5 (slice D) adds the card's decoding capabilities to an admission's `model` record
/// (`"structured": "none" | "json_schema" | "grammar"`, `"logprobs": bool`; another name is
/// refused on load), checked in replay against the card the replaying host resolves; the
/// mechanism that enforced a structured reply's schema on its model entry (`{ text, tokens?,
/// mechanism: "native" | "grammar" }`), checked in replay against the rebuilt request (a claim
/// for a request without a schema is a `Replay` divergence at its key); and **`count`
/// entries**, a program's `model.count_tokens` (`"q"`: the digest of the model and what is
/// counted, `"v"`: `{ method, tokens }`), which a replay answers after checking the digest. The
/// admission's own count is never recorded, and a replay never asks for one.
///
/// Version 6 (slice C) adds the `fit` event, a `model.fit`'s decision: `{ key, units, budget,
/// trims: [[index, how], …], tokens }`, `key` the call's key, `units` the number of units its
/// prompt had (at most 512), `budget` the `tokens` it asked for, `trims` the units that were
/// trimmed with `how` one of `dropped`, `truncated` and `summarised` (indexes strictly increasing
/// and below `units`), `tokens` the fitted prompt's final count (at most `budget`). On load any
/// other shape, and a key named twice, is refused; in replay the call recomputes the decision
/// from the recorded counts and a difference, or no recorded event, is a `Replay` divergence
/// naming the key. The counts a fit takes are `count` entries at its site.
///
/// Version 7 (slice X) adds the `select` event, a `model.examples`'s (or `examples_framed`'s)
/// choice: `{ key, pool, n, chosen: [index, …] }`, `key` the call's key, `pool` the digest of
/// the pool it chose from, named as the tape names any digest over its data (plain BLAKE3, 64
/// hex digits, or `k:` and 64 digits keyed with the redaction key in a headless tape when the
/// pool holds labelled data), `n` the pool's size (1 to 10,000) and
/// `chosen` the indexes of the examples it took, in the order they were rendered (at most 16,
/// distinct, each below `n`). On load any other shape, and a key named twice, is refused; in
/// replay the call recomputes the choice from the recorded embeddings and a difference, or no
/// recorded event, is a `Replay` divergence naming the key.
///
/// Version 8 changes the entry of a plain `model.chat`: it is taped as the host's reply facts,
/// `{ text, usage: { input, output, cost }, finish, model }` with `finish` one of `stop`,
/// `length` and `cancelled`, not as the program's `ModelReply`; live and replay both build the
/// `ModelReply` from those facts. An entry that is plain text (version 7) still reads, with zero
/// usage and `stop`. A tape of any other version is refused by its version, whatever events it
/// holds.
///
/// Version 9 (`HOST_API_VERSION` 5) records a model's tool calls and their results: a plain
/// `model.chat` entry gains `tool_calls: [{ id, name, arguments }]` (the arguments as the JSON
/// text the model wrote, with their labels) when the reply has some, and `finish` may be
/// `tool_calls`; a typed `tools.dispatch`, `tools.dispatch_all` or `tools.refuse` answer is
/// taped as the host gave it, `{ tool_results: [{ call_id, name, outcome, by?, hook?, reason?,
/// text }] }` with `outcome` one of `ok`, `failed`, `denied` (with `by`), `blocked` (with
/// `hook`) and `refused` (with `reason`), and live and replay both build the program's
/// `ToolResult`s from it, paired with the calls by id. Nothing else changes, so a version 8
/// tape (which has neither) still reads and replays ([`READS_TAPE_VERSIONS`]); any other
/// version is refused by its version.
///
/// Version 10 records a host answer that holds an enum value (one a host built with
/// `Prepared::enum_value`: `context.pending`'s `kind`, `session.info`'s `mode`) by the enum's
/// and the variant's names, `["e","PendingKind","steering"]` (with the payload record after
/// them for a variant that has one), and replay rebuilds it in the replaying program. A
/// version 9 reader refuses such a value, so the version moves; earlier tapes hold none and
/// still read. An answer that cannot be written is an error of the turn, never an entry left
/// out. (Version 10 is also the version of resume by replay, R-27: the two land in it
/// together.)
///
/// Version 10 (stage 27, slice S1) settles every line resume by replay needs (see
/// [Version 10 lines](#version-10-lines) in the module documentation): the write-ahead `issue`
/// event before every input-bearing call that has no admission (an operation, `session.ask`
/// included; an approval or `declassify`; a program's `model.count_tokens`), the `timer` and
/// `sleep` events at every `with timeout` scope entry and every sleep or retry backoff, and the
/// lines a resumed turn writes: `resume`, `interrupted`, `honoured` and the `ended` outcome
/// `interrupted`. On load every entry but a session-cache hit's must have its write-ahead line
/// (an `admit` or an `issue`) before it. A version 8 or 9 tape still reads and replays; it holds
/// none of these lines, and a version 10 line in it is refused.
pub const TAPE_VERSION: u32 = 10;

/// The tape versions this library reads: its own, and versions 8 and 9, whose entries and
/// events version 10 only adds to.
pub const READS_TAPE_VERSIONS: [u32; 3] = [8, 9, TAPE_VERSION];

/// The tape versions a turn can be resumed from: only version 10, the first whose every
/// input-bearing call leaves a write-ahead line, so that a call that may have run can be told
/// from one never issued.
pub const RESUMES_TAPE_VERSIONS: [u32; 1] = [TAPE_VERSION];

/// The most examples a pool holds (`model.example_pool`).
pub const MAX_POOL: u32 = 10_000;
/// The most examples one selection takes (`model.examples`' `k`).
pub const MAX_SELECT: u32 = 16;

/// The most a tape may hold (chapter 07: 64 MiB per turn by default); recording stops beyond.
pub const MAX_TAPE_BYTES: usize = 64 * 1024 * 1024;

/// The most lines a tape may have.
pub const MAX_TAPE_LINES: usize = 1 << 20;

/// A response body above this many bytes is stored once, in a blob line.
pub const BLOB_THRESHOLD: usize = 1024;

/// The longest a path-like field of a tape may be (a frame path, a branch label, an effect key,
/// a construct id, a digest), in bytes and in `/`-segments. The interpreter never makes a longer
/// one: it refuses to open a frame or start a branch whose path would pass
/// [`MAX_RUN_PATH_BYTES`] or [`MAX_RUN_PATH_SEGMENTS`], which leave room for the suffixes the tape
/// adds (an effect's `/e<node>#<occurrence>`, a construct's `|c<site>#<occurrence>`). Harness
/// frames are at most `MAX_DEPTH` (32) elements; `with` blocks and concurrent constructs nest at
/// most the parser's nesting limit (256) within one function, but recursion can stack them, so
/// the run-time limit, not the grammar, is what bounds a path. An element is at most a name and
/// three 10-digit numbers.
pub const MAX_PATH_BYTES: usize = 16 * 1024;
pub const MAX_PATH_SEGMENTS: usize = 512;
/// The longest an event line may be: a few path-like fields and numbers.
pub const MAX_EVENT_LINE: usize = 4 * MAX_PATH_BYTES;

/// The most branches one turn may start, and the most `/`-segments their paths may have in
/// all. The scheduler ends a turn that would start more (`Invalid`), so a recording never holds
/// more distinct branch totals than this, and a tape that does is refused when it loads. The
/// width runs at most 64 branches at once; 131,072 started over a turn is far past any
/// fan-out a harness makes, and at 32 segments a path on average it bounds the step-cap check's
/// trie at about 4 million nodes (a few hundred MB at worst).
pub const MAX_TURN_BRANCHES: usize = 1 << 17;
pub const MAX_TURN_BRANCH_SEGMENTS: usize = 1 << 22;

/// The run-time limits on a frame or branch path (see [`MAX_PATH_BYTES`]).
pub const MAX_RUN_PATH_BYTES: usize = MAX_PATH_BYTES - 1024;
pub const MAX_RUN_PATH_SEGMENTS: usize = MAX_PATH_SEGMENTS - 8;

/// Refuses a path-like field over the bounds.
fn bounded(what: &str, s: &str) -> Result<(), String> {
    if s.len() > MAX_PATH_BYTES {
        return Err(format!(
            "a {what} of {} bytes, over the limit of {MAX_PATH_BYTES}",
            s.len()
        ));
    }
    // Counted with a byte scan that stops at the limit.
    let segments = s
        .bytes()
        .filter(|b| *b == b'/')
        .take(MAX_PATH_SEGMENTS)
        .count()
        + 1;
    if segments > MAX_PATH_SEGMENTS {
        return Err(format!(
            "a {what} of more than {MAX_PATH_SEGMENTS} segments"
        ));
    }
    Ok(())
}

/// Every path-like field of an event.
fn event_fields(ev: &Event) -> Vec<&str> {
    match ev {
        Event::Frame { path, parent, .. } => vec![path, parent],
        Event::Cap { node, frame, .. } => vec![node, frame],
        Event::Admit { key, frame, .. } | Event::Refuse { key, frame, .. } => vec![key, frame],
        Event::Wait { key } | Event::Complete { key, .. } => vec![key],
        Event::Steps { branch, .. }
        | Event::CancelPoint { branch, .. }
        | Event::TimeoutFired { branch, .. } => vec![branch],
        Event::Ended {
            key,
            outcome,
            digest,
        } => [key.as_str(), outcome]
            .into_iter()
            .chain(digest.as_deref())
            .collect(),
        Event::Reparent { key, owner } => vec![key, owner],
        Event::RaceWon { construct, .. }
        | Event::ParFailed { construct, .. }
        | Event::Skipped { construct, .. }
        | Event::FoldDeliver { construct, .. } => vec![construct],
        Event::CacheMiss { at, branch, cache } => vec![at, branch, cache],
        Event::CacheWait {
            at,
            branch,
            cache,
            producer,
        }
        | Event::CacheCycle {
            at,
            branch,
            cache,
            producer,
        } => vec![at, branch, cache, producer],
        Event::CacheHit {
            at,
            branch,
            cache,
            from,
        } => vec![at, branch, cache, from],
        Event::CacheDone { at, cache, outcome } => vec![at, cache, outcome],
        Event::CachePromote { at, cache, from } => vec![at, cache, from],
        Event::CacheLeave { at, cache } => vec![at, cache],
        Event::Clock { key, .. } | Event::Fit { key, .. } | Event::Select { key, .. } => {
            vec![key]
        }
        Event::StateRead { package, digest } => vec![package, digest],
        Event::Reading {
            key, frame, kind, ..
        } => vec![key, frame, kind],
        Event::Issue { key, builtin } => vec![key, builtin],
        Event::AgentRefuse { key, limiter } => vec![key, limiter],
        Event::Timer { branch, .. } | Event::Sleep { branch, .. } => vec![branch],
        Event::Interrupted { key, how } => vec![key, how],
        Event::Honoured { key } => vec![key],
        Event::Resume { .. } => Vec::new(),
    }
}

/// The `/`-prefixes of paths as trie nodes (node 0 is the empty prefix), built one segment at
/// a time so that every segment is hashed once.
#[derive(Default)]
struct PrefixTrie<'a> {
    nodes: HashMap<(u32, &'a str), u32>,
}

impl<'a> PrefixTrie<'a> {
    /// Inserts the segments below node `at`, pushing each prefix's node onto `ids`; returns
    /// the last node.
    fn insert_into(
        &mut self,
        mut at: u32,
        segments: impl Iterator<Item = &'a str>,
        ids: &mut Vec<u32>,
    ) -> u32 {
        for seg in segments {
            let next = u32::try_from(self.nodes.len() + 1).unwrap_or(u32::MAX);
            at = *self.nodes.entry((at, seg)).or_insert(next);
            ids.push(at);
        }
        at
    }

    fn find(&self, segments: impl Iterator<Item = &'a str>) -> Option<u32> {
        let mut at = 0;
        for seg in segments {
            at = *self.nodes.get(&(at, seg))?;
        }
        Some(at)
    }
}

/// Whether an error is labelled (by its message's labels, or by `sink::check` on its data),
/// and its label bits.
fn error_labels(e: &HostError) -> (bool, Labels) {
    match e {
        HostError::ToolFailed { message, data } => {
            let data_labels = crate::sink::check(data).err().unwrap_or(Labels::NONE);
            let labels = message.labels | data_labels | data.labels();
            (
                !message.labels.is_empty() || !data_labels.is_empty(),
                labels,
            )
        }
        HostError::ModelFailed { message } => (!message.labels.is_empty(), message.labels),
        _ => (false, Labels::NONE),
    }
}

/// Lower-case hex.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn blake3(bytes: &[u8]) -> Digest {
    Digest(crate::builtins::blake3::hash(bytes))
}

/// The digest of a host value, without its labels.
#[must_use]
pub fn value_digest(v: &Value) -> Digest {
    blake3(
        codec::encode(v, false)
            .map(|j| j.text())
            .unwrap_or_default()
            .as_bytes(),
    )
}

/// The plain BLAKE3 digest of a host value's body as the tape would store it (with its labels):
/// what a headless tape must never name a labelled body by.
#[must_use]
pub fn body_digest(v: &Value) -> Digest {
    blake3(
        codec::encode(v, true)
            .map(|j| j.text())
            .unwrap_or_default()
            .as_bytes(),
    )
}

/// HMAC-SHA-256: the redaction digest, keyed per session (chapter 03), so a low-entropy
/// secret is not revealed by its name.
#[must_use]
pub fn redaction_digest(key: &[u8; 32], data: &[u8]) -> Digest {
    let mut k = [0u8; 64];
    k[..32].copy_from_slice(key);
    let mut inner = Vec::with_capacity(64 + data.len());
    inner.extend(k.iter().map(|b| b ^ 0x36));
    inner.extend_from_slice(data);
    let ih = ratio_check::sha256(&inner);
    let mut outer = Vec::with_capacity(96);
    outer.extend(k.iter().map(|b| b ^ 0x5c));
    outer.extend_from_slice(&ih);
    Digest(ratio_check::sha256(&outer))
}

/// What the program reads of a recorded admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Admitted, with the effective `max_tokens` the request was sent with.
    Admit(Option<u64>),
    Refuse(BudgetKind),
}

/// Amounts on the tape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AmountsRec(pub Amounts);

impl From<Amounts> for AmountsRec {
    fn from(a: Amounts) -> Self {
        AmountsRec(a)
    }
}

/// An entry's main-conversation system prompt on a `frame` event, as
/// `{"kind":"replace"|"append","digest":"<blake3 hex>"}`: how the host applies it
/// ([`MainSystem`](crate::frame::MainSystem)) and the digest of its text. Replay checks both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemRec {
    /// `system_append` (the host keeps its own prompt) rather than `system` (it replaces it).
    pub append: bool,
    /// The BLAKE3 digest of the rendered text: 64 lower-case hex digits.
    pub digest: String,
}

impl SystemRec {
    fn of(m: &crate::frame::MainSystem) -> SystemRec {
        SystemRec {
            append: m.is_append(),
            digest: blake3(m.text().as_bytes()).hex(),
        }
    }

    fn kind(&self) -> &'static str {
        if self.append { "append" } else { "replace" }
    }

    fn to_j(&self) -> J {
        J::Obj(vec![
            ("kind".to_owned(), J::Str(self.kind().to_owned())),
            ("digest".to_owned(), J::Str(self.digest.clone())),
        ])
    }

    /// Exactly a kind and a digest, nothing else.
    fn from_j(j: &J) -> Option<SystemRec> {
        let J::Obj(m) = j else {
            return None;
        };
        let append = match j.str("kind")? {
            "replace" => false,
            "append" => true,
            _ => return None,
        };
        let d = j.str("digest")?;
        let hex = d.len() == 64
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        (m.len() == 2 && hex).then(|| SystemRec {
            append,
            digest: d.to_owned(),
        })
    }
}

/// A `model.fit`'s decision (the `fit` event): what the call decided, compared in replay with what
/// it recomputes from the recorded counts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FitRec {
    /// The number of units its prompt had.
    pub units: u32,
    /// The `tokens` it was asked to fit into.
    pub budget: u64,
    /// The units trimmed, by index (strictly increasing), and how: `dropped`, `truncated` or
    /// `summarised`.
    pub trims: Vec<(u32, String)>,
    /// The fitted prompt's final count.
    pub tokens: u64,
}

impl FitRec {
    fn to_j(&self) -> J {
        let n = |x: u64| J::Int(i64::try_from(x).unwrap_or(i64::MAX));
        J::Obj(vec![
            ("units".to_owned(), n(u64::from(self.units))),
            ("budget".to_owned(), n(self.budget)),
            (
                "trims".to_owned(),
                J::Arr(
                    self.trims
                        .iter()
                        .map(|(i, how)| J::Arr(vec![n(u64::from(*i)), J::Str(how.clone())]))
                        .collect(),
                ),
            ),
            ("tokens".to_owned(), n(self.tokens)),
        ])
    }

    /// Reads and checks the shape of a `fit` event's fields.
    fn from_j(j: &J) -> Result<FitRec, String> {
        let bad = |what: &str| format!("a malformed `fit` event: {what}");
        let units = j
            .uint("units")
            .filter(|u| *u <= crate::prompt::fit::MAX_UNITS as u64)
            .and_then(|u| u32::try_from(u).ok())
            .ok_or_else(|| bad("`units` is not a number from 0 to 512"))?;
        let budget = j.uint("budget").ok_or_else(|| bad("`budget`"))?;
        let tokens = j
            .uint("tokens")
            .filter(|t| *t <= budget)
            .ok_or_else(|| bad("`tokens` is not a count within `budget`"))?;
        let Some(J::Arr(items)) = j.get("trims") else {
            return Err(bad("`trims` is not a list"));
        };
        let mut trims: Vec<(u32, String)> = Vec::with_capacity(items.len().min(512));
        for t in items {
            let J::Arr(pair) = t else {
                return Err(bad("a trim is not `[index, how]`"));
            };
            let [J::Int(i), J::Str(how)] = pair.as_slice() else {
                return Err(bad("a trim is not `[index, how]`"));
            };
            let i = u32::try_from(*i)
                .ok()
                .filter(|i| *i < units)
                .ok_or_else(|| bad("a trim's index is not below `units`"))?;
            if trims.last().is_some_and(|(p, _)| *p >= i) {
                return Err(bad("the trim indexes are not strictly increasing"));
            }
            if crate::prompt::fit::How::named(how).is_none() {
                return Err(bad(
                    "a trim's `how` is not `dropped`, `truncated` or `summarised`",
                ));
            }
            trims.push((i, how.clone()));
        }
        Ok(FitRec {
            units,
            budget,
            trims,
            tokens,
        })
    }
}

/// A `model.examples`' choice (the `select` event): which examples of which pool, compared in
/// replay with what the call recomputes from the recorded embeddings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SelectRec {
    /// The digest (hex) of the pool chosen from.
    pub pool: String,
    /// The pool's size.
    pub n: u32,
    /// The indexes chosen, in rendering order.
    pub chosen: Vec<u32>,
}

impl SelectRec {
    /// Whether `other` is the same choice: the same pool size and indexes, and the same pool
    /// digest, unless either is keyed with a key the other side lacks (`k:?`, a headless tape
    /// replayed without its redaction key), which cannot be compared.
    #[must_use]
    pub fn same_choice(&self, other: &SelectRec) -> bool {
        let unkeyed = |d: &str| d == "k:?";
        self.n == other.n
            && self.chosen == other.chosen
            && (self.pool == other.pool || unkeyed(&self.pool) || unkeyed(&other.pool))
    }

    fn to_j(&self) -> J {
        J::Obj(vec![
            ("pool".to_owned(), J::Str(self.pool.clone())),
            ("n".to_owned(), J::Int(i64::from(self.n))),
            (
                "chosen".to_owned(),
                J::Arr(self.chosen.iter().map(|i| J::Int(i64::from(*i))).collect()),
            ),
        ])
    }

    /// Reads and checks the shape of a `select` event's fields.
    fn from_j(j: &J) -> Result<SelectRec, String> {
        let bad = |what: &str| format!("a malformed `select` event: {what}");
        // Plain BLAKE3 (64 hex digits), or, in a headless tape over labelled data, the keyed
        // form `k:` and 64 hex digits (`k:?` where no key was given).
        let digest = |d: &str| d.len() == 64 && d.bytes().all(|b| b.is_ascii_hexdigit());
        let pool = match j.get("pool") {
            Some(J::Str(d))
                if digest(d) || d == "k:?" || d.strip_prefix("k:").is_some_and(digest) =>
            {
                d.clone()
            }
            _ => return Err(bad("`pool` is not a digest")),
        };
        let n = j
            .uint("n")
            .filter(|n| (1..=u64::from(MAX_POOL)).contains(n))
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| bad("`n` is not a number from 1 to 10,000"))?;
        let Some(J::Arr(items)) = j.get("chosen") else {
            return Err(bad("`chosen` is not a list"));
        };
        if items.len() > MAX_SELECT as usize {
            return Err(bad("`chosen` holds more than 16 indexes"));
        }
        let mut chosen: Vec<u32> = Vec::with_capacity(items.len());
        for i in items {
            let J::Int(i) = i else {
                return Err(bad("an index is not a number"));
            };
            let i = u32::try_from(*i)
                .ok()
                .filter(|i| *i < n)
                .ok_or_else(|| bad("an index is not below `n`"))?;
            if chosen.contains(&i) {
                return Err(bad("an index is named twice"));
            }
            chosen.push(i);
        }
        Ok(SelectRec { pool, n, chosen })
    }
}

/// A scheduling event on the turn sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// A frame opened, with its ledgers' caps (the replay model is built from these).
    Frame {
        path: String,
        parent: String,
        caps: Caps,
        width: u32,
        /// An entry's main-conversation system prompt (stage 12).
        system: Option<SystemRec>,
    },
    /// An admission with its reservation and the inputs of its arithmetic.
    Admit {
        key: String,
        frame: String,
        held: AmountsRec,
        max: Option<u64>,
        model: Option<ModelCall>,
    },
    /// A cascade's `budget` node opened under `frame`'s, named `node` (the key of the
    /// cascade's first call), with its caps (`tokens`, `cost`, `model_calls`).
    Cap {
        node: String,
        frame: String,
        caps: Caps,
    },
    /// An admission that waited for the reply floor.
    Wait {
        key: String,
    },
    /// A refusal, with the inputs of its arithmetic.
    Refuse {
        key: String,
        frame: String,
        which: String,
        model: Option<ModelCall>,
        /// The cascade node `frame` names refused it itself (not an ancestor).
        by_cap: bool,
    },
    /// A spawn refused before issue by the configured agent cap of a frame (version 10).
    AgentRefuse {
        key: String,
        limiter: String,
    },
    Complete {
        key: String,
        actual: AmountsRec,
    },
    /// A branch's step total when it ended or was cancelled.
    Steps {
        branch: String,
        steps: u64,
    },
    /// Where a cancelled branch was cancelled.
    CancelPoint {
        branch: String,
        effects: u64,
        steps: u64,
    },
    /// How a cancelled call ended (`aborted`, `abandoned`, `drained`, `withdrawn`), and for a
    /// drained one the digest of its discarded response.
    Ended {
        key: String,
        outcome: String,
        digest: Option<String>,
    },
    /// An outstanding drain moved to another frame.
    Reparent {
        key: String,
        owner: String,
    },
    RaceWon {
        construct: String,
        index: u32,
    },
    ParFailed {
        construct: String,
        index: u32,
    },
    /// A timeout scope fired, at this point of its branch.
    TimeoutFired {
        branch: String,
        scope: u32,
        effects: u64,
        steps: u64,
    },
    /// A branch that never started because its construct was cancelled or decided.
    Skipped {
        construct: String,
        index: u32,
    },
    /// A `par_fold` with `order: completion` delivered this branch's outcome to `step`.
    FoldDeliver {
        construct: String,
        index: u32,
    },
    /// A cache lookup (`at`, by `branch`) missed and its branch became the key's producer.
    CacheMiss {
        at: String,
        branch: String,
        cache: String,
    },
    /// A lookup waits for the producer `producer` (its lookup's `at`).
    CacheWait {
        at: String,
        branch: String,
        cache: String,
        producer: String,
    },
    /// A lookup hit: the value of the producer `from`, or `store` (a session entry, whose
    /// value is the entry at `at`).
    CacheHit {
        at: String,
        branch: String,
        cache: String,
        from: String,
    },
    /// A lookup whose wait would close a wait-for cycle computed instead, unregistered.
    CacheCycle {
        at: String,
        branch: String,
        cache: String,
        producer: String,
    },
    /// The producer `at` ended: `ok`, `failed` or `cancelled`.
    CacheDone {
        at: String,
        cache: String,
        outcome: String,
    },
    /// After the producer `from` failed or was cancelled, the waiter `at` was promoted.
    CachePromote {
        at: String,
        cache: String,
        from: String,
    },
    /// The waiter `at` was cancelled: its wait ended.
    CacheLeave {
        at: String,
        cache: String,
    },
    /// A wall-clock reading (`time.now`, `time.since`, `time.today`).
    Clock {
        key: String,
        micros: i64,
        offset: i32,
    },
    /// The package state the turn starts from (its stored record, by digest; `none` without
    /// one): replay checks the replaying session's store holds the same, since state is read
    /// from that store and never from a tape.
    StateRead {
        package: String,
        digest: String,
    },
    /// A budget reading (`budget_left()`: `kind` `left`; `spent()`: `spent`) in `frame`.
    Reading {
        key: String,
        frame: String,
        kind: String,
        values: Caps,
    },
    /// A `model.fit`'s decision, under the call's key.
    Fit {
        key: String,
        rec: FitRec,
    },
    /// A `model.examples`' choice, under the call's key.
    Select {
        key: String,
        rec: SelectRec,
    },
    /// The write-ahead line of an input-bearing call that has no admission (an operation, an
    /// approval or `declassify`, a program's count), recorded just before the call is issued;
    /// `builtin` is the built-in's name as its request digest names it (version 10).
    Issue {
        key: String,
        builtin: String,
    },
    /// A `with timeout` scope `scope` of `branch` was entered, `us` microseconds after the turn
    /// started (version 10).
    Timer {
        branch: String,
        scope: u32,
        us: u64,
    },
    /// A sleep or retry backoff started at this point of `branch`, `us` microseconds after the
    /// turn started (version 10).
    Sleep {
        branch: String,
        effects: u64,
        steps: u64,
        us: u64,
    },
    /// A resumed turn's join: the continuation follows, `us` microseconds of wall time after
    /// the turn started (version 10).
    Resume {
        us: u64,
    },
    /// How a call open at the last `resume` was resolved: `answered`, `failed` or `reissued`
    /// (version 10).
    Interrupted {
        key: String,
        how: String,
    },
    /// A recorded approval or `declassify` answer honoured by a resume rather than asked again
    /// (version 10): an audit record, never an answer.
    Honoured {
        key: String,
    },
}

impl Event {
    /// An admission recorded under `key` (an effect's key, or `key~i` for the `i`th tool
    /// call one effect makes) in the frame at `frame`.
    pub(crate) fn admit_named(
        key: &str,
        frame: &str,
        r: &crate::frame::Reservation,
        model: Option<ModelCall>,
    ) -> Event {
        Event::Admit {
            key: key.to_owned(),
            frame: frame.to_owned(),
            held: r.held.into(),
            max: r.max_tokens,
            model,
        }
    }

    pub(crate) fn refuse_named(
        key: &str,
        frame: &str,
        which: BudgetKind,
        model: Option<ModelCall>,
    ) -> Event {
        Event::Refuse {
            key: key.to_owned(),
            frame: frame.to_owned(),
            which: which.name().to_owned(),
            model,
            by_cap: false,
        }
    }

    /// A line version 10 added: a tape of an earlier version holding one is refused.
    fn since_version_10(&self) -> bool {
        match self {
            Event::Issue { .. }
            | Event::AgentRefuse { .. }
            | Event::Timer { .. }
            | Event::Sleep { .. }
            | Event::Resume { .. }
            | Event::Interrupted { .. }
            | Event::Honoured { .. } => true,
            Event::Ended { outcome, .. } => outcome == "interrupted",
            _ => false,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Event::Frame { .. } => "frame",
            Event::Admit { .. } => "admit",
            Event::Cap { .. } => "cap",
            Event::Wait { .. } => "wait",
            Event::Refuse { .. } => "refuse",
            Event::AgentRefuse { .. } => "agent_refuse",
            Event::Complete { .. } => "complete",
            Event::Steps { .. } => "steps",
            Event::CancelPoint { .. } => "cancel",
            Event::Ended { .. } => "ended",
            Event::Reparent { .. } => "reparent",
            Event::RaceWon { .. } => "race_won",
            Event::ParFailed { .. } => "par_failed",
            Event::TimeoutFired { .. } => "timeout",
            Event::Skipped { .. } => "skipped",
            Event::FoldDeliver { .. } => "fold",
            Event::CacheMiss { .. } => "cache_miss",
            Event::CacheWait { .. } => "cache_wait",
            Event::CacheHit { .. } => "cache_hit",
            Event::CacheCycle { .. } => "cache_cycle",
            Event::CacheDone { .. } => "cache_done",
            Event::CachePromote { .. } => "cache_promote",
            Event::CacheLeave { .. } => "cache_leave",
            Event::Clock { .. } => "clock",
            Event::StateRead { .. } => "state",
            Event::Reading { .. } => "reading",
            Event::Fit { .. } => "fit",
            Event::Select { .. } => "select",
            Event::Issue { .. } => "issue",
            Event::Timer { .. } => "timer",
            Event::Sleep { .. } => "sleep",
            Event::Resume { .. } => "resume",
            Event::Interrupted { .. } => "interrupted",
            Event::Honoured { .. } => "honoured",
        }
    }

    fn to_j(&self, seq: u64) -> J {
        let mut m: Fields = vec![
            ("seq".to_owned(), jint(seq)),
            ("ev".to_owned(), jstr(self.name())),
        ];
        match self {
            Event::Frame { .. } | Event::Admit { .. } | Event::Cap { .. } => {
                self.put_frames(&mut m);
            }
            Event::Wait { .. }
            | Event::Refuse { .. }
            | Event::AgentRefuse { .. }
            | Event::Complete { .. }
            | Event::Issue { .. }
            | Event::Honoured { .. }
            | Event::Interrupted { .. } => self.put_calls(&mut m),
            Event::Steps { .. }
            | Event::CancelPoint { .. }
            | Event::Ended { .. }
            | Event::Reparent { .. }
            | Event::RaceWon { .. }
            | Event::ParFailed { .. }
            | Event::TimeoutFired { .. }
            | Event::Skipped { .. }
            | Event::FoldDeliver { .. } => self.put_branches(&mut m),
            Event::CacheMiss { .. }
            | Event::CacheWait { .. }
            | Event::CacheHit { .. }
            | Event::CacheCycle { .. }
            | Event::CacheDone { .. }
            | Event::CachePromote { .. }
            | Event::CacheLeave { .. } => self.put_caches(&mut m),
            Event::Clock { .. }
            | Event::StateRead { .. }
            | Event::Reading { .. }
            | Event::Fit { .. }
            | Event::Select { .. }
            | Event::Timer { .. }
            | Event::Sleep { .. }
            | Event::Resume { .. } => self.put_records(&mut m),
        }
        J::Obj(m)
    }

    /// The fields of a frame, admission or cascade event.
    fn put_frames(&self, m: &mut Fields) {
        match self {
            Event::Frame {
                path,
                parent,
                caps,
                width,
                system,
            } => {
                put(m, "path", jstr(path));
                put(m, "parent", jstr(parent));
                if let Some(d) = system {
                    put(m, "system", d.to_j());
                }
                put(m, "caps", caps_j(caps));
                put(m, "width", jint(u64::from(*width)));
            }
            Event::Admit {
                key,
                frame,
                held,
                max,
                model,
            } => {
                put(m, "key", jstr(key));
                put(m, "frame", jstr(frame));
                put(m, "held", amounts_j(&held.0));
                put(m, "max", max.map_or(J::Null, jint));
                if let Some(c) = model {
                    put(m, "model", model_j(c));
                }
            }
            Event::Cap { node, frame, caps } => {
                put(m, "node", jstr(node));
                put(m, "frame", jstr(frame));
                put(m, "caps", caps_j(caps));
            }
            _ => {}
        }
    }

    /// The fields of an event on one effect call.
    fn put_calls(&self, m: &mut Fields) {
        match self {
            Event::Wait { key } | Event::Honoured { key } => put(m, "key", jstr(key)),
            Event::Refuse {
                key,
                frame,
                which,
                model,
                by_cap,
            } => {
                put(m, "key", jstr(key));
                put(m, "frame", jstr(frame));
                put(m, "which", jstr(which));
                if let Some(c) = model {
                    put(m, "model", model_j(c));
                }
                if *by_cap {
                    put(m, "by", jstr("cap"));
                }
            }
            Event::AgentRefuse { key, limiter } => {
                put(m, "key", jstr(key));
                put(m, "limiter", jstr(limiter));
            }
            Event::Complete { key, actual } => {
                put(m, "key", jstr(key));
                put(m, "actual", amounts_j(&actual.0));
            }
            Event::Issue { key, builtin } => {
                put(m, "key", jstr(key));
                put(m, "b", jstr(builtin));
            }
            Event::Interrupted { key, how } => {
                put(m, "key", jstr(key));
                put(m, "how", jstr(how));
            }
            _ => {}
        }
    }

    /// The fields of a branch, outcome or construct event.
    fn put_branches(&self, m: &mut Fields) {
        match self {
            Event::Steps { branch, steps } => {
                put(m, "branch", jstr(branch));
                put(m, "steps", jint(*steps));
            }
            Event::CancelPoint {
                branch,
                effects,
                steps,
            } => {
                put(m, "branch", jstr(branch));
                put(m, "effects", jint(*effects));
                put(m, "steps", jint(*steps));
            }
            Event::Ended {
                key,
                outcome,
                digest,
            } => {
                put(m, "key", jstr(key));
                put(m, "outcome", jstr(outcome));
                if let Some(d) = digest {
                    put(m, "digest", jstr(d));
                }
            }
            Event::Reparent { key, owner } => {
                put(m, "key", jstr(key));
                put(m, "owner", jstr(owner));
            }
            Event::RaceWon { construct, index }
            | Event::ParFailed { construct, index }
            | Event::Skipped { construct, index }
            | Event::FoldDeliver { construct, index } => {
                put(m, "construct", jstr(construct));
                put(m, "index", jint(u64::from(*index)));
            }
            Event::TimeoutFired {
                branch,
                scope,
                effects,
                steps,
            } => {
                put(m, "branch", jstr(branch));
                put(m, "scope", jint(u64::from(*scope)));
                put(m, "effects", jint(*effects));
                put(m, "steps", jint(*steps));
            }
            _ => {}
        }
    }

    /// The fields of a cache event.
    fn put_caches(&self, m: &mut Fields) {
        match self {
            Event::CacheMiss { at, branch, cache } => {
                put(m, "at", jstr(at));
                put(m, "branch", jstr(branch));
                put(m, "cache", jstr(cache));
            }
            Event::CacheWait {
                at,
                branch,
                cache,
                producer,
            }
            | Event::CacheCycle {
                at,
                branch,
                cache,
                producer,
            } => {
                put(m, "at", jstr(at));
                put(m, "branch", jstr(branch));
                put(m, "cache", jstr(cache));
                put(m, "producer", jstr(producer));
            }
            Event::CacheHit {
                at,
                branch,
                cache,
                from,
            } => {
                put(m, "at", jstr(at));
                put(m, "branch", jstr(branch));
                put(m, "cache", jstr(cache));
                put(m, "from", jstr(from));
            }
            Event::CacheDone { at, cache, outcome } => {
                put(m, "at", jstr(at));
                put(m, "cache", jstr(cache));
                put(m, "outcome", jstr(outcome));
            }
            Event::CachePromote { at, cache, from } => {
                put(m, "at", jstr(at));
                put(m, "cache", jstr(cache));
                put(m, "from", jstr(from));
            }
            Event::CacheLeave { at, cache } => {
                put(m, "at", jstr(at));
                put(m, "cache", jstr(cache));
            }
            _ => {}
        }
    }

    /// The fields of a clock, state, reading, fit, select, timer or sleep event.
    fn put_records(&self, m: &mut Fields) {
        match self {
            Event::Clock {
                key,
                micros,
                offset,
            } => {
                put(m, "key", jstr(key));
                put(m, "micros", J::Int(*micros));
                put(m, "offset", J::Int(i64::from(*offset)));
            }
            Event::StateRead { package, digest } => {
                put(m, "package", jstr(package));
                put(m, "digest", jstr(digest));
            }
            Event::Reading {
                key,
                frame,
                kind,
                values,
            } => {
                put(m, "key", jstr(key));
                put(m, "frame", jstr(frame));
                put(m, "kind", jstr(kind));
                put(m, "values", caps_j(values));
            }
            Event::Fit { key, rec } => {
                put(m, "key", jstr(key));
                put_all(m, rec.to_j());
            }
            Event::Select { key, rec } => {
                put(m, "key", jstr(key));
                put_all(m, rec.to_j());
            }
            Event::Timer { branch, scope, us } => {
                put(m, "branch", jstr(branch));
                put(m, "scope", jint(u64::from(*scope)));
                put(m, "us", jint(*us));
            }
            Event::Sleep {
                branch,
                effects,
                steps,
                us,
            } => {
                put(m, "branch", jstr(branch));
                put(m, "effects", jint(*effects));
                put(m, "steps", jint(*steps));
                put(m, "us", jint(*us));
            }
            Event::Resume { us } => put(m, "us", jint(*us)),
            _ => {}
        }
    }

    fn from_j(j: &J) -> Result<Event, String> {
        let rec = Rec(j);
        let ev = j.str("ev").ok_or_else(|| rec.bad())?;
        for parse in [
            Event::frames_from,
            Event::calls_from,
            Event::branches_from,
            Event::caches_from,
            Event::records_from,
        ] {
            if let Some(event) = parse(ev, rec)? {
                return Ok(event);
            }
        }
        Err(rec.bad())
    }

    /// A frame, admission or cascade event, if `ev` names one.
    fn frames_from(ev: &str, r: Rec<'_>) -> Result<Option<Event>, String> {
        let j = r.0;
        Ok(Some(match ev {
            "frame" => Event::Frame {
                path: r.s("path")?,
                parent: r.s("parent")?,
                caps: j.get("caps").map(caps_from).ok_or_else(|| r.bad())??,
                width: r.u32("width")?,
                system: match j.get("system") {
                    None => None,
                    Some(d) => Some(SystemRec::from_j(d).ok_or_else(|| r.bad())?),
                },
            },
            "admit" => Event::Admit {
                key: r.s("key")?,
                frame: r.s("frame")?,
                held: AmountsRec(j.get("held").map(amounts_from).ok_or_else(|| r.bad())??),
                max: match j.get("max") {
                    Some(J::Null) | None => None,
                    Some(_) => Some(r.u("max")?),
                },
                model: j.get("model").map(model_from).transpose()?,
            },
            "cap" => {
                let caps = j.get("caps").map(caps_from).ok_or_else(|| r.bad())??;
                // A cascade's node caps `tokens`, `cost` and `model_calls` only.
                if caps.steps.is_some() || caps.wall.is_some() || caps.tool_calls.is_some() {
                    return Err(r.bad());
                }
                Event::Cap {
                    node: r.s("node")?,
                    frame: r.s("frame")?,
                    caps,
                }
            }
            _ => return Ok(None),
        }))
    }

    /// An event on one effect call, if `ev` names one.
    fn calls_from(ev: &str, r: Rec<'_>) -> Result<Option<Event>, String> {
        let j = r.0;
        Ok(Some(match ev {
            "wait" => Event::Wait { key: r.s("key")? },
            "refuse" => Event::Refuse {
                key: r.s("key")?,
                frame: r.s("frame")?,
                which: r.s("which")?,
                model: j.get("model").map(model_from).transpose()?,
                by_cap: match j.get("by") {
                    None => false,
                    Some(J::Str(b)) if b == "cap" => true,
                    Some(_) => return Err(r.bad()),
                },
            },
            "agent_refuse" => Event::AgentRefuse {
                key: r.s("key")?,
                limiter: r.s("limiter")?,
            },
            "complete" => Event::Complete {
                key: r.s("key")?,
                actual: AmountsRec(j.get("actual").map(amounts_from).ok_or_else(|| r.bad())??),
            },
            "issue" => Event::Issue {
                key: r.s("key")?,
                builtin: r
                    .s("b")
                    .ok()
                    .filter(|b| builtin_named(b))
                    .ok_or_else(|| r.bad())?,
            },
            "interrupted" => Event::Interrupted {
                key: r.s("key")?,
                how: r
                    .s("how")
                    .ok()
                    .filter(|h| matches!(h.as_str(), "answered" | "failed" | "reissued"))
                    .ok_or_else(|| r.bad())?,
            },
            "honoured" => Event::Honoured { key: r.s("key")? },
            _ => return Ok(None),
        }))
    }

    /// A branch, outcome or construct event, if `ev` names one.
    fn branches_from(ev: &str, r: Rec<'_>) -> Result<Option<Event>, String> {
        let j = r.0;
        Ok(Some(match ev {
            "steps" => Event::Steps {
                branch: r.s("branch")?,
                steps: r.u("steps")?,
            },
            "cancel" => Event::CancelPoint {
                branch: r.s("branch")?,
                effects: r.u("effects")?,
                steps: r.u("steps")?,
            },
            "ended" => Event::Ended {
                key: r.s("key")?,
                outcome: r.s("outcome")?,
                digest: j.str("digest").map(str::to_owned),
            },
            "reparent" => Event::Reparent {
                key: r.s("key")?,
                owner: r.s("owner")?,
            },
            "race_won" => Event::RaceWon {
                construct: r.s("construct")?,
                index: r.u32("index")?,
            },
            "par_failed" => Event::ParFailed {
                construct: r.s("construct")?,
                index: r.u32("index")?,
            },
            "timeout" => Event::TimeoutFired {
                branch: r.s("branch")?,
                scope: r.u32("scope")?,
                effects: r.u("effects")?,
                steps: r.u("steps")?,
            },
            "skipped" => Event::Skipped {
                construct: r.s("construct")?,
                index: r.u32("index")?,
            },
            "fold" => Event::FoldDeliver {
                construct: r.s("construct")?,
                index: r.u32("index")?,
            },
            _ => return Ok(None),
        }))
    }

    /// A cache event, if `ev` names one.
    fn caches_from(ev: &str, r: Rec<'_>) -> Result<Option<Event>, String> {
        Ok(Some(match ev {
            "cache_miss" => Event::CacheMiss {
                at: r.s("at")?,
                branch: r.s("branch")?,
                cache: r.s("cache")?,
            },
            "cache_wait" => Event::CacheWait {
                at: r.s("at")?,
                branch: r.s("branch")?,
                cache: r.s("cache")?,
                producer: r.s("producer")?,
            },
            "cache_cycle" => Event::CacheCycle {
                at: r.s("at")?,
                branch: r.s("branch")?,
                cache: r.s("cache")?,
                producer: r.s("producer")?,
            },
            "cache_hit" => Event::CacheHit {
                at: r.s("at")?,
                branch: r.s("branch")?,
                cache: r.s("cache")?,
                from: r.s("from")?,
            },
            "cache_done" => Event::CacheDone {
                at: r.s("at")?,
                cache: r.s("cache")?,
                outcome: r.s("outcome")?,
            },
            "cache_promote" => Event::CachePromote {
                at: r.s("at")?,
                cache: r.s("cache")?,
                from: r.s("from")?,
            },
            "cache_leave" => Event::CacheLeave {
                at: r.s("at")?,
                cache: r.s("cache")?,
            },
            _ => return Ok(None),
        }))
    }

    /// A clock, state, reading, fit, select, timer or sleep event, if `ev` names one.
    fn records_from(ev: &str, r: Rec<'_>) -> Result<Option<Event>, String> {
        let j = r.0;
        Ok(Some(match ev {
            "clock" => Event::Clock {
                key: r.s("key")?,
                micros: j.int("micros").ok_or_else(|| r.bad())?,
                offset: j
                    .int("offset")
                    .and_then(|o| i32::try_from(o).ok())
                    .filter(|o| o.abs() <= 24 * 60)
                    .ok_or_else(|| r.bad())?,
            },
            "state" => Event::StateRead {
                package: r.s("package")?,
                digest: r.s("digest")?,
            },
            "reading" => Event::Reading {
                key: r.s("key")?,
                frame: r.s("frame")?,
                kind: r
                    .s("kind")
                    .ok()
                    .filter(|k| k == "left" || k == "spent")
                    .ok_or_else(|| r.bad())?,
                values: j.get("values").map(caps_from).ok_or_else(|| r.bad())??,
            },
            "fit" => Event::Fit {
                key: r.s("key")?,
                rec: FitRec::from_j(j)?,
            },
            "select" => Event::Select {
                key: r.s("key")?,
                rec: SelectRec::from_j(j)?,
            },
            "timer" => Event::Timer {
                branch: r.s("branch")?,
                scope: r.u32("scope")?,
                us: r.u("us")?,
            },
            "sleep" => Event::Sleep {
                branch: r.s("branch")?,
                effects: r.u("effects")?,
                steps: r.u("steps")?,
                us: r.u("us")?,
            },
            "resume" => Event::Resume { us: r.u("us")? },
            _ => return Ok(None),
        }))
    }
}

/// An event's fields as they are written.
type Fields = Vec<(String, J)>;

fn put(m: &mut Fields, k: &str, v: J) {
    m.push((k.to_owned(), v));
}

/// Appends every field of the object `j`.
fn put_all(m: &mut Fields, j: J) {
    if let J::Obj(fields) = j {
        m.extend(fields);
    }
}

fn jstr(x: &str) -> J {
    J::Str(x.to_owned())
}

fn jint(x: u64) -> J {
    J::Int(i64::try_from(x).unwrap_or(i64::MAX))
}

/// An event's JSON object, read field by field: each failure is the same malformed event.
#[derive(Clone, Copy)]
struct Rec<'a>(&'a J);

impl Rec<'_> {
    fn bad(self) -> String {
        format!(
            "a malformed event: {}",
            self.0.text().chars().take(200).collect::<String>()
        )
    }

    fn s(self, k: &str) -> Result<String, String> {
        self.0.str(k).map(str::to_owned).ok_or_else(|| self.bad())
    }

    fn u(self, k: &str) -> Result<u64, String> {
        self.0.uint(k).ok_or_else(|| self.bad())
    }

    fn u32(self, k: &str) -> Result<u32, String> {
        self.u(k)
            .and_then(|x| u32::try_from(x).map_err(|_| self.bad()))
    }
}

/// The longest built-in name an `issue` event may carry.
pub const MAX_BUILTIN_NAME: usize = 256;

/// Whether `b` can be a built-in's name: 1 to [`MAX_BUILTIN_NAME`] bytes of ASCII letters,
/// digits, `_` and `.`.
fn builtin_named(b: &str) -> bool {
    !b.is_empty()
        && b.len() <= MAX_BUILTIN_NAME
        && b.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'.')
}

impl fmt::Display for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut j = self.to_j(0);
        if let J::Obj(m) = &mut j {
            m.remove(0);
        }
        f.write_str(&j.text())
    }
}

fn opt_j(x: Option<u64>) -> J {
    x.map_or(J::Null, |x| J::Int(i64::try_from(x).unwrap_or(i64::MAX)))
}

fn opt_from(j: &J, k: &str) -> Result<Option<u64>, String> {
    match j.get(k) {
        None | Some(J::Null) => Ok(None),
        Some(J::Int(i)) => u64::try_from(*i)
            .map(Some)
            .map_err(|_| "a negative amount".to_owned()),
        Some(_) => Err("a malformed amount".to_owned()),
    }
}

fn caps_j(c: &Caps) -> J {
    J::Obj(
        [
            ("tokens", c.tokens),
            ("cost", c.cost),
            ("wall", c.wall),
            ("steps", c.steps),
            ("model_calls", c.model_calls),
            ("tool_calls", c.tool_calls),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), opt_j(v)))
        .collect(),
    )
}

fn caps_from(j: &J) -> Result<Caps, String> {
    Ok(Caps {
        tokens: opt_from(j, "tokens")?,
        cost: opt_from(j, "cost")?,
        wall: opt_from(j, "wall")?,
        steps: opt_from(j, "steps")?,
        model_calls: opt_from(j, "model_calls")?,
        tool_calls: opt_from(j, "tool_calls")?,
    })
}

fn amounts_j(a: &Amounts) -> J {
    caps_j(&Caps {
        tokens: Some(a.tokens),
        cost: Some(a.cost),
        wall: None,
        steps: Some(a.steps),
        model_calls: Some(a.model_calls),
        tool_calls: Some(a.tool_calls),
    })
}

fn amounts_from(j: &J) -> Result<Amounts, String> {
    let c = caps_from(j)?;
    Ok(Amounts {
        tokens: c.tokens.unwrap_or(0),
        cost: c.cost.unwrap_or(0),
        steps: c.steps.unwrap_or(0),
        model_calls: c.model_calls.unwrap_or(0),
        tool_calls: c.tool_calls.unwrap_or(0),
    })
}

fn model_j(c: &ModelCall) -> J {
    let mut m = vec![
        ("input".to_owned(), opt_j(Some(c.input))),
        ("requested".to_owned(), opt_j(c.max_tokens)),
        ("max_output".to_owned(), opt_j(c.card.max_output)),
        ("window".to_owned(), opt_j(c.card.window)),
        ("local".to_owned(), J::Bool(c.card.local)),
        ("min_reply".to_owned(), opt_j(Some(c.min_reply))),
        (
            "structured".to_owned(),
            J::Str(c.card.structured.name().to_owned()),
        ),
        ("logprobs".to_owned(), J::Bool(c.card.logprobs)),
    ];
    if let Some(p) = c.card.prices {
        m.push(("price_in".to_owned(), opt_j(Some(p.input))));
        m.push(("price_out".to_owned(), opt_j(Some(p.output))));
    }
    J::Obj(m)
}

fn model_from(j: &J) -> Result<ModelCall, String> {
    let prices = match (opt_from(j, "price_in")?, opt_from(j, "price_out")?) {
        (Some(input), Some(output)) => Some(Prices { input, output }),
        _ => None,
    };
    let structured = match j.get("structured") {
        None => Structured::None,
        Some(J::Str(s)) => {
            Structured::named(s).ok_or_else(|| format!("an unknown `structured` {s:?}"))?
        }
        Some(_) => return Err("a `structured` that is not a name".to_owned()),
    };
    let logprobs = match j.get("logprobs") {
        None | Some(J::Bool(false)) => false,
        Some(J::Bool(true)) => true,
        Some(_) => return Err("a `logprobs` that is not a Boolean".to_owned()),
    };
    Ok(ModelCall {
        input: opt_from(j, "input")?.unwrap_or(0),
        max_tokens: opt_from(j, "requested")?,
        card: Card {
            max_output: opt_from(j, "max_output")?,
            window: opt_from(j, "window")?,
            prices,
            local: matches!(j.get("local"), Some(J::Bool(true))),
            structured,
            logprobs,
            // Not recorded: no admission reads it.
            thinking_cap: false,
            reasoning_stream: false,
        },
        min_reply: opt_from(j, "min_reply")?.unwrap_or(crate::frame::MIN_REPLY_TOKENS),
    })
}

/// The scheduler's side of the tape: what it records, and what it asks in replay.
/// [`TapeHost`] implements it.
pub trait Tape: Send + Sync {
    /// Whether this is a replay.
    fn replaying(&self) -> bool;

    /// Whether this is an active prefix replay.
    fn resuming(&self) -> bool {
        false
    }

    /// Describes the earliest unconsumed prefix line.
    fn first_unreached(&self) -> Option<String> {
        None
    }

    /// Whether the unconsumed prefix contains work in this branch or its descendants.
    /// The path accepts tape labels and frame and branch segments separated by `/`.
    fn resume_has_branch(&self, path: &str) -> bool {
        let _ = path;
        true
    }

    /// Durably joins an exhausted resume prefix to its continuation.
    ///
    /// # Errors
    /// Returns an error if the switch is unavailable or cannot be stored.
    fn switch_live(&self) -> Result<(), String> {
        Err("this tape is not a resume".into())
    }

    /// Original turn age at replay start.
    fn elapsed_before(&self) -> Duration {
        Duration::ZERO
    }

    /// Consumes a matching event at its actual replay point.
    fn consume_prefix_event(&self, event: &Event) -> bool {
        let _ = event;
        false
    }

    /// Returns the recorded step total's sequence without consuming it.
    fn resume_steps_sequence(&self, branch: &str) -> Option<u64> {
        let _ = branch;
        None
    }

    /// Consumes a recorded scope entry and returns its start time.
    fn timer_entered(&self, branch: &str, scope: u32) -> Option<Duration> {
        let _ = (branch, scope);
        None
    }

    /// Consumes a recorded sleep entry and returns its start time.
    fn sleep_started(&self, branch: &str, point: (u64, u64)) -> Option<Duration> {
        let _ = (branch, point);
        None
    }

    /// Whether a recorded sleep is followed by branch progress.
    fn sleep_followed_by_progress(&self, branch: &str, point: (u64, u64)) -> bool {
        let _ = (branch, point);
        false
    }

    /// Consumes one recorded fold delivery.
    fn consume_prefix_fold(&self, construct: &str, index: u32) -> bool {
        let _ = (construct, index);
        false
    }

    /// Consumes the recorded admission stage of a reached call.
    fn consume_prefix_admission(&self, key: &str) {
        let _ = key;
    }

    /// Whether this call has a recorded answer.
    fn prefix_has_entry(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Whether this call was open at the cut.
    fn prefix_is_open(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Returns the latest write-ahead sequence of an open call.
    fn prefix_open_issued(&self, key: &str) -> Option<u64> {
        let _ = key;
        None
    }

    /// Returns the open call's admission count since its last wait.
    fn prefix_admitted_count(&self, key: &str) -> usize {
        let _ = key;
        0
    }

    /// Whether the latest attempt was refused.
    fn prefix_refused(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Whether this reservation still holds its recorded admission.
    fn prefix_held(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Supplies the resolution policy for a verified resumed turn.
    fn resume_resolver(&self) -> Option<&dyn Resolver> {
        None
    }

    /// Returns earlier completed reservations, optionally including the latest per key.
    fn replayed_charges(&self, key: &str, include_latest: bool) -> Vec<(String, Amounts)> {
        let _ = (key, include_latest);
        Vec::new()
    }

    /// Whether a verified interruption failed this call before its entry was stored.
    fn prefix_interruption_failed(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Whether the open call was reparented while draining on the prefix.
    fn prefix_reparented(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Peeks at a call's recorded terminal outcome without consuming it.
    fn prefix_end_outcome(&self, key: &str) -> Option<String> {
        let _ = key;
        None
    }

    /// Whether the prefix contains the answer of a drained, discarded call.
    fn prefix_has_discarded_answer(&self, key: &str) -> bool {
        let _ = key;
        false
    }

    /// Consumes a verified answer at a recorded cancellation without delivering it.
    /// Returns its terminal event when the prefix stops just before that event.
    ///
    /// # Errors
    /// Returns an error if the tape has no answer or the request does not match.
    fn consume_prefix_discarded_answer(
        &self,
        req: &EffectRequest,
    ) -> Result<Option<Event>, String> {
        Err(format!(
            "the tape has no answer for cancelled call `{}`",
            req.key()
        ))
    }

    /// Peeks at the latest admission's completion without consuming it.
    fn prefix_completed(&self, key: &str) -> Option<Amounts> {
        let _ = key;
        None
    }

    /// Returns a previously recorded approval only with resolver attestation.
    fn honour(&self, frame: &FrameCtx, req: &EffectRequest) -> Option<bool> {
        let _ = (frame, req);
        None
    }

    /// Consumes a matching full-mode output. False lets the scheduler hold the output.
    ///
    /// # Errors
    /// Returns an error if the output differs from a recorded output.
    fn resume_output(&self, event: &RatioEvent) -> Result<bool, String> {
        let _ = event;
        Ok(false)
    }

    /// Returns a counter for lines consumed along a branch.
    fn resume_progress(&self, branch: &str) -> u64 {
        let _ = branch;
        0
    }
    /// The turn starts, with its seed and the session's frame.
    fn turn_start(&self, seed: [u8; 32], root: &FrameCtx);
    /// The turn's exact selected tune overlay, if any.
    fn turn_start_with_overlay(
        &self,
        seed: [u8; 32],
        root: &FrameCtx,
        overlay: Option<crate::overlay::Pin>,
    ) {
        let _ = overlay;
        self.turn_start(seed, root);
    }
    /// The prepared program the turn runs: a recording writes the enum values of host answers
    /// by their names in it, and a replay restores them in it.
    fn program(&self, program: &Arc<Prepared>) {
        let _ = program;
    }
    /// Appends a scheduling event to the turn sequence (record mode).
    fn record(&self, ev: Event);
    /// Whether a private host call may launch after recording its write-ahead event.
    /// Streaming recorders must return false once the sink loses any part of the turn.
    fn private_launch_available(&self) -> bool {
        true
    }
    /// An output-only effect (in `full` mode, a digest-only entry; in replay, checked).
    fn output(&self, ev: &RatioEvent);
    /// An input-bearing effect was answered (record mode: its entry; a drained call's
    /// discarded answer too).
    ///
    /// # Errors
    ///
    /// When the replay diverged.
    fn answered(
        &self,
        req: &EffectRequest,
        result: &Result<Value, HostError>,
    ) -> Result<(), String>;
    /// Verifies historical refinement successes when cancellation skips the host future.
    /// Private operations must match the host journal, and locked model replies must have
    /// constrained completion metadata for the rebuilt request.
    ///
    /// # Errors
    ///
    /// On missing or mismatched evidence for a historical success.
    fn verify_cancelled_refinement(&self, req: &EffectRequest) -> Result<(), String> {
        Err(format!(
            "the tape cannot verify cancelled refinement at `{}`",
            req.key()
        ))
    }

    /// The recorded admission under `key` (replay): an effect's key, or `key~i`.
    fn admission_named(&self, key: &str) -> Option<Decision>;
    /// The frame (or cascade node) the recorded admission or refusal of `key` names (replay).
    fn admitted_in(&self, key: &str) -> Option<String>;
    /// What the admission recorded under `key` held (replay): the replay holds the same on
    /// its own ledgers.
    fn held_named(&self, key: &str) -> Option<Amounts>;
    /// What the completion recorded under `key` charged (replay): the replay charges the
    /// same, whatever the replaying host reports. `None` (and, for a replaying tape, a
    /// divergence) when the tape has no completion under `key`.
    fn completed_named(&self, key: &str) -> Option<Amounts>;
    /// The room the frame `path` opens with (replay): what its parent's ledgers had left at
    /// its `frame` event, rebuilt from the tape's ledger events in sequence order, so a frame
    /// opens with its recorded budgets whatever order the replay resolved its siblings in;
    /// `steps` and `wall`, which the turn sequence does not carry, are the tape's caps.
    fn frame_room(&self, path: &str) -> Option<Caps>;
    /// The recorded outcome of spawn admission, when the tape carries issue lines.
    /// An interrupted prefix can establish admission once an issue is present.
    fn replayed_agent_admission(&self, _key: &EffectKey) -> Option<bool> {
        None
    }
    /// The opened frame that refused this spawn, if a refusal was recorded.
    fn replayed_agent_refusal(&self, _key: &EffectKey) -> Option<&str> {
        None
    }
    /// Checks and consumes a recorded spawn refusal. A marker may be consumed only once.
    fn consume_agent_refusal(&self, _key: &EffectKey, _limiter: &str) -> bool {
        false
    }
    /// The recorded cancellation point of a branch (replay).
    fn cancel_point(&self, branch: &str) -> Option<(u64, u64)>;
    /// Where a branch's timeout scope fired (replay).
    fn timeout_point(&self, branch: &str, scope: u32) -> Option<(u64, u64)>;
    /// Whether branch `index` of a construct never started (replay).
    fn skipped(&self, construct: &str, index: u32) -> bool;
    /// The recorded winner of a race (replay).
    fn winner(&self, construct: &str) -> Option<u32>;
    /// The recorded first failing branch of a `par` (replay).
    fn first_failure(&self, construct: &str) -> Option<u32>;
    /// A branch's recorded step total (replay): the branch is capped there.
    fn step_total(&self, branch: &str) -> Option<u64>;
    /// Checks a branch's step total against the recorded one (replay).
    ///
    /// # Errors
    ///
    /// On a mismatch.
    fn check_steps(&self, branch: &str, steps: u64) -> Result<(), String>;
    /// Checks that a call cancelled at its point has a recorded outcome (replay).
    ///
    /// # Errors
    ///
    /// When it has none.
    fn check_ended(&self, key: &EffectKey) -> Result<(), String>;
    /// A divergence found by the tape host itself.
    fn divergence(&self) -> Option<String>;
    /// Checks that a replayed stream was charged the usage it was taped with (replay).
    ///
    /// # Errors
    ///
    /// When the charge differs.
    fn check_stream_usage(&self, key: &str, charged: crate::host::Usage) -> Result<(), String> {
        let _ = (key, charged);
        Ok(())
    }
    /// The digest of a host value as this tape names it: keyed when the value is labelled
    /// and the tape headless.
    fn value_digest(&self, v: &Value) -> String;
    /// The turn ended: record or compare the reply digest.
    ///
    /// # Errors
    ///
    /// When the replay's reply digest differs from the recorded one.
    fn turn_end(&self, outcome: &Outcome, program: &Prepared) -> Result<(), String>;
    /// A digest of `text` as this tape names it (keyed when it covers labelled data in a
    /// headless tape): how cache keys are named.
    fn name(&self, text: &str, labelled: bool) -> String;
    /// The recorded decision of the cache lookup `at` (replay).
    fn cache_decision(&self, at: &str) -> Option<CacheDecision>;
    /// How the producer `at` ended (replay): `ok`, `failed` or `cancelled`.
    fn cache_outcome(&self, at: &str) -> Option<String>;
    /// The waiter promoted after the producer `from` failed (replay).
    fn cache_promotion(&self, from: &str) -> Option<String>;
    /// Records a session-cache hit's value (its labelled JSON) under the lookup `at`.
    fn cache_value(&self, at: &str, text: &str, labels: Labels);
    /// The recorded value of a session-cache hit (replay): `Err` when it cannot be read (a
    /// labelled value redacted from a headless tape).
    fn cached_value(&self, at: &str) -> Option<Result<(String, Labels), String>>;
    /// A `par_fold`'s recorded completion-order deliveries (replay).
    fn fold_order(&self, construct: &str) -> Vec<u32>;
    /// A recorded wall-clock reading (replay).
    fn clock(&self, key: &str) -> Option<(i64, i32)>;
    /// A recorded budget reading (replay), verified against the rebuilt ledgers at load.
    fn reading(&self, key: &str) -> Option<Caps>;
    /// A `model.fit`'s recorded decision (replay), its shape checked at load.
    fn fit(&self, _key: &str) -> Option<FitRec> {
        None
    }
    /// A `model.examples`' recorded choice (replay), its shape checked at load.
    fn select(&self, _key: &str) -> Option<SelectRec> {
        None
    }
    /// The recorded digest of a package's stored state at the start of the turn (replay).
    fn state_read(&self, package: &str) -> Option<String>;
    /// A cascade node's recorded opening (replay): its frame and caps.
    fn cap(&self, _node: &str) -> Option<(String, Caps)> {
        None
    }
    /// Whether the recorded refusal of `key` was its cascade node's own (replay).
    fn cap_refused(&self, _key: &str) -> bool {
        false
    }
    /// Checks a rated call's resolved model against the `model` its entry recorded (replay):
    /// a replaying host that resolves the model to another name diverges.
    ///
    /// # Errors
    ///
    /// The divergence, which the tape also records.
    fn check_rated_model(&self, _key: &str, _model: &str) -> Result<(), String> {
        Ok(())
    }
    /// The model card recorded with the admission of `key` (replay; slice D).
    fn admitted_card(&self, _key: &str) -> Option<Card> {
        None
    }
    /// Records a divergence the scheduler found (replay): the first one is the replay's
    /// reported cause ([`Tape::divergence`]).
    fn note_divergence(&self, _message: &str) {}
}

/// A cache lookup's recorded decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CacheDecision {
    Miss,
    Wait { producer: String },
    Hit { from: String },
    Cycle,
}

/// How a turn is recorded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RecordMode {
    /// Entries for input-bearing effects only.
    #[default]
    Default,
    /// Also a digest-only entry for each output-only effect, checked where it happens.
    Full,
}

/// Recording options. The session's redaction key is required: every digest over labelled
/// data in a headless tape is keyed with it ([`redaction_digest`]), so a digest cannot be
/// tested against guesses of a low-entropy secret.
#[derive(Clone, Copy, Debug)]
pub struct RecordOptions {
    pub mode: RecordMode,
    /// A headless tape file: labelled bodies are not stored, only named by the redaction
    /// digest, and digests over labelled data are keyed.
    pub headless: bool,
    redaction_key: [u8; 32],
    max_bytes: usize,
}

impl RecordOptions {
    /// Default-mode, non-headless recording, with the session's redaction key (Imperium's
    /// per-session HMAC key).
    ///
    /// # Errors
    ///
    /// An all-zero key, which keys nothing.
    pub fn new(redaction_key: [u8; 32]) -> Result<RecordOptions, TapeError> {
        if redaction_key == [0; 32] {
            return Err(TapeError("an all-zero redaction key".to_owned()));
        }
        Ok(RecordOptions {
            mode: RecordMode::Default,
            headless: false,
            redaction_key,
            max_bytes: MAX_TAPE_BYTES,
        })
    }

    /// A smaller size limit than [`MAX_TAPE_BYTES`] (never a larger one).
    #[must_use]
    pub fn limit(mut self, bytes: usize) -> RecordOptions {
        self.max_bytes = bytes.min(MAX_TAPE_BYTES);
        self
    }

    #[must_use]
    pub fn mode(mut self, mode: RecordMode) -> RecordOptions {
        self.mode = mode;
        self
    }

    #[must_use]
    pub fn headless(mut self, headless: bool) -> RecordOptions {
        self.headless = headless;
        self
    }
}

/// Replay options.
#[derive(Clone, Copy, Debug, Default)]
pub struct ReplayOptions {
    /// The session's redaction key, to check the keyed digests of a headless tape (without
    /// it, a labelled request of a headless tape cannot be matched).
    pub redaction_key: Option<[u8; 32]>,
    /// Fall through to a live call on a request digest mismatch or a missing entry.
    /// Evaluations, private refinement operations, locked replies and portable delegation
    /// require a usable tape entry.
    pub lenient: bool,
    /// Resolve effects in an order permuted by this seed (each answer waits a pseudo-random
    /// number of polls), to show replay does not depend on resolution order.
    pub permute: Option<u64>,
}

/// Why a tape could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TapeError(pub String);

impl fmt::Display for TapeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "the tape cannot be replayed: {}", self.0)
    }
}

impl std::error::Error for TapeError {}

/// An entry: the request digest and the response (or where it is).
#[derive(Clone, Debug)]
struct Entry {
    req: String,
    res: Res,
    /// A `model.stream` entry (`"t": "stream"`): checked field by field on load.
    stream: bool,
}

#[derive(Clone, Debug)]
enum Res {
    Value(J),
    Error(J),
    Blob {
        name: String,
        labels: Labels,
    },
    /// An error whose body is in a blob (or, labelled in a headless tape, nowhere), with its
    /// label bits.
    ErrorBlob {
        name: String,
        labels: Labels,
    },
}

/// A tape as loaded for replay.
#[derive(Debug, Default)]
struct Loaded {
    /// The tape's format version (one of [`READS_TAPE_VERSIONS`]).
    version: u32,
    seed: [u8; 32],
    headless: bool,
    mode: RecordMode,
    root: String,
    root_caps: Caps,
    root_width: u32,
    overlay: Option<crate::overlay::Pin>,
    entries: HashMap<String, Entry>,
    /// Where each entry is among the events: the number of events before its line.
    entry_at: HashMap<String, usize>,
    blobs: HashMap<String, Option<String>>,
    events: Vec<Event>,
    /// The parsed sequence number of each event.
    event_sequences: Vec<u64>,
    admissions: HashMap<String, Decision>,
    /// What the latest admission held, by reservation key.
    held: HashMap<String, Amounts>,
    /// What that admission charged, if it completed.
    completed: HashMap<String, Amounts>,
    /// The frame (or cascade node) each admission and refusal names, by key.
    admitted_in: HashMap<String, String>,
    /// The room each frame opens with in replay, by its path (see [`Tape::frame_room`]).
    rooms: HashMap<String, Caps>,
    issued_operations: HashSet<String>,
    agent_refusals: HashMap<String, String>,
    portable_delegation_sites: HashSet<String>,
    cancels: HashMap<String, (u64, u64)>,
    timeouts: HashMap<(String, u32), (u64, u64)>,
    skipped: HashSet<(String, u32)>,
    winners: HashMap<String, u32>,
    failures: HashMap<String, u32>,
    steps: HashMap<String, u64>,
    ended: HashMap<String, (String, Option<String>)>,
    reparented: HashSet<String>,
    frames: HashMap<String, (Caps, u32, Option<SystemRec>)>,
    outputs: HashMap<String, String>,
    reply: Option<String>,
    cache_decisions: HashMap<String, CacheDecision>,
    cache_outcomes: HashMap<String, String>,
    cache_promotions: HashMap<String, String>,
    folds: HashMap<String, Vec<u32>>,
    clocks: HashMap<String, (i64, i32)>,
    readings: HashMap<String, Caps>,
    /// Each `model.fit`'s recorded decision, by key (slice C).
    fits: HashMap<String, FitRec>,
    /// Each `model.examples`' recorded choice, by key (slice X).
    selects: HashMap<String, SelectRec>,
    states: HashMap<String, String>,
    /// Cascade nodes by name: their frame and caps.
    caps: HashMap<String, (String, Caps)>,
    /// Refusals a cascade node gave itself, by key.
    cap_refusals: HashSet<String>,
    /// The model card each model admission recorded, by key (slice D).
    cards: HashMap<String, Card>,
}

impl Loaded {
    fn portable_delegation_site(&self, key: &EffectKey) -> bool {
        key.to_string()
            .rsplit_once('#')
            .is_some_and(|(site, _)| self.portable_delegation_sites.contains(site))
    }
}

pub use recording_sink::TapeSink;

#[derive(Default)]
struct Recording {
    sink: SinkState,
    /// The size limit was reached: recording stopped, and the tape refuses replay.
    truncated: bool,
    max_bytes: usize,
    seq: u64,
    lines: Vec<String>,
    bytes: usize,
    full: bool,
    blobs: BTreeMap<String, Option<String>>,
    prefix_lines: usize,
    events: Vec<Event>,
    header: Option<String>,
    end: Option<String>,
}

#[derive(Debug, Default)]
struct ReplayState {
    diverged: Option<String>,
    rng: u64,
    outputs_seen: Vec<String>,
    agent_refusals_seen: HashSet<String>,
    /// The usage each replayed stream was taped with, by its effect key: what the replay must
    /// charge it.
    stream_usage: std::collections::HashMap<String, crate::host::Usage>,
}

enum Mode {
    Record(RecordOptions),
    Replay(Box<Loaded>, ReplayOptions),
}

/// A host that records its turn to a tape, or replays one (see the module documentation).
pub struct TapeHost {
    inner: Arc<dyn Host>,
    complete_resume: bool,
    mode: Mode,
    rec: Mutex<Recording>,
    rep: Mutex<ReplayState>,
    resume: Option<resume::PendingResume>,
    /// The program the turn runs ([`Tape::program`]): how enum values are written and read.
    program: Mutex<Option<Arc<Prepared>>>,
}

impl fmt::Debug for TapeHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.replaying() {
            "TapeHost(replay)"
        } else {
            "TapeHost(record)"
        })
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl TapeHost {
    /// Records the turn `inner` answers.
    #[must_use]
    pub fn record(inner: Arc<dyn Host>, opts: RecordOptions) -> TapeHost {
        Self::recording(inner, opts, SinkState::InMemory)
    }

    /// Records a turn in memory while streaming its lines to a durable sink.
    #[must_use]
    pub fn record_to(inner: Arc<dyn Host>, opts: RecordOptions, sink: Arc<dyn TapeSink>) -> Self {
        Self::recording(inner, opts, SinkState::Streaming(sink))
    }

    fn recording(inner: Arc<dyn Host>, opts: RecordOptions, sink: SinkState) -> Self {
        Self {
            inner,
            complete_resume: false,
            mode: Mode::Record(opts),
            rec: Mutex::new(Recording {
                sink,
                full: opts.mode == RecordMode::Full,
                max_bytes: opts.max_bytes,
                ..Recording::default()
            }),
            rep: Mutex::new(ReplayState::default()),
            resume: None,
            program: Mutex::new(None),
        }
    }

    /// Loads `text` to replay it; `inner` supplies what replay still asks of a live host
    /// (frames, tool classes, source labels, the clock; and live calls in lenient mode).
    ///
    /// # Errors
    ///
    /// A malformed tape, one over a bound, another version, or a blob that does not match
    /// its digest. (A tape that loads but whose decisions are inconsistent is refused when
    /// the evaluation starts, with `Replay`.)
    pub fn replay(
        inner: Arc<dyn Host>,
        text: &str,
        opts: ReplayOptions,
    ) -> Result<TapeHost, TapeError> {
        let mut loaded = load(text).map_err(TapeError)?;
        let mut rooms = HashMap::new();
        let diverged = verify(&loaded, &mut rooms, Verification::Complete).err();
        loaded.rooms = rooms;
        Ok(Self::replay_loaded(inner, loaded, opts, diverged, false))
    }

    fn replay_loaded(
        inner: Arc<dyn Host>,
        loaded: Loaded,
        opts: ReplayOptions,
        diverged: Option<String>,
        complete_resume: bool,
    ) -> Self {
        Self {
            inner,
            complete_resume,
            mode: Mode::Replay(Box::new(loaded), opts),
            rec: Mutex::new(Recording::default()),
            rep: Mutex::new(ReplayState {
                diverged,
                rng: opts.permute.unwrap_or(0) | 1,
                ..ReplayState::default()
            }),
            resume: None,
            program: Mutex::new(None),
        }
    }

    /// The program the turn runs, once the evaluation named it.
    fn program_of(&self) -> Option<Arc<Prepared>> {
        lock(&self.program).clone()
    }

    fn loaded(&self) -> Option<&Loaded> {
        if self.live() {
            return None;
        }
        match &self.mode {
            Mode::Replay(l, _) => Some(l),
            Mode::Record(_) => None,
        }
    }

    /// The tape written so far (record mode): the header, blobs and lines, and the end.
    #[must_use]
    pub fn tape(&self) -> String {
        let r = lock(&self.rec);
        if let Some(resume) = &self.resume {
            if !self.live() {
                return resume.prefix_text.clone();
            }
            if r.truncated {
                let mut out = r.header.clone().unwrap_or_default();
                out.push_str("\n{\"truncated\":true}\n");
                return out;
            }
            let mut out = resume.prefix_text.clone();
            if !out.ends_with('\n') {
                out.push('\n');
            }
            if let Mode::Replay(loaded, _) = &self.mode {
                for (name, data) in &r.blobs {
                    if !loaded.blobs.contains_key(name) {
                        out.push_str(&recording_sink::blob_line(name, data.as_deref()));
                        out.push('\n');
                    }
                }
            }
            for line in r.lines.iter().chain(&r.end) {
                out.push_str(line);
                out.push('\n');
            }
            return out;
        }
        let mut out = String::new();
        if let Some(h) = &r.header {
            out.push_str(h);
            out.push('\n');
        }
        if r.truncated {
            // Recording stopped at the size limit: such a tape is refused by replay.
            out.push_str("{\"truncated\":true}\n");
            return out;
        }
        for (name, data) in &r.blobs {
            out.push_str(&recording_sink::blob_line(name, data.as_deref()));
            out.push('\n');
        }
        for l in &r.lines {
            out.push_str(l);
            out.push('\n');
        }
        if let Some(e) = &r.end {
            out.push_str(e);
            out.push('\n');
        }
        out
    }

    /// The turn sequence: recorded (record mode), or the verified recorded one a replay
    /// re-emits for the live view (replay mode), rendered one event per line.
    #[must_use]
    pub fn events(&self) -> Vec<String> {
        if let Some(l) = self.loaded() {
            l.events.iter().map(ToString::to_string).collect()
        } else {
            let recording = lock(&self.rec);
            let prefix: &[Event] = match &self.mode {
                Mode::Replay(loaded, _) => &loaded.events,
                Mode::Record(_) => &[],
            };
            prefix
                .iter()
                .chain(&recording.events)
                .map(ToString::to_string)
                .collect()
        }
    }

    /// The output-only effects a replay evaluated (and suppressed), by key.
    #[must_use]
    pub fn suppressed(&self) -> Vec<String> {
        lock(&self.rep).outputs_seen.clone()
    }

    /// Stores a recorded answer or error body `j` under `keys` (inline, blob): one rule for
    /// both. A labelled body of a headless tape is stored nowhere and named by the redaction
    /// digest only (never by a plain hash); a body above 1 KiB goes to a blob named by its
    /// digest; any other is written inline. A blob reference keeps the label bits. False when
    /// the tape has no room for it (the entry is then left out).
    fn store_body(
        &self,
        o: &RecordOptions,
        m: &mut Vec<(String, J)>,
        keys: (&str, &str),
        j: J,
        labelled: bool,
        labels: Labels,
    ) -> bool {
        let text = j.text();
        let name = if o.headless && labelled {
            let name = format!(
                "r:{}",
                redaction_digest(&o.redaction_key, text.as_bytes()).hex()
            );
            let mut r = lock(&self.rec);
            if !TapeHost::room(&mut r, name.len()) {
                return false;
            }
            r.store_blob(&name, None);
            name
        } else if text.len() > BLOB_THRESHOLD {
            let name = blake3(text.as_bytes()).hex();
            let mut r = lock(&self.rec);
            if !r.blobs.contains_key(&name) {
                if !TapeHost::room(&mut r, name.len() + text.len()) {
                    return false;
                }
                r.store_blob(&name, Some(text));
            }
            name
        } else {
            m.push((keys.0.to_owned(), j));
            return true;
        };
        m.push((keys.1.to_owned(), J::Str(name)));
        m.push(("l".to_owned(), J::Int(i64::from(labels.bits()))));
        true
    }

    /// Counts `n` more bytes (and a line) against the tape's limits; at the limit recording
    /// stops for good and the tape is marked truncated (chapter 07).
    fn room(r: &mut Recording, n: usize) -> bool {
        if r.truncated
            || r.bytes.saturating_add(n) > r.max_bytes
            || r.prefix_lines + r.lines.len() + r.blobs.len() >= MAX_TAPE_LINES
        {
            r.truncated = true;
            return false;
        }
        r.bytes += n + 1;
        true
    }

    fn push_line(&self, line: String) -> bool {
        let mut r = lock(&self.rec);
        if !TapeHost::room(&mut r, line.len()) {
            return false;
        }
        r.publish(&line);
        r.lines.push(line);
        true
    }

    /// Whether recording stopped at the size limit.
    #[must_use]
    pub fn truncated(&self) -> bool {
        lock(&self.rec).truncated
    }

    /// A digest of `text`: keyed with the session's redaction key when it covers labelled
    /// data in a headless tape (`k:` and the HMAC), else plain BLAKE3.
    fn digest(&self, text: &str, labelled: bool) -> String {
        let (headless, key) = match &self.mode {
            Mode::Record(o) => (o.headless, Some(o.redaction_key)),
            Mode::Replay(l, o) => (l.headless, o.redaction_key),
        };
        if headless && labelled {
            match key {
                Some(k) => format!("k:{}", redaction_digest(&k, text.as_bytes()).hex()),
                None => "k:?".to_owned(),
            }
        } else {
            blake3(text.as_bytes()).hex()
        }
    }

    fn diverge(&self, msg: String) {
        let mut r = lock(&self.rep);
        if r.diverged.is_none() {
            r.diverged = Some(msg);
        }
    }

    fn required_answer_missing<T: Send + 'static>(
        &self,
        key: &EffectKey,
        builtin: &str,
    ) -> HostFuture<Result<T, HostError>> {
        self.diverge(format!(
            "no matching recorded answer for `{builtin}` at `{key}`"
        ));
        not_recorded(builtin)
    }

    /// A replayed answer: from the entry for `cx.key`, after checking the request digest.
    fn answer(
        &self,
        cx: &EffectCtx,
        builtin: &str,
        args: &[(Arc<str>, Value)],
        extra: Labels,
    ) -> Option<Result<Value, HostError>> {
        let l = self.loaded()?;
        let key = cx.key.to_string();
        let lenient = matches!(&self.mode, Mode::Replay(_, o) if o.lenient);
        let Some(e) = l.entries.get(&key) else {
            if !lenient {
                self.diverge(format!("the tape has no entry for `{key}`"));
            }
            return None;
        };
        let labelled = args.iter().any(|(_, v)| crate::sink::check(v).is_err());
        let request = if builtin == "agents.spawn_as" && codec::has_spawn_context(args) {
            let Some(program) = self.program_of() else {
                self.diverge(
                    "the spawn context request has no prepared program for its digest".to_owned(),
                );
                return Some(Err(HostError::Invalid {
                    message: "replay diverged".to_owned(),
                }));
            };
            match codec::spawn_request_text(builtin, args, &program) {
                Ok(request) => request,
                Err(error) => {
                    self.diverge(format!(
                        "the spawn context request cannot be digested: {error}"
                    ));
                    return Some(Err(HostError::Invalid {
                        message: "replay diverged".to_owned(),
                    }));
                }
            }
        } else {
            codec::request_text(builtin, args)
        };
        let digest = self.digest(&request, labelled);
        if digest != e.req {
            if !lenient {
                self.diverge(format!(
                    "the request at `{key}` differs from the tape's (digest {digest}, recorded {})",
                    e.req
                ));
            }
            return None;
        }
        let decoded = self.entry_body(l, e, &key, lenient)?;
        match decoded {
            // A recorded load without the closure hash it was checked against would accept a
            // package that has changed since.
            Ok(Ok(v)) if builtin == "meta.harness" && v.field("closure").is_none() => {
                self.diverge(format!(
                    "the `meta.harness` answer at `{key}` names no closure hash"
                ));
                Some(Err(HostError::Invalid {
                    message: "replay diverged".to_owned(),
                }))
            }
            // Replay keeps the recorded labels and adds the source rules' (never removes).
            Ok(Ok(v)) => {
                let own = v.labels() | extra;
                Some(Ok(v.with_labels(own)))
            }
            // So do replayed errors.
            Ok(Err(e)) => Some(Err(e.with_labels(extra))),
            Err(msg) => {
                self.diverge(msg);
                Some(Err(HostError::Invalid {
                    message: "replay diverged".to_owned(),
                }))
            }
        }
    }

    /// The decoded body of the entry `e` at `key`: the value or the error it recorded, or why
    /// it cannot be read. `None`: a body redacted from a headless tape, under a lenient replay.
    fn entry_body(
        &self,
        l: &Loaded,
        e: &Entry,
        key: &str,
        lenient: bool,
    ) -> Option<Result<Result<Value, HostError>, String>> {
        let program = self.program_of();
        let decode = |j: &J| codec::decode_in(j, program.as_deref());
        Some(match &e.res {
            Res::Value(j) => decode(j).map(Ok),
            Res::Error(j) => codec::decode_error(j).map(Err),
            Res::ErrorBlob { name, labels } => match l.blobs.get(name) {
                Some(Some(data)) => json::parse(data)
                    .and_then(|j| codec::decode_error(&j))
                    .map(|e| Err(e.with_labels(*labels))),
                Some(None) => {
                    if lenient {
                        return None;
                    }
                    Err(format!(
                        "the error at `{key}` was redacted from this headless tape; replay it \
                         leniently"
                    ))
                }
                None => Err(format!("the blob `{name}` is missing")),
            },
            Res::Blob { name, labels } => match l.blobs.get(name) {
                Some(Some(data)) => json::parse(data).and_then(|j| decode(&j)).map(|v| {
                    let own = v.labels() | *labels;
                    Ok(v.with_labels(own))
                }),
                Some(None) => {
                    if lenient {
                        return None;
                    }
                    Err(format!(
                        "the response at `{key}` was redacted from this headless tape; replay it \
                         leniently"
                    ))
                }
                None => Err(format!("the blob `{name}` is missing")),
            },
        })
    }

    /// The pseudo-random number of polls an answer waits for (permuted replay).
    fn delay(&self) -> u32 {
        if !self.replaying() || !matches!(&self.mode, Mode::Replay(_, o) if o.permute.is_some()) {
            return 0;
        }
        let mut r = lock(&self.rep);
        let mut x = r.rng;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        r.rng = x;
        u32::try_from(x % 8).unwrap_or(0)
    }

    fn replayed<T: Send + Unpin + 'static>(
        &self,
        r: Result<T, HostError>,
    ) -> HostFuture<Result<T, HostError>> {
        Box::pin(Delayed {
            polls: self.delay(),
            value: Some(r),
        })
    }
}

/// A value after a number of polls.
struct Delayed<T> {
    polls: u32,
    value: Option<T>,
}

impl<T: Unpin> Future for Delayed<T> {
    type Output = T;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        if self.polls == 0 {
            return match self.value.take() {
                Some(v) => Poll::Ready(v),
                None => Poll::Pending,
            };
        }
        self.polls -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// A taped model answer as the reply it was, with a rated call's usage
/// (`{ …, usage: { input, output, cost } }`; slice R).
fn rated_response(v: &Value) -> ModelResponse {
    let mut r = crate::host::bridge::value_response(v);
    if let Some(u) = v.field("usage").filter(|u| !u.is_none()) {
        let n = |k: &str| {
            u.field(k)
                .and_then(|x| x.as_int())
                .and_then(|x| u64::try_from(x).ok())
                .unwrap_or(0)
        };
        r.usage = crate::host::Usage {
            input_tokens: n("input"),
            output_tokens: n("output"),
            cost: n("cost"),
        };
    }
    r
}

fn not_recorded<T: Send + 'static>(what: &str) -> HostFuture<Result<T, HostError>> {
    let e = HostError::Invalid {
        message: format!("replay diverged: no entry for {what}"),
    };
    Box::pin(async move { Err(e) })
}

fn image_host_required() -> HostError {
    HostError::Unsupported {
        message: "the host does not support image input for this model".to_owned(),
    }
}

/// Passes `op` to `host`, unless `host` does not offer it.
fn offered(
    host: &Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: Operation,
) -> HostFuture<Result<Value, HostError>> {
    if let Some(e) = crate::host::unoffered(&**host, &op) {
        return Box::pin(async { Err(e) });
    }
    Arc::clone(host).operate(frame, cx, op)
}

fn async_tape_arg(op: &Operation, name: &str) -> Result<Value, HostError> {
    op.args
        .iter()
        .find(|(key, _)| &**key == name)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| HostError::Invalid {
            message: format!("`{}` has no `{name}`", op.builtin),
        })
}

fn async_tape_run(op: &Operation) -> Result<ToolRun, HostError> {
    ToolRun::from_value(&async_tape_arg(op, "run")?)
}

fn async_tape_conv(op: &Operation) -> Result<ConvId, HostError> {
    let n = async_tape_arg(op, "conv")?
        .as_int()
        .ok_or_else(|| HostError::Invalid {
            message: "`conv` is not an integer".to_owned(),
        })?;
    u64::try_from(n)
        .map(ConvId)
        .map_err(|_| HostError::Invalid {
            message: "`conv` is negative".to_owned(),
        })
}

fn async_tape_after(op: &Operation) -> Result<u64, HostError> {
    async_tape_arg(op, "after")?
        .as_int()
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| HostError::Invalid {
            message: "`after` is negative or not an integer".to_owned(),
        })
}

fn async_tape_request(op: &Operation) -> Result<ToolStartRequest, HostError> {
    ToolStartRequest::from_value(&async_tape_arg(op, "request")?)
}

fn async_tape_rejected(error: HostError) -> HostFuture<Result<Value, HostError>> {
    Box::pin(async move { Err(error) })
}

fn async_tape_available(host: Arc<dyn Host>) -> HostFuture<Result<Value, HostError>> {
    Box::pin(async move { Ok(Value::bool(host.offers_async_tools())) })
}

fn async_tape_start(
    host: Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &Operation,
) -> HostFuture<Result<Value, HostError>> {
    let (conv, request) = match (async_tape_conv(op), async_tape_request(op)) {
        (Ok(conv), Ok(request)) => (conv, request),
        (Err(error), _) | (_, Err(error)) => return async_tape_rejected(error),
    };
    Box::pin(async move {
        host.start_tools(frame, cx, conv, request)
            .await
            .map(ToolStartReceipt::into_value)
    })
}

fn async_tape_start_more(
    host: Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &Operation,
) -> HostFuture<Result<Value, HostError>> {
    let run = match async_tape_run(op) {
        Ok(run) => run,
        Err(error) => return async_tape_rejected(error),
    };
    let request = match async_tape_request(op) {
        Ok(request) => request,
        Err(error) => return async_tape_rejected(error),
    };
    Box::pin(async move {
        host.start_more_tools(frame, cx, run, request)
            .await
            .map(ToolStartReceipt::into_value)
    })
}

fn async_tape_take(
    host: Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &Operation,
) -> HostFuture<Result<Value, HostError>> {
    let run = match async_tape_run(op) {
        Ok(run) => run,
        Err(error) => return async_tape_rejected(error),
    };
    let after = match async_tape_after(op) {
        Ok(after) => after,
        Err(error) => return async_tape_rejected(error),
    };
    let limit = op
        .args
        .iter()
        .find(|(key, _)| &**key == "limit")
        .and_then(|(_, value)| value.as_int())
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(128);
    Box::pin(async move {
        host.take_tools(frame, cx, run, after, limit)
            .await
            .map(ToolTake::into_value)
    })
}

fn async_tape_await_next(
    host: Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &Operation,
) -> HostFuture<Result<Value, HostError>> {
    let run = match async_tape_run(op) {
        Ok(run) => run,
        Err(error) => return async_tape_rejected(error),
    };
    let after = match async_tape_after(op) {
        Ok(after) => after,
        Err(error) => return async_tape_rejected(error),
    };
    Box::pin(async move {
        host.await_tools_next(frame, cx, run, after)
            .await
            .map(ToolTake::into_value)
    })
}

fn async_tape_cancel(
    host: Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &Operation,
) -> HostFuture<Result<Value, HostError>> {
    let run = match async_tape_run(op) {
        Ok(run) => run,
        Err(error) => return async_tape_rejected(error),
    };
    Box::pin(async move {
        host.cancel_tools(frame, cx, run)
            .await
            .map(ToolTake::into_value)
    })
}

fn async_tape_deliver(
    host: Arc<dyn Host>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &Operation,
) -> HostFuture<Result<Value, HostError>> {
    let conv = match async_tape_conv(op) {
        Ok(conv) => conv,
        Err(error) => return async_tape_rejected(error),
    };
    let run = match async_tape_run(op) {
        Ok(run) => run,
        Err(error) => return async_tape_rejected(error),
    };
    let completions = match async_tape_arg(op, "completions")
        .and_then(|value| {
            value.elements().ok_or_else(|| HostError::Invalid {
                message: "`completions` is not a list".to_owned(),
            })
        })
        .and_then(|values| values.iter().map(ToolCompletion::from_value).collect())
    {
        Ok(completions) => completions,
        Err(error) => return async_tape_rejected(error),
    };
    Box::pin(async move {
        host.deliver_tools(frame, cx, conv, run, completions)
            .await
            .map(ToolDeliveryReceipt::into_value)
    })
}

fn async_tape_operation(
    host: Arc<dyn Host>,
    frame: &FrameCtx,
    cx: &EffectCtx,
    op: &Operation,
) -> Option<HostFuture<Result<Value, HostError>>> {
    Some(match &*op.builtin {
        "tools.async_available" => async_tape_available(host),
        "tools.start" => async_tape_start(host, frame.clone(), cx.clone(), op),
        "tools.start_more" => async_tape_start_more(host, frame.clone(), cx.clone(), op),
        "tools.take" => async_tape_take(host, frame.clone(), cx.clone(), op),
        "tools.await_next" => async_tape_await_next(host, frame.clone(), cx.clone(), op),
        "tools.cancel" => async_tape_cancel(host, frame.clone(), cx.clone(), op),
        "tools.deliver" => async_tape_deliver(host, frame.clone(), cx.clone(), op),
        _ => return None,
    })
}

impl Host for TapeHost {
    fn offers_async_tools(&self) -> bool {
        self.replaying() || self.resolved_host().offers_async_tools()
    }

    fn supports_images(&self, frame: &FrameCtx, model: &ModelRef) -> bool {
        self.replaying() || self.resolved_host().supports_images(frame, model)
    }

    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        if let Some(loaded) = self.loaded() {
            if refinement::locked_request(&req) {
                return self.replay_locked_response(&cx, &req);
            }
            let args = crate::host::bridge::model_digest_args(&req);
            let portable_extract =
                &*req.builtin == "model.extract" && loaded.portable_delegation_site(&cx.key);
            match self.answer(&cx, &req.builtin, &args, Labels::NONE) {
                Some(r) => {
                    let r = r.and_then(|v| self.checked_mechanism(&cx, req.schema.is_some(), v));
                    return self.replayed(r.map(|v| rated_response(&v)));
                }
                None if self.lenient() && !portable_extract => {}
                None => return self.required_answer_missing(&cx.key, &req.builtin),
            }
        }
        let inner = Arc::clone(self.resolved_host());
        if req.rendered.has_images() {
            if inner.supports_images(&frame, &req.model) {
                return inner.generate_images(frame, cx, req);
            }
            return Box::pin(async { Err(image_host_required()) });
        }
        inner.generate(frame, cx, req)
    }

    fn generate_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.generate(frame, cx, req)
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn crate::host::ModelStream> {
        let forward = |frame, cx, req: ModelRequest| -> Box<dyn crate::host::ModelStream> {
            let inner = Arc::clone(self.resolved_host());
            if req.rendered.has_images() {
                if inner.supports_images(&frame, &req.model) {
                    return inner.stream_images(frame, cx, req);
                }
                return Box::new(crate::host::Refused(Some(image_host_required())));
            }
            inner.stream(frame, cx, req)
        };
        if !self.replaying() {
            return forward(frame, cx, req);
        }
        let args = crate::host::bridge::model_digest_args(&req);
        let taped = match self.answer(&cx, &req.builtin, &args, Labels::NONE) {
            Some(Ok(v)) => crate::driver::read_stream_record(&v),
            Some(Err(e)) => Ok((Vec::new(), Err(e), crate::host::Usage::default())),
            None if self.lenient() => return forward(frame, cx, req),
            None => Err(format!("the tape has no stream for `{}`", cx.key)),
        };
        match taped {
            Ok((deltas, outcome, usage)) => {
                lock(&self.rep)
                    .stream_usage
                    .insert(cx.key.to_string(), usage);
                Box::new(ReplayStream {
                    tape: Arc::clone(&self),
                    key: cx.key.to_string(),
                    deltas: deltas.into(),
                    outcome: Some(outcome),
                    usage,
                    cancel: cx.cancel,
                    polls: self.delay(),
                })
            }
            Err(msg) => {
                self.diverge(msg);
                Box::new(crate::host::Refused(Some(HostError::Invalid {
                    message: "replay diverged".to_owned(),
                })))
            }
        }
    }

    fn stream_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn crate::host::ModelStream> {
        self.stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        if self.replaying() {
            let args = embed_args(&texts, model.as_ref());
            return match self.answer(&cx, "model.embed", &args, Labels::NONE) {
                Some(r) => self.replayed(r.map(|v| embeddings_of(&v))),
                None if self.lenient() => Arc::clone(&self.inner).embed(frame, cx, texts, model),
                None => not_recorded("model.embed"),
            };
        }
        Arc::clone(self.resolved_host()).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        if !self.replaying() {
            // Recorded: a program's count as its `count` entry (by the scheduler, like every
            // input-bearing effect); admission's own never (its input is on `admit`).
            return self.forward_count(frame, cx, model, what);
        }
        // In replay admission takes its recorded input and never counts: a count without an
        // effect reaching the tape is a divergence.
        let Some(cx) = cx else {
            self.diverge(
                "a count without an effect context in replay: admission's input is the tape's"
                    .to_owned(),
            );
            return not_recorded("an admission's count");
        };
        let args = crate::host::bridge::count_digest_args(&model, &what);
        match self.answer(&cx, "model.count_tokens", &args, Labels::NONE) {
            Some(Ok(v)) => {
                if let Some(c) = crate::host::bridge::value_count(&v) {
                    return self.replayed(Ok(c));
                }
                self.diverge(format!(
                    "the tape's count at `{}` is not `{{ method, tokens }}`",
                    cx.key
                ));
                not_recorded("model.count_tokens")
            }
            Some(Err(e)) => self.replayed(Err(e)),
            None if self.lenient() => self.forward_count(frame, Some(cx), model, what),
            None => not_recorded("model.count_tokens"),
        }
    }

    fn count_image_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        self.count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.metadata_host().resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        if self.replaying() {
            let extra = self
                .metadata_host()
                .source_labels(&frame, &call.builtin, &call.args);
            return match self.answer(&cx, &call.builtin, &call.args, extra) {
                Some(r) => self.replayed(r.map(|value| ToolOutcome { value })),
                None if self.lenient() => Arc::clone(&self.inner).call_tool(frame, cx, call),
                None => not_recorded(&call.builtin),
            };
        }
        Arc::clone(self.resolved_host()).call_tool(frame, cx, call)
    }

    fn offers_typed_agent_reports(&self) -> bool {
        self.metadata_host().offers_typed_agent_reports()
    }

    fn offers_scoped_context(&self) -> bool {
        self.loaded().is_some() || self.metadata_host().offers_scoped_context()
    }

    fn offers_context_policy(&self) -> bool {
        self.loaded().is_some() || self.metadata_host().offers_context_policy()
    }

    fn offers_ratio_tools(&self) -> bool {
        self.metadata_host().offers_ratio_tools()
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.metadata_host().tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.metadata_host().is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.metadata_host().source_labels(frame, builtin, args)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.metadata_host().conversation_labels(frame, conv)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.metadata_host().conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.metadata_host().conversation_digest(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        if self.replaying() {
            let args = chat_args(conv, &req);
            match self.answer(&cx, &req.builtin, &args, Labels::NONE) {
                Some(r) => {
                    let r = r.and_then(|v| self.checked_mechanism(&cx, req.schema.is_some(), v));
                    return self.replayed(r.map(|v| crate::host::bridge::value_response(&v)));
                }
                None if !self.lenient() => return not_recorded(&req.builtin),
                None => {}
            }
        }
        let inner = Arc::clone(self.resolved_host());
        if req.instructions.as_ref().is_some_and(|r| r.has_images()) {
            if req
                .model
                .as_ref()
                .is_some_and(|m| inner.supports_images(&frame, m))
            {
                return inner.chat_images(frame, cx, conv, req);
            }
            return Box::pin(async { Err(image_host_required()) });
        }
        inner.chat(frame, cx, conv, req)
    }

    fn chat_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.chat(frame, cx, conv, req)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        let caps = child.scope.budget;
        let width = child.scope.width;
        let system = child.main_system.as_ref().map(SystemRec::of);
        match self.loaded() {
            Some(l) => match l.frames.get(&*child.path) {
                Some((c, w, sys)) if *c == caps && *w == width && *sys == system => {
                    self.consume("frame", &child.path, |_| true);
                }
                Some((c, w, sys)) if *c == caps && *w == width => self.diverge(format!(
                    "the frame `{}` set another main-conversation system prompt than on the tape \
                     ({} where the tape has {})",
                    child.path,
                    system.as_ref().map_or("none", SystemRec::kind),
                    sys.as_ref().map_or("none", SystemRec::kind),
                )),
                Some(_) => self.diverge(format!(
                    "the frame `{}` opened with other budgets than on the tape",
                    child.path
                )),
                None => self.diverge(format!("the tape has no frame `{}`", child.path)),
            },
            None => self.record(Event::Frame {
                path: child.path.to_string(),
                parent: parent.path.to_string(),
                caps,
                width,
                system,
            }),
        }
        if let Some(resume) = self.resume.as_ref().filter(|_| self.resuming()) {
            lock(&resume.cursor)
                .frames
                .push(resume_runtime::ResumeFrame::Open(
                    parent.clone(),
                    child.clone(),
                ));
            return Ok(());
        }
        if self.complete_resume {
            return Ok(());
        }
        self.resolved_host().open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        if let Some(resume) = self.resume.as_ref().filter(|_| self.resuming()) {
            lock(&resume.cursor)
                .frames
                .push(resume_runtime::ResumeFrame::Close(frame.clone(), outcome));
            return;
        }
        if !self.complete_resume {
            self.resolved_host().close_frame(frame, outcome);
        }
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if refinement::private_operation(&op) {
            return Box::pin(async { Err(refinement::private_operation_error()) });
        }
        if !self.live() && &*op.builtin == "agents.spawn_as" && codec::has_spawn_context(&op.args) {
            let Some(program) = self.program_of() else {
                return Box::pin(async {
                    Err(HostError::Invalid {
                        message: "spawn context cannot be safely recorded or replayed".to_owned(),
                    })
                });
            };
            if codec::spawn_request_text(&op.builtin, &op.args, &program).is_err() {
                return Box::pin(async {
                    Err(HostError::Invalid {
                        message: "spawn context cannot be safely recorded or replayed".to_owned(),
                    })
                });
            }
        }
        // The person's answers (`@user`: `session.ask`) are never taken from a tape: a crafted
        // tape could forge trusted user text. A replay asks live, under its own session's
        // rules (unattended, the host's recommendations).
        if let Some(loaded) = self.loaded()
            && !crate::host::bridge::from_user(&op.builtin)
        {
            let extra = self
                .metadata_host()
                .source_labels(&frame, &op.builtin, &op.args);
            let args = crate::host::bridge::op_digest_args(&op);
            let portable_plain =
                &*op.builtin == "agents.delegate" && loaded.portable_delegation_site(&cx.key);
            return match self.answer(&cx, &op.builtin, &args, extra) {
                Some(r) => self.replayed(r),
                // Evaluation may have run already, even if its result is unavailable here.
                None if &*op.builtin == "meta.evaluate" => not_recorded(&op.builtin),
                None if self.lenient()
                    && !crate::model::agent_reports::uses_reports(&op.builtin)
                    && &*op.builtin != "agents.reports_available"
                    && !portable_plain =>
                {
                    offered(&self.inner, frame, cx, op)
                }
                None => self.required_answer_missing(&cx.key, &op.builtin),
            };
        }
        if self.resuming() {
            if self.divergence().is_some() || !self.prefix_has_entry(&cx.key.to_string()) {
                return not_recorded(&op.builtin);
            }
            return Arc::clone(self.metadata_host()).operate(frame, cx, op);
        }
        if self.complete_resume {
            return not_recorded("a live user prompt in complete resume replay");
        }
        if &*op.builtin == "meta.evaluate" && !self.evaluation_issue_recorded(&cx.key) {
            return Box::pin(async {
                Err(HostError::unsupported(
                    "the evaluation could not be recorded before dispatch",
                ))
            });
        }
        let host = self.resolved_host();
        async_tape_operation(Arc::clone(&host), &frame, &cx, &op)
            .unwrap_or_else(|| offered(&host, frame, cx, op))
    }

    fn operate_refinement(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if !refinement::private_operation(&op) {
            return Box::pin(async { Err(refinement::private_operation_error()) });
        }
        if self.replaying() {
            return self.replay_refinement(&frame, &cx, op);
        }
        Arc::clone(self.resolved_host()).operate_refinement(frame, cx, op)
    }

    fn refinement_snapshot(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<Arc<crate::commitments::refinement::Snapshot>, HostError> {
        self.metadata_host()
            .refinement_snapshot(frame, key, op, receipt)
    }

    fn verify_refinement_commit(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<(), HostError> {
        self.metadata_host()
            .verify_refinement_commit(frame, key, op, receipt)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        // Never answered from the tape, recording or replaying: a user's decision is asked
        // live, under the running session's own rules (refused when unattended), so a tape
        // can never approve anything, least of all a declassification.
        if self.resuming() {
            if self.divergence().is_some() || !self.prefix_has_entry(&cx.key.to_string()) {
                return not_recorded("an approval");
            }
            return Arc::clone(self.metadata_host()).approve(frame, cx, req);
        }
        if self.complete_resume {
            return not_recorded("a live approval in complete resume replay");
        }
        Arc::clone(self.resolved_host()).approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.metadata_host().now()
    }

    fn wall_clock(&self) -> crate::host::WallClock {
        self.metadata_host().wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        match self.loaded() {
            Some(l) => l.seed,
            None => self.resolved_host().seed(),
        }
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.resolved_host().timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        // Suppressed in replay: a replay never streams, emits or logs to a live session.
        if self.replaying() {
            return Ok(());
        }
        self.resolved_host().emit(frame, event)
    }
}

/// The arguments an embedding request's digest covers.
fn embed_args(texts: &[Labelled<String>], model: Option<&ModelRef>) -> Vec<(Arc<str>, Value)> {
    let items: Vec<Value> = texts
        .iter()
        .map(|t| Value::text(&t.value).with_labels(t.labels))
        .collect();
    let mut a = vec![(Arc::from("texts"), Value::list(items).unwrap_or_default())];
    if let Some(m) = model {
        a.push((Arc::from("model"), Value::text(&m.0)));
    }
    a
}

/// The arguments a chat request's digest covers: its options and the conversation, and for a
/// structured one (`model.chat_as`) its rendered instructions' canonical text as `p`, its
/// schema and its attempt and switch (none of them for `model.chat`, whose digest is as before).
fn chat_args(conv: ConvId, c: &ChatRequest) -> Vec<(Arc<str>, Value)> {
    let mut a = c.options.clone();
    a.push((
        Arc::from("~conv"),
        Value::int(i64::try_from(conv.0).unwrap_or(i64::MAX)),
    ));
    if let Some(r) = &c.instructions {
        a.push((
            Arc::from("p"),
            Value::text(&r.canonical()).with_labels(r.labels()),
        ));
    }
    if let Some(s) = &c.schema {
        a.push((Arc::from("~schema"), Value::text(s)));
    }
    // The Ratio tools offered (R-HL/S1): written only when there are some, so a request
    // without them keeps the digest it always had.
    if !c.ratio_tools.is_empty() {
        let mut offered = String::new();
        for t in &c.ratio_tools {
            use std::fmt::Write as _;
            let _ = writeln!(
                offered,
                "{} {} {}",
                t.name,
                t.parameters,
                t.description.len()
            );
            offered.push_str(&t.description);
            offered.push('\n');
        }
        a.push((Arc::from("~ratio_tools"), Value::text(&offered)));
    }
    if c.instructions.is_some() || c.schema.is_some() || c.attempt > 0 || c.require_schema {
        let mut flags = format!("a{}", c.attempt);
        if c.require_schema {
            flags.push_str(" require_schema");
        }
        a.push((Arc::from("~call"), Value::text(&flags)));
    }
    a.sort_by(|x, y| x.0.cmp(&y.0));
    a
}

/// A taped list of vectors.
fn embeddings_of(v: &Value) -> Vec<Vec<f32>> {
    #[allow(clippy::cast_possible_truncation, reason = "taped from `f32`s")]
    v.elements()
        .unwrap_or_default()
        .iter()
        .map(|e| {
            e.elements()
                .unwrap_or_default()
                .iter()
                .map(|x| x.as_float().unwrap_or(0.0) as f32)
                .collect()
        })
        .collect()
}

/// A replayed stream: the taped deltas, then the taped end. It checks that the replaying
/// program stops it where the recording did: a cancellation before the last taped delta, or
/// a recording cancelled after its last delta that this run does not cancel, is a divergence.
struct ReplayStream {
    tape: Arc<TapeHost>,
    key: String,
    deltas: std::collections::VecDeque<Labelled<String>>,
    /// How the stream ended, and what it was charged (a replay charges the same).
    outcome: Option<Result<crate::host::Finish, HostError>>,
    usage: crate::host::Usage,
    cancel: crate::machine::CancelToken,
    polls: u32,
}

impl crate::host::ModelStream for ReplayStream {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<crate::host::StreamItem> {
        use crate::host::{Finish, StreamEnd, StreamItem};
        if self.polls > 0 {
            self.polls -= 1;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.polls = self.tape.delay();
        let Some(outcome) = self.outcome.as_ref() else {
            return Poll::Pending;
        };
        let taped_cancel = matches!(outcome, Ok(Finish::Cancelled));
        let usage = self.usage;
        let end = |o: Result<Finish, HostError>| match o {
            Ok(finish) => StreamItem::End(StreamEnd { usage, finish }),
            Err(e) => StreamItem::Failed(e, Some(usage)),
        };
        if self.cancel.is_cancelled() {
            // Stopped where the recording was: after its last delta, cancelled (or failed past
            // its bounds, which cancels too).
            let stopped_there = self.deltas.is_empty() && (taped_cancel || outcome.is_err());
            if !stopped_there {
                self.tape.diverge(format!(
                    "the stream at `{}` was stopped at another delta than on the tape",
                    self.key
                ));
            }
            let o = self.outcome.take().unwrap_or(Ok(Finish::Cancelled));
            return Poll::Ready(end(o.map(|_| Finish::Cancelled)));
        }
        if let Some(d) = self.deltas.pop_front() {
            return Poll::Ready(StreamItem::Delta(d));
        }
        if taped_cancel {
            // The recording was stopped here; this run asks for more.
            self.tape.diverge(format!(
                "the stream at `{}` was stopped after its last delta on the tape, and this run asks for more",
                self.key
            ));
            self.outcome = None;
            return Poll::Ready(StreamItem::Failed(
                HostError::Invalid {
                    message: "replay diverged".to_owned(),
                },
                Some(usage),
            ));
        }
        match self.outcome.take() {
            Some(o) => Poll::Ready(end(o)),
            None => Poll::Pending,
        }
    }
}

/// The arguments an approval's request digest covers (the summary and detail).
fn approval_args(req: &ApprovalRequest) -> Vec<(Arc<str>, Value)> {
    let mut a = vec![(
        Arc::from("summary"),
        Value::text(&req.summary.value).with_labels(req.summary.labels),
    )];
    if let Some(d) = &req.detail {
        a.push((Arc::from("detail"), d.clone()));
    }
    a
}

/// The built-in an approval's request digest names.
fn approval_builtin(kind: crate::host::ApprovalKind) -> &'static str {
    match kind {
        crate::host::ApprovalKind::Declassify => "declassify",
        crate::host::ApprovalKind::Request => "session.request_approval",
    }
}

/// The `issue` event a call is recorded with before it is issued (version 10): every
/// input-bearing call that has no admission (an operation, `session.ask` included; an approval
/// or `declassify`; a program's count), named as its request digest names it. `None` for every
/// other call (an admitted call's write-ahead line is its `admit`; an output-only effect has
/// no entry).
pub(crate) fn issue_event(key: &EffectKey, call: &crate::host::bridge::Call) -> Option<Event> {
    use crate::host::bridge::Call;
    let builtin = match call {
        Call::Op(o) => o.builtin.to_string(),
        Call::Count(..) => "model.count_tokens".to_owned(),
        Call::Approve(a) => approval_builtin(a.kind).to_owned(),
        _ => return None,
    };
    Some(Event::Issue {
        key: key.to_string(),
        builtin,
    })
}

/// The arguments the scheduler's request names, as the host methods see them, for the
/// request digest: a model request's prompt is `p`, an approval's summary and detail.
fn digest_args(req: &EffectRequest, key: &[u8; 32]) -> (String, Vec<(Arc<str>, Value)>) {
    let call = crate::host::bridge::classify(req);
    match call {
        crate::host::bridge::Call::Tool(t, _) => (t.builtin.to_string(), t.args),
        crate::host::bridge::Call::Op(o) => (
            o.builtin.to_string(),
            crate::host::bridge::op_digest_args(&o),
        ),
        crate::host::bridge::Call::Count(model, what) => (
            "model.count_tokens".to_owned(),
            crate::host::bridge::count_digest_args(&model, &what),
        ),
        crate::host::bridge::Call::Model(m) | crate::host::bridge::Call::Stream(m) => {
            let a = crate::host::bridge::model_digest_args(&m);
            (m.builtin.to_string(), a)
        }
        crate::host::bridge::Call::Embed(texts, model) => {
            ("model.embed".to_owned(), embed_args(&texts, model.as_ref()))
        }
        crate::host::bridge::Call::Chat(conv, c) => (c.builtin.to_string(), chat_args(conv, &c)),
        crate::host::bridge::Call::StreamNext | crate::host::bridge::Call::StreamCancel => {
            ("model.stream~".to_owned(), Vec::new())
        }
        crate::host::bridge::Call::Approve(a) => {
            let b = approval_builtin(a.kind);
            let mut args = approval_args(&a);
            // What was declassified, by a keyed digest only: a tape never names a secret.
            if a.kind == crate::host::ApprovalKind::Declassify
                && let Some(x) = req.args.first().cloned().flatten()
            {
                let text = codec::encode(&x, false)
                    .map(|j| j.text())
                    .unwrap_or_default();
                let d = redaction_digest(key, text.as_bytes()).hex();
                args.push((Arc::from("x"), Value::text(&format!("k:{d}"))));
            }
            (b.to_owned(), args)
        }
        crate::host::bridge::Call::Event(e) => (e.builtin.to_string(), e.args),
        crate::host::bridge::Call::Unknown(b) => (b.to_string(), Vec::new()),
    }
}

impl TapeHost {
    fn forward_count(
        &self,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        let inner = Arc::clone(self.resolved_host());
        if matches!(&what, Countable::Rendered(r) if r.has_images()) {
            if inner.supports_images(&frame, &model) {
                return inner.count_image_tokens(frame, cx, model, what);
            }
            return Box::pin(async { Err(image_host_required()) });
        }
        inner.count_tokens(frame, cx, model, what)
    }

    /// A replayed model answer's mechanism, checked against the rebuilt request: a
    /// claim for a request that sent no schema, or a mechanism this library does not know, is a
    /// divergence at the key.
    fn checked_mechanism(
        &self,
        cx: &EffectCtx,
        schema: bool,
        v: Value,
    ) -> Result<Value, HostError> {
        let why = match crate::host::bridge::answer_mechanism(&v) {
            Ok(Some(m)) if !schema => format!(
                "the tape's answer at `{}` says `{}` enforced a schema the request did not send",
                cx.key,
                m.name()
            ),
            Ok(_) => return Ok(v),
            Err(e) => format!("the tape's answer at `{}`: {e}", cx.key),
        };
        self.diverge(why);
        Err(HostError::Invalid {
            message: "replay diverged".to_owned(),
        })
    }

    fn lenient(&self) -> bool {
        matches!(&self.mode, Mode::Replay(_, o) if o.lenient)
    }

    fn options(&self) -> RecordOptions {
        if let Some(resume) = &self.resume {
            return RecordOptions {
                mode: resume.options.mode,
                headless: false,
                redaction_key: resume.options.redaction_key,
                max_bytes: resume
                    .options
                    .limit
                    .unwrap_or(MAX_TAPE_BYTES)
                    .min(MAX_TAPE_BYTES),
            };
        }
        match &self.mode {
            Mode::Record(o) => *o,
            Mode::Replay(..) => RecordOptions {
                mode: RecordMode::Default,
                headless: false,
                redaction_key: [0; 32],
                max_bytes: 0,
            },
        }
    }
}

impl Tape for TapeHost {
    fn private_launch_available(&self) -> bool {
        let recording = lock(&self.rec);
        matches!(recording.sink, SinkState::InMemory) || recording.stream_intact()
    }

    fn replaying(&self) -> bool {
        self.loaded().is_some()
    }

    fn resuming(&self) -> bool {
        self.resume.is_some() && !self.live()
    }

    fn first_unreached(&self) -> Option<String> {
        let resume = self.resume.as_ref().filter(|_| self.resuming())?;
        lock(&resume.cursor).first_unreached()
    }

    fn resume_has_branch(&self, path: &str) -> bool {
        self.resume
            .as_ref()
            .is_none_or(|resume| lock(&resume.cursor).has_branch(path))
    }

    fn switch_live(&self) -> Result<(), String> {
        self.switch_resume()
    }

    fn elapsed_before(&self) -> Duration {
        self.resume_elapsed_before()
    }

    fn consume_prefix_event(&self, event: &Event) -> bool {
        let expected = event.to_j(0).text();
        let name = event.name();
        let key = prefix_cursor::event_key(event);
        let same = |candidate: &Event| candidate.to_j(0).text() == expected;
        let consumed = self.consume(name, key, same);
        if consumed && matches!(event, Event::Issue { .. }) {
            self.consume_all(name, key, same);
        }
        consumed
    }

    fn resume_steps_sequence(&self, branch: &str) -> Option<u64> {
        let resume = self.resume.as_ref()?;
        lock(&resume.cursor).sequence(self.loaded()?, "steps", branch)
    }

    fn timer_entered(&self, branch: &str, scope: u32) -> Option<Duration> {
        let resume = self.resume.as_ref().filter(|_| self.resuming())?;
        let time = resume.clock.timer_entered(branch, scope)?;
        self.consume(
            "timer",
            branch,
            |ev| matches!(ev, Event::Timer { scope: id, .. } if *id == scope),
        );
        Some(time)
    }

    fn sleep_started(&self, branch: &str, point: (u64, u64)) -> Option<Duration> {
        let resume = self.resume.as_ref().filter(|_| self.resuming())?;
        let time = resume.clock.sleep_started(branch, point)?;
        self.consume(
            "sleep",
            branch,
            |ev| matches!(ev, Event::Sleep { effects, steps, .. } if (*effects, *steps) == point),
        );
        Some(time)
    }

    fn sleep_followed_by_progress(&self, branch: &str, point: (u64, u64)) -> bool {
        self.resume
            .as_ref()
            .filter(|_| self.resuming())
            .is_some_and(|resume| resume.clock.sleep_followed_by_progress(branch, point))
    }

    fn consume_prefix_fold(&self, construct: &str, index: u32) -> bool {
        self.consume_prefix_event(&Event::FoldDeliver {
            construct: construct.to_owned(),
            index,
        })
    }

    fn consume_prefix_admission(&self, key: &str) {
        self.consume_admission(key);
    }

    fn prefix_has_entry(&self, key: &str) -> bool {
        self.resuming()
            && self
                .loaded()
                .is_some_and(|loaded| loaded.entries.contains_key(key))
    }

    fn prefix_is_open(&self, key: &str) -> bool {
        self.resuming() && self.resume_open(key).is_some()
    }

    fn prefix_open_issued(&self, key: &str) -> Option<u64> {
        self.resume_open(key)?.issue_sequence
    }

    fn prefix_admitted_count(&self, key: &str) -> usize {
        self.resume_open(key)
            .map_or(0, |call| call.admitted_since_wait)
    }

    fn prefix_refused(&self, key: &str) -> bool {
        self.resuming()
            && self.loaded().is_some_and(|loaded| {
                loaded
                    .events
                    .iter()
                    .rev()
                    .find_map(|event| match event {
                        Event::Refuse { key: named, .. } if open::base(named) == key => Some(true),
                        Event::Wait { key: named } | Event::Admit { key: named, .. }
                            if open::base(named) == key =>
                        {
                            Some(false)
                        }
                        _ => None,
                    })
                    .unwrap_or(false)
            })
    }

    fn prefix_held(&self, key: &str) -> bool {
        self.resuming()
            && self.loaded().is_some_and(|loaded| {
                loaded
                    .events
                    .iter()
                    .rev()
                    .find_map(|event| match event {
                        Event::Admit { key: named, .. } if named == key => Some(true),
                        Event::Complete { key: named, .. } if named == key => Some(false),
                        _ => None,
                    })
                    .unwrap_or(false)
            })
    }

    fn honour(&self, frame: &FrameCtx, req: &EffectRequest) -> Option<bool> {
        self.honour_resume(frame, req)
    }

    fn resume_resolver(&self) -> Option<&dyn Resolver> {
        self.resume.as_ref().and_then(|resume| {
            (self.live() || !lock(&resume.cursor).attempted).then_some(resume.resolver.as_ref())
        })
    }

    fn replayed_charges(&self, key: &str, include_latest: bool) -> Vec<(String, Amounts)> {
        self.prior_charges(key, include_latest)
    }

    fn prefix_interruption_failed(&self, key: &str) -> bool {
        let Mode::Replay(loaded, _) = &self.mode else {
            return false;
        };
        self.resume.is_some()
            && !loaded.entries.contains_key(key)
            && loaded.events.iter().rev().find_map(|event| match event {
                Event::Interrupted { key: named, how } if named == key => Some(how == "failed"),
                _ => None,
            }) == Some(true)
    }

    fn prefix_reparented(&self, key: &str) -> bool {
        self.resume_open(key).is_some_and(|call| call.reparented)
    }

    fn prefix_end_outcome(&self, key: &str) -> Option<String> {
        if !self.resuming() {
            return None;
        }
        self.loaded()?
            .ended
            .get(key)
            .map(|(outcome, _)| outcome.clone())
    }

    fn consume_prefix_discarded_answer(
        &self,
        req: &EffectRequest,
    ) -> Result<Option<Event>, String> {
        self.consume_discarded_answer(req)
    }

    fn prefix_has_discarded_answer(&self, key: &str) -> bool {
        self.resuming()
            && self
                .loaded()
                .is_some_and(|loaded| loaded.has_discarded_answer(key))
    }

    fn prefix_completed(&self, key: &str) -> Option<Amounts> {
        if !self.resuming() {
            return None;
        }
        self.loaded()?.completed.get(key).copied()
    }

    fn resume_output(&self, event: &RatioEvent) -> Result<bool, String> {
        let Some((resume, loaded)) = self.resume.as_ref().zip(self.loaded()) else {
            return Ok(false);
        };
        let key = event.key.to_string();
        let Some(expected) = loaded.outputs.get(&key) else {
            return Ok(false);
        };
        let actual = self.digest(
            &codec::request_text(&event.builtin, &event.args),
            event.secret,
        );
        if &actual != expected {
            return Err(format!(
                "the output effect at `{key}` differs from the tape"
            ));
        }
        lock(&resume.cursor).consume_line("out", &key);
        lock(&self.rep).outputs_seen.push(key);
        Ok(true)
    }

    fn resume_progress(&self, branch: &str) -> u64 {
        self.resume
            .as_ref()
            .map_or(0, |resume| lock(&resume.cursor).progress(branch))
    }

    fn program(&self, program: &Arc<Prepared>) {
        *lock(&self.program) = Some(Arc::clone(program));
    }

    fn turn_start(&self, seed: [u8; 32], root: &FrameCtx) {
        self.turn_start_with_overlay(seed, root, None);
    }

    fn turn_start_with_overlay(
        &self,
        seed: [u8; 32],
        root: &FrameCtx,
        overlay: Option<crate::overlay::Pin>,
    ) {
        if let Some(l) = self.loaded() {
            if l.overlay != overlay {
                self.diverge("the selected tune overlay differs from the tape's".to_owned());
                return;
            }
            // The load verified the tape against ledgers built from its header: the header
            // must be the replaying session's frame, or a roomier one could lift its caps.
            if l.root != *root.path {
                self.diverge(format!(
                    "the tape's root `{}` is not the session's `{}`",
                    l.root, root.path
                ));
            } else if l.root_caps != root.scope.budget {
                self.diverge("the tape's root caps are not the session's".to_owned());
            } else if l.root_width != root.scope.width {
                self.diverge(format!(
                    "the tape's root width {} is not the session's {}",
                    l.root_width, root.scope.width
                ));
            }
            if let Some(resume) = &self.resume
                && self.divergence().is_none()
            {
                let mut cursor = lock(&resume.cursor);
                if cursor.started.replace(Instant::now()).is_some() {
                    self.diverge("the resumed tape already had a turn start".into());
                }
            }
            return;
        }
        let o = self.options();
        let mut fields = vec![
            ("tape".to_owned(), J::Int(i64::from(TAPE_VERSION))),
            (
                "ratio".to_owned(),
                J::Str(env!("CARGO_PKG_VERSION").to_owned()),
            ),
            ("ir".to_owned(), J::Int(i64::from(ratio_ir::IR_VERSION))),
            (
                "mode".to_owned(),
                J::Str(
                    if o.mode == RecordMode::Full {
                        "full"
                    } else {
                        "default"
                    }
                    .to_owned(),
                ),
            ),
            ("headless".to_owned(), J::Bool(o.headless)),
            ("seed".to_owned(), J::Str(hex(&seed))),
            ("root".to_owned(), J::Str(root.path.to_string())),
            ("caps".to_owned(), caps_j(&root.scope.budget)),
            ("width".to_owned(), J::Int(i64::from(root.scope.width))),
        ];
        if let Some(pin) = overlay
            && let Some(hash) = pin.overlay_hash
        {
            fields.push(("overlay_hash".to_owned(), J::Str(hex(&hash))));
            fields.push(("overlay_base".to_owned(), J::Str(hex(&pin.closure_hash))));
        }
        let mut r = lock(&self.rec);
        let header = J::Obj(fields).text();
        if r.header.replace(header.clone()).is_some() && matches!(r.sink, SinkState::Streaming(_)) {
            // One tape host writes one turn to its sink.
            r.sink = SinkState::Lost;
        }
        r.publish(&header);
    }

    fn record(&self, ev: Event) {
        if let Some(resume) = self.resume.as_ref().filter(|_| self.resuming()) {
            if !self.consume_prefix_event(&ev)
                && matches!(
                    ev,
                    Event::Steps { .. }
                        | Event::Timer { .. }
                        | Event::Complete { .. }
                        | Event::Honoured { .. }
                        | Event::Ended { .. }
                )
            {
                lock(&resume.cursor).buffer.push(ev);
            }
            return;
        }
        if self.replaying() {
            return;
        }
        let mut r = lock(&self.rec);
        if r.truncated {
            return;
        }
        r.seq += 1;
        let line = ev.to_j(r.seq).text();
        // The event is held twice (its line and the event itself): both count.
        if !TapeHost::room(&mut r, line.len().saturating_mul(2)) {
            return;
        }
        r.publish(&line);
        r.lines.push(line);
        r.events.push(ev);
    }

    fn output(&self, ev: &RatioEvent) {
        let key = ev.key.to_string();
        let digest = self.digest(&codec::request_text(&ev.builtin, &ev.args), ev.secret);
        match self.loaded() {
            Some(l) => {
                lock(&self.rep).outputs_seen.push(key.clone());
                if l.mode == RecordMode::Full {
                    match l.outputs.get(&key) {
                        Some(d) if *d == digest => {}
                        _ => self.diverge(format!(
                            "the output effect at `{key}` differs from the tape's"
                        )),
                    }
                }
            }
            None => {
                if lock(&self.rec).full {
                    let j = J::Obj(vec![
                        ("out".to_owned(), J::Str(key)),
                        ("d".to_owned(), J::Str(digest)),
                    ]);
                    let _ = self.push_line(j.text());
                }
            }
        }
    }

    fn answered(
        &self,
        req: &EffectRequest,
        result: &Result<Value, HostError>,
    ) -> Result<(), String> {
        if self.replaying() {
            if self.resuming() {
                self.check_resume_answer(req, result)?;
            }
            return match lock(&self.rep).diverged.clone() {
                Some(d) => Err(d),
                None => Ok(()),
            };
        }
        let o = self.options();
        let (builtin, args) = digest_args(req, &o.redaction_key);
        let labelled = args.iter().any(|(_, v)| crate::sink::check(v).is_err());
        let request = if builtin == "agents.spawn_as" && codec::has_spawn_context(&args) {
            let Some(program) = self.program_of() else {
                return Err(
                    "the spawn context request has no prepared program for its digest".to_owned(),
                );
            };
            codec::spawn_request_text(&builtin, &args, &program)
                .map_err(|error| format!("the spawn context request cannot be digested: {error}"))?
        } else {
            codec::request_text(&builtin, &args)
        };
        let q = self.digest(&request, labelled);
        let key = req.key().to_string();
        let mut m = vec![
            ("e".to_owned(), J::Str(key.clone())),
            ("q".to_owned(), J::Str(q)),
        ];
        let stored = match result {
            Ok(v) => {
                let scrubbed = if builtin == "session.turn"
                    && !req
                        .frame
                        .scope
                        .sees
                        .has(crate::frame::SeesItem::Attachments)
                {
                    crate::args::hidden_turn_attachments(&crate::heap::Heap::unmetered(), v)
                        .map_err(|_| "could not hide attachments in the session turn".to_owned())?
                } else {
                    None
                };
                let v = scrubbed.as_ref().unwrap_or(v);
                // An answer that cannot be written fails the turn: an entry left out would
                // only be found missing by a replay.
                let program = self.program_of();
                let j = codec::encode_answer(&builtin, v, program.as_deref()).map_err(|m| {
                    format!("the answer to `{builtin}` at `{key}` cannot be recorded: {m}")
                })?;
                let labelled = crate::sink::check(v).is_err();
                self.store_body(&o, &mut m, ("v", "b"), j, labelled, v.labels())
            }
            Err(e) => {
                let j = codec::encode_error(e);
                // Its kind survives a redaction, so a lenient replay knows what it was.
                m.push((
                    "k".to_owned(),
                    J::Str(j.str("err").unwrap_or_default().to_owned()),
                ));
                let (labelled, labels) = error_labels(e);
                self.store_body(&o, &mut m, ("x", "xb"), j, labelled, labels)
            }
        };
        if !stored {
            return Ok(());
        }
        if matches!(
            crate::host::bridge::classify(req),
            crate::host::bridge::Call::Stream(_)
        ) {
            m.push(("t".to_owned(), J::Str("stream".to_owned())));
        }
        let _ = self.push_line(J::Obj(m).text());
        Ok(())
    }

    fn verify_cancelled_refinement(&self, req: &EffectRequest) -> Result<(), String> {
        self.check_cancelled_refinement(req)
    }

    fn admission_named(&self, key: &str) -> Option<Decision> {
        let loaded = self.loaded()?;
        if self.resuming()
            && loaded.events.iter().rev().find_map(|event| match event {
                Event::Admit { key: recorded, .. } | Event::Refuse { key: recorded, .. }
                    if recorded == key =>
                {
                    Some(true)
                }
                Event::Wait { key: recorded } if open::base(recorded) == open::base(key) => {
                    Some(false)
                }
                _ => None,
            }) == Some(false)
        {
            return None;
        }
        loaded.admissions.get(key).copied()
    }

    fn admitted_in(&self, key: &str) -> Option<String> {
        self.loaded()?.admitted_in.get(key).cloned()
    }

    fn held_named(&self, key: &str) -> Option<Amounts> {
        self.loaded()?.held.get(key).copied()
    }

    fn frame_room(&self, path: &str) -> Option<Caps> {
        self.loaded()?.rooms.get(path).copied()
    }

    fn replayed_agent_admission(&self, key: &EffectKey) -> Option<bool> {
        let loaded = self.loaded()?;
        if loaded.version < 10 {
            return None;
        }
        let issued = loaded.issued_operations.contains(&key.to_string());
        // An interrupted prefix can cut before issue, leaving this decision to the scheduler.
        (issued || !self.resuming()).then_some(issued)
    }

    fn replayed_agent_refusal(&self, key: &EffectKey) -> Option<&str> {
        self.loaded()?
            .agent_refusals
            .get(&key.to_string())
            .map(String::as_str)
    }

    fn consume_agent_refusal(&self, key: &EffectKey, limiter: &str) -> bool {
        let key = key.to_string();
        let matches = self
            .loaded()
            .and_then(|loaded| loaded.agent_refusals.get(&key))
            .map(String::as_str)
            == Some(limiter);
        let consumed = matches
            && if self.resuming() {
                self.consume_prefix_event(&Event::AgentRefuse {
                    key: key.clone(),
                    limiter: limiter.to_owned(),
                })
            } else {
                lock(&self.rep).agent_refusals_seen.insert(key.clone())
            };
        if !consumed {
            self.diverge(format!(
                "the agent refusal at `{key}` is missing, differs, or was already consumed"
            ));
        }
        consumed
    }

    fn completed_named(&self, key: &str) -> Option<Amounts> {
        let l = self.loaded()?;
        let a = l.completed.get(key).copied();
        if let Some(amounts) = a {
            self.consume("complete", key, |event| {
                matches!(event,
                Event::Complete { actual, .. } if actual.0 == amounts)
            });
        } else if !self.resuming() {
            self.diverge(format!("the tape has no completion for `{key}`"));
        }
        a
    }

    fn cancel_point(&self, branch: &str) -> Option<(u64, u64)> {
        self.loaded()?.cancels.get(branch).copied()
    }

    fn timeout_point(&self, branch: &str, scope: u32) -> Option<(u64, u64)> {
        self.loaded()?
            .timeouts
            .get(&(branch.to_owned(), scope))
            .copied()
    }

    fn skipped(&self, construct: &str, index: u32) -> bool {
        self.loaded()
            .is_some_and(|l| l.skipped.contains(&(construct.to_owned(), index)))
    }

    fn winner(&self, construct: &str) -> Option<u32> {
        self.loaded()?.winners.get(construct).copied()
    }

    fn first_failure(&self, construct: &str) -> Option<u32> {
        self.loaded()?.failures.get(construct).copied()
    }

    fn step_total(&self, branch: &str) -> Option<u64> {
        self.loaded()?.steps.get(branch).copied()
    }

    fn check_steps(&self, branch: &str, steps: u64) -> Result<(), String> {
        let Some(l) = self.loaded() else {
            return Ok(());
        };
        match l.steps.get(branch) {
            Some(&s) if s == steps => {
                self.consume("steps", branch, |_| true);
                Ok(())
            }
            Some(&s) => Err(format!(
                "the branch `{branch}` took {steps} steps; the tape says {s}"
            )),
            None if self.resuming() => Ok(()),
            None => Err(format!(
                "the tape has no step total for the branch `{branch}`"
            )),
        }
    }

    fn check_ended(&self, key: &EffectKey) -> Result<(), String> {
        let Some(l) = self.loaded() else {
            return Ok(());
        };
        let k = key.to_string();
        if l.ended.contains_key(&k) || l.reparented.contains(&k) {
            self.consume("ended", &k, |_| true);
            self.consume_all("reparent", &k, |_| true);
            Ok(())
        } else if self.resuming() {
            Ok(())
        } else {
            Err(format!(
                "the tape has no outcome for the cancelled call `{k}`"
            ))
        }
    }

    fn divergence(&self) -> Option<String> {
        lock(&self.rep).diverged.clone()
    }

    fn check_stream_usage(&self, key: &str, charged: crate::host::Usage) -> Result<(), String> {
        if !self.replaying() {
            return Ok(());
        }
        match lock(&self.rep).stream_usage.get(key) {
            Some(taped) if *taped != charged => Err(format!(
                "the stream at `{key}` was charged {}+{} tokens and {} cost, taped as {}+{} and {}",
                charged.input_tokens,
                charged.output_tokens,
                charged.cost,
                taped.input_tokens,
                taped.output_tokens,
                taped.cost
            )),
            _ => Ok(()),
        }
    }

    fn value_digest(&self, v: &Value) -> String {
        let program = self.program_of();
        let text = codec::encode_in(v, false, program.as_deref())
            .map(|j| j.text())
            .unwrap_or_default();
        self.digest(&text, crate::sink::check(v).is_err())
    }

    fn name(&self, text: &str, labelled: bool) -> String {
        self.digest(text, labelled)
    }

    fn cache_decision(&self, at: &str) -> Option<CacheDecision> {
        let value = self.loaded()?.cache_decisions.get(at).cloned()?;
        self.consume("cache_miss", at, |_| true);
        self.consume("cache_wait", at, |_| true);
        self.consume("cache_hit", at, |_| true);
        self.consume("cache_cycle", at, |_| true);
        Some(value)
    }

    fn cache_outcome(&self, at: &str) -> Option<String> {
        let value = self.loaded()?.cache_outcomes.get(at).cloned()?;
        self.consume("cache_done", at, |_| true);
        Some(value)
    }

    fn cache_promotion(&self, from: &str) -> Option<String> {
        let value = self.loaded()?.cache_promotions.get(from).cloned()?;
        self.consume("cache_promote", &value, |_| true);
        Some(value)
    }

    fn cache_value(&self, at: &str, text: &str, labels: Labels) {
        if self.replaying() {
            return;
        }
        let o = self.options();
        let v = Value::text(text).with_labels(labels);
        let Ok(j) = codec::encode(&v, true) else {
            return;
        };
        let mut m = vec![
            ("e".to_owned(), J::Str(at.to_owned())),
            ("q".to_owned(), J::Str("cache".to_owned())),
        ];
        if self.store_body(&o, &mut m, ("v", "b"), j, !labels.is_empty(), labels) {
            let _ = self.push_line(J::Obj(m).text());
        }
    }

    fn cached_value(&self, at: &str) -> Option<Result<(String, Labels), String>> {
        let l = self.loaded()?;
        let e = l.entries.get(at)?;
        if e.req != "cache" {
            return Some(Err(format!("the entry `{at}` is not a cache value")));
        }
        let v = match &e.res {
            Res::Value(j) => codec::decode(j),
            Res::Blob { name, labels } => match l.blobs.get(name) {
                Some(Some(data)) => json::parse(data)
                    .and_then(|j| codec::decode(&j))
                    .map(|v| v.with_labels(*labels)),
                Some(None) => Err(format!(
                    "the cache value at `{at}` was redacted from this headless tape"
                )),
                None => Err(format!("the blob `{name}` is missing")),
            },
            Res::Error(_) | Res::ErrorBlob { .. } => {
                Err(format!("the cache value at `{at}` is an error"))
            }
        };
        Some(v.and_then(|v| match v.as_text() {
            Some(t) => Ok((t.to_owned(), v.labels())),
            None => Err(format!("the cache value at `{at}` is not stored JSON")),
        }))
    }

    fn fold_order(&self, construct: &str) -> Vec<u32> {
        self.loaded()
            .and_then(|l| l.folds.get(construct).cloned())
            .unwrap_or_default()
    }

    fn clock(&self, key: &str) -> Option<(i64, i32)> {
        let value = self.loaded()?.clocks.get(key).copied()?;
        self.consume("clock", key, |_| true);
        Some(value)
    }

    fn reading(&self, key: &str) -> Option<Caps> {
        let value = self.loaded()?.readings.get(key).copied()?;
        self.consume("reading", key, |_| true);
        Some(value)
    }

    fn fit(&self, key: &str) -> Option<FitRec> {
        let value = self.loaded()?.fits.get(key).cloned()?;
        self.consume("fit", key, |_| true);
        Some(value)
    }

    fn select(&self, key: &str) -> Option<SelectRec> {
        let value = self.loaded()?.selects.get(key).cloned()?;
        self.consume("select", key, |_| true);
        Some(value)
    }

    fn cap(&self, node: &str) -> Option<(String, Caps)> {
        let cap = self.loaded()?.caps.get(node).cloned()?;
        self.consume("cap", node, |_| true);
        Some(cap)
    }

    fn cap_refused(&self, key: &str) -> bool {
        self.loaded().is_some_and(|l| l.cap_refusals.contains(key))
    }

    fn admitted_card(&self, key: &str) -> Option<Card> {
        self.loaded()?.cards.get(key).copied()
    }

    fn note_divergence(&self, message: &str) {
        if self.replaying() {
            self.diverge(message.to_owned());
        }
    }

    fn check_rated_model(&self, key: &str, model: &str) -> Result<(), String> {
        let Some(l) = self.loaded() else {
            return Ok(());
        };
        let value = l.entries.get(key).and_then(|e| match &e.res {
            Res::Value(j) => codec::decode(j).ok(),
            Res::Blob { name, .. } => l
                .blobs
                .get(name)
                .and_then(Option::as_ref)
                .and_then(|t| json::parse(t).ok())
                .and_then(|j| codec::decode(&j).ok()),
            Res::Error(_) | Res::ErrorBlob { .. } => None,
        });
        // An error, or a body redacted from a headless tape, records no model.
        let Some(v) = value else {
            return Ok(());
        };
        let taped = v
            .field("model")
            .and_then(|m| m.as_text().map(str::to_owned));
        if taped.as_deref() == Some(model) {
            return Ok(());
        }
        let msg = format!(
            "the model at `{key}` resolves to `{model}`, but the tape recorded {}",
            taped.map_or_else(|| "none".to_owned(), |t| format!("`{t}`"))
        );
        self.diverge(msg.clone());
        Err(msg)
    }

    fn state_read(&self, package: &str) -> Option<String> {
        let value = self.loaded()?.states.get(package).cloned()?;
        self.consume("state", package, |_| true);
        Some(value)
    }

    fn turn_end(&self, outcome: &Outcome, program: &Prepared) -> Result<(), String> {
        let text = match outcome {
            Outcome::Returned(v) => format!("ok:{}", crate::to_json_text(program, v)),
            Outcome::Raised(e) => format!("err:{}", crate::to_json_text(program, e.value())),
        };
        let labelled = match outcome {
            Outcome::Returned(v) => crate::sink::check(v).is_err(),
            Outcome::Raised(e) => crate::sink::check(e.value()).is_err(),
        };
        let digest = self.digest(&text, labelled);
        let Some(l) = self.loaded() else {
            let j = J::Obj(vec![("end".to_owned(), J::Str(digest))]);
            let mut r = lock(&self.rec);
            let line = j.text();
            r.publish(&line);
            r.end = Some(line);
            return Ok(());
        };
        if let Some(d) = self.divergence() {
            return Err(d);
        }
        if !self.resuming() && !l.agent_refusals.is_empty() {
            let replay = lock(&self.rep);
            if let Some(key) = l
                .agent_refusals
                .keys()
                .filter(|key| !replay.agent_refusals_seen.contains(*key))
                .min()
            {
                return Err(format!("the agent refusal at `{key}` was not replayed"));
            }
        }
        match &l.reply {
            None if self.resuming() => Err("the resumed turn ended before its live switch".into()),
            Some(r) if *r == digest => Ok(()),
            Some(_) => Err("the turn's reply differs from the tape's (reply digest)".to_owned()),
            None => Err("the tape has no reply digest".to_owned()),
        }
    }
}

// ---- loading and verification ----

fn decode_hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// Reads and checks a tape's header into an empty [`Loaded`].
fn load_header(first: &str) -> Result<Loaded, String> {
    if first.len() > MAX_EVENT_LINE {
        return Err(format!("a header of {} bytes", first.len()));
    }
    let header = json::parse(first)?;
    let version = match header.int("tape") {
        Some(v) if READS_TAPE_VERSIONS.iter().any(|r| i64::from(*r) == v) => {
            u32::try_from(v).map_err(|_| "a bad tape version")?
        }
        v => {
            return Err(format!(
                "tape version {v:?}, but this library reads versions {READS_TAPE_VERSIONS:?}"
            ));
        }
    };
    match header.int("ir") {
        Some(v) if v == i64::from(ratio_ir::IR_VERSION) => {}
        v => {
            return Err(format!(
                "IR version {v:?}, but this library has IR version {}",
                ratio_ir::IR_VERSION
            ));
        }
    }
    Ok(Loaded {
        version,
        overlay: header_overlay(&header)?,
        seed: header
            .str("seed")
            .and_then(decode_hex32)
            .ok_or("a header without a seed")?,
        headless: matches!(header.get("headless"), Some(J::Bool(true))),
        mode: if header.str("mode") == Some("full") {
            RecordMode::Full
        } else {
            RecordMode::Default
        },
        root: {
            let root = header.str("root").unwrap_or("turn");
            bounded("root path", root)?;
            root.to_owned()
        },
        root_caps: header
            .get("caps")
            .map(caps_from)
            .transpose()?
            .unwrap_or(Caps::NONE),
        root_width: u32::try_from(header.int("width").unwrap_or(16)).map_err(|_| "a bad width")?,
        ..Loaded::default()
    })
}

fn header_overlay(header: &J) -> Result<Option<crate::overlay::Pin>, String> {
    match (header.get("overlay_base"), header.get("overlay_hash")) {
        (None, None) => Ok(None),
        (Some(J::Str(base)), Some(J::Str(overlay))) => {
            let closure_hash = decode_hex32(base).ok_or("a bad overlay base hash")?;
            let overlay_hash = decode_hex32(overlay).ok_or("a bad overlay hash")?;
            Ok(Some(crate::overlay::Pin {
                closure_hash,
                overlay_hash: Some(overlay_hash),
            }))
        }
        _ => Err("an incomplete tune overlay pin".to_owned()),
    }
}

/// Whether the lines after one go on being read.
#[derive(PartialEq, Eq)]
enum Lines {
    More,
    Stop,
}

/// Reads one body line, number `n` after the header, into `l`.
fn load_line(l: &mut Loaded, n: usize, line: &str) -> Result<Lines, String> {
    if n >= MAX_TAPE_LINES {
        return Err("too many lines".to_owned());
    }
    // Every line but a blob's (written as `{"blob":"…` exactly) holds a few bounded fields:
    // refuse a long one before parsing it.
    if !line.starts_with("{\"blob\":\"") && line.len() > MAX_EVENT_LINE {
        return Err(format!(
            "line {}: a line of {} bytes, over the limit of {MAX_EVENT_LINE} for anything but \
             a blob",
            n + 2,
            line.len()
        ));
    }
    let j = json::parse(line).map_err(|e| format!("line {}: {e}", n + 2))?;
    if j.get("truncated").is_some() {
        return Err(
            "recording stopped at the tape's size limit (truncated): the turn cannot be \
             replayed"
                .to_owned(),
        );
    }
    for field in ["blob", "e", "q", "b", "xb", "k", "t", "out", "d", "end"] {
        if let Some(v) = j.str(field) {
            bounded(field, v).map_err(|e| format!("line {}: {e}", n + 2))?;
        }
    }
    if let Some(name) = j.str("blob") {
        load_blob(l, &j, name)?;
    } else if let Some(key) = j.str("e") {
        load_entry(l, &j, key)?;
    } else if j.get("seq").is_some() {
        return load_event(l, n, &j);
    } else if let Some(key) = j.str("out") {
        l.outputs
            .insert(key.to_owned(), j.str("d").unwrap_or_default().to_owned());
    } else if let Some(end) = j.str("end") {
        l.reply = Some(end.to_owned());
    } else {
        return Err(format!("line {}: not a tape line", n + 2));
    }
    Ok(Lines::More)
}

/// Reads a blob line (`name` is its digest, or `r:…` when redacted).
fn load_blob(l: &mut Loaded, j: &J, name: &str) -> Result<(), String> {
    let data = j.str("data").map(str::to_owned);
    if let Some(d) = &data
        && blake3(d.as_bytes()).hex() != name
    {
        return Err(format!("the blob `{name}` does not match its digest"));
    }
    if data.is_none() && !name.starts_with("r:") {
        return Err(format!("the blob `{name}` has no data"));
    }
    l.blobs.insert(name.to_owned(), data);
    Ok(())
}

/// Reads an effect entry line (its response a value, an error, or a blob of either).
fn load_entry(l: &mut Loaded, j: &J, key: &str) -> Result<(), String> {
    let req = j
        .str("q")
        .ok_or("an entry without a request digest")?
        .to_owned();
    let labels = || Labels::from_bits(j.int("l").and_then(|x| u32::try_from(x).ok()).unwrap_or(0));
    let res = if let Some(v) = j.get("v") {
        Res::Value(v.clone())
    } else if let Some(x) = j.get("x") {
        Res::Error(x.clone())
    } else if let Some(b) = j.str("xb") {
        Res::ErrorBlob {
            name: b.to_owned(),
            labels: labels(),
        }
    } else if let Some(b) = j.str("b") {
        Res::Blob {
            name: b.to_owned(),
            labels: labels(),
        }
    } else {
        return Err("an entry without a response".to_owned());
    };
    l.entry_at.insert(key.to_owned(), l.events.len());
    let entry = Entry {
        req,
        res,
        stream: j.str("t") == Some("stream"),
    };
    if l.entries.insert(key.to_owned(), entry).is_some() {
        return Err(format!("two entries for `{key}`"));
    }
    Ok(())
}

/// Reads a turn sequence event line; a number out of order ends the reading (`verify` refuses
/// it).
fn load_event(l: &mut Loaded, n: usize, j: &J) -> Result<Lines, String> {
    let seq = j.uint("seq").ok_or("a malformed sequence number")?;
    let ev = Event::from_j(j)?;
    for f in event_fields(&ev) {
        bounded("path", f).map_err(|e| format!("line {}: {e}", n + 2))?;
    }
    if l.version < 10 && ev.since_version_10() {
        return Err(format!(
            "line {}: a `{}` event, which a version {} tape cannot hold",
            n + 2,
            ev.name(),
            l.version
        ));
    }
    l.event_sequences.push(seq);
    if seq != l.events.len() as u64 + 1 {
        // Numbered in order, from 1, without gaps: checked again by `verify`.
        l.events.push(ev);
        l.reply = Some(format!("seq:{seq}"));
        return Ok(Lines::Stop);
    }
    l.events.push(ev);
    Ok(Lines::More)
}

/// Checks the loaded entries against their blobs: every blob an entry names is there, and
/// every model reply's tokens are within bounds.
fn check_entries(l: &Loaded) -> Result<(), String> {
    for e in l.entries.values() {
        if let Res::Blob { name, .. } | Res::ErrorBlob { name, .. } = &e.res
            && !l.blobs.contains_key(name)
        {
            return Err(format!("the blob `{name}` is missing"));
        }
    }
    for (key, e) in &l.entries {
        let body = match &e.res {
            Res::Value(j) => Some(j.clone()),
            Res::Blob { name, .. } => match l.blobs.get(name) {
                Some(Some(data)) => Some(json::parse(data)?),
                _ => None,
            },
            Res::Error(_) | Res::ErrorBlob { .. } => None,
        };
        if let Some(j) = body {
            check_tokens(&j).map_err(|m| format!("the entry `{key}`: {m}"))?;
        }
    }
    Ok(())
}

/// Checks the branch totals' counts, which bound the work `verify` does on them.
fn check_branch_counts(l: &Loaded) -> Result<(), String> {
    if l.steps.len() > MAX_TURN_BRANCHES {
        return Err(format!(
            "{} branch totals, more than a turn can start ({MAX_TURN_BRANCHES})",
            l.steps.len()
        ));
    }
    let segments = l.steps.keys().fold(0usize, |acc, k| {
        acc.saturating_add(k.matches('/').count() + 1)
    });
    if segments > MAX_TURN_BRANCH_SEGMENTS {
        return Err(format!(
            "branch paths of {segments} segments in all, more than a turn can make \
             ({MAX_TURN_BRANCH_SEGMENTS})"
        ));
    }
    Ok(())
}

/// Parses a tape, within the bounds, and checks its blobs.
fn load(text: &str) -> Result<Loaded, String> {
    if text.len() > MAX_TAPE_BYTES {
        return Err(format!("larger than {MAX_TAPE_BYTES} bytes"));
    }
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let first = lines.next().ok_or("empty")?;
    let mut l = load_header(first)?;
    for (n, line) in lines.enumerate() {
        if l.reply.is_some() {
            return Err(format!("line {}: tape data follows its end", n + 2));
        }
        if load_line(&mut l, n, line)? == Lines::Stop {
            return Ok(l);
        }
    }
    check_entries(&l)?;
    index(&mut l);
    check_branch_counts(&l)?;
    Ok(l)
}

/// A tape value without its label wrapper (`["L", bits, inner]`).
fn unlabelled(j: &J) -> &J {
    match j {
        J::Arr(v) if v.len() == 3 && matches!(&v[0], J::Str(t) if t == "L") => &v[2],
        _ => j,
    }
}

/// A tape value's record fields (`["r", {…}]`).
fn record_j(j: &J) -> Option<&[(String, J)]> {
    match unlabelled(j) {
        J::Arr(v) if v.len() == 2 && matches!(&v[0], J::Str(t) if t == "r") => match &v[1] {
            J::Obj(m) => Some(m),
            _ => None,
        },
        _ => None,
    }
}

/// A tape value's list items (`["l", […]]`).
fn list_j(j: &J) -> Option<&[J]> {
    match unlabelled(j) {
        J::Arr(v) if v.len() == 2 && matches!(&v[0], J::Str(t) if t == "l") => match &v[1] {
            J::Arr(xs) => Some(xs),
            _ => None,
        },
        _ => None,
    }
}

/// The bounds on a model reply's tokens: at most [`crate::model::MAX_TOKENS`], and
/// every log probability (the token's and its alternatives') finite and at most 0. Only an
/// entry shaped as a model reply (a record with `text` and `tokens`) is checked.
fn check_tokens(j: &J) -> Result<(), String> {
    let Some(fields) = record_j(j) else {
        return Ok(());
    };
    let get = |k: &str| fields.iter().find(|(n, _)| n == k).map(|(_, v)| v);
    let (Some(_), Some(tokens)) = (get("text"), get("tokens")) else {
        return Ok(());
    };
    let items = list_j(tokens).ok_or("a reply's tokens are not a list")?;
    if items.len() > crate::model::MAX_TOKENS {
        return Err(format!(
            "{} tokens, more than {}",
            items.len(),
            crate::model::MAX_TOKENS
        ));
    }
    let logprob = |t: &J| -> Result<(), String> {
        let lp = record_j(t)
            .and_then(|f| f.iter().find(|(n, _)| n == "logprob"))
            .map(|(_, v)| unlabelled(v));
        let bits = match lp {
            Some(J::Arr(v)) if v.len() == 2 && matches!(&v[0], J::Str(t) if t == "f") => {
                match &v[1] {
                    J::Str(h) => u64::from_str_radix(h, 16).ok(),
                    _ => None,
                }
            }
            _ => None,
        };
        let x = bits
            .map(f64::from_bits)
            .ok_or("a token without a log probability")?;
        if !x.is_finite() || x > 0.0 {
            return Err(format!("a log probability of {x}, not finite or above 0"));
        }
        Ok(())
    };
    for t in items {
        logprob(t)?;
        let top = record_j(t)
            .and_then(|f| f.iter().find(|(n, _)| n == "top"))
            .and_then(|(_, v)| list_j(v))
            .unwrap_or_default();
        for x in top {
            logprob(x)?;
        }
    }
    Ok(())
}

/// Builds the lookup tables replay asks.
fn index(l: &mut Loaded) {
    // The tables are filled while the events are read, so the events leave `l` meanwhile.
    let events = std::mem::take(&mut l.events);
    for ev in &events {
        match ev {
            Event::Frame { .. }
            | Event::Admit { .. }
            | Event::Complete { .. }
            | Event::Refuse { .. }
            | Event::Cap { .. } => index_ledger(l, ev),
            Event::Steps { .. }
            | Event::CancelPoint { .. }
            | Event::Ended { .. }
            | Event::Reparent { .. }
            | Event::RaceWon { .. }
            | Event::ParFailed { .. }
            | Event::TimeoutFired { .. }
            | Event::Skipped { .. }
            | Event::FoldDeliver { .. } => index_branch(l, ev),
            Event::CacheMiss { .. }
            | Event::CacheWait { .. }
            | Event::CacheCycle { .. }
            | Event::CacheHit { .. }
            | Event::CacheDone { .. }
            | Event::CachePromote { .. } => index_cache(l, ev),
            Event::Clock { .. }
            | Event::Reading { .. }
            | Event::Fit { .. }
            | Event::Select { .. }
            | Event::StateRead { .. } => index_record(l, ev),
            Event::Issue { key, builtin } => {
                l.issued_operations.insert(key.clone());
                if builtin == "agents.reports_available"
                    && let Some((site, _)) = key.rsplit_once('#')
                {
                    l.portable_delegation_sites.insert(site.to_owned());
                }
            }
            Event::AgentRefuse { key, limiter } => {
                l.agent_refusals.insert(key.clone(), limiter.clone());
            }
            Event::Wait { .. }
            | Event::CacheLeave { .. }
            | Event::Timer { .. }
            | Event::Sleep { .. }
            | Event::Resume { .. }
            | Event::Interrupted { .. }
            | Event::Honoured { .. } => {}
        }
    }
    l.events = events;
}

/// Indexes the frame, admission, refusal, completion and cascade events.
fn index_ledger(l: &mut Loaded, ev: &Event) {
    match ev {
        Event::Frame {
            path,
            caps,
            width,
            system,
            ..
        } => {
            l.frames
                .insert(path.clone(), (*caps, *width, system.clone()));
        }
        Event::Admit {
            key,
            frame,
            max,
            held,
            model,
        } => {
            if let Some(m) = model {
                l.cards.insert(key.clone(), m.card);
            }
            l.admissions.insert(key.clone(), Decision::Admit(*max));
            l.admitted_in.insert(key.clone(), frame.clone());
            l.held.insert(key.clone(), held.0);
            l.completed.remove(key);
        }
        Event::Complete { key, actual } => {
            l.completed.insert(key.clone(), actual.0);
        }
        Event::Refuse {
            key,
            frame,
            which,
            by_cap,
            ..
        } => {
            l.admitted_in.insert(key.clone(), frame.clone());
            if let Some(k) = BudgetKind::ALL.into_iter().find(|k| k.name() == which) {
                l.admissions.insert(key.clone(), Decision::Refuse(k));
            }
            if *by_cap {
                l.cap_refusals.insert(key.clone());
            }
        }
        Event::Cap { node, frame, caps } => {
            l.caps.insert(node.clone(), (frame.clone(), *caps));
        }
        _ => {}
    }
}

/// Indexes the branch, outcome and construct events.
fn index_branch(l: &mut Loaded, ev: &Event) {
    match ev {
        Event::Steps { branch, steps } => {
            l.steps.insert(branch.clone(), *steps);
        }
        Event::CancelPoint {
            branch,
            effects,
            steps,
        } => {
            l.cancels.insert(branch.clone(), (*effects, *steps));
        }
        Event::Ended {
            key,
            outcome,
            digest,
        } => {
            l.ended
                .insert(key.clone(), (outcome.clone(), digest.clone()));
        }
        Event::Reparent { key, .. } => {
            l.reparented.insert(key.clone());
        }
        Event::RaceWon { construct, index } => {
            l.winners.insert(construct.clone(), *index);
        }
        Event::ParFailed { construct, index } => {
            l.failures.insert(construct.clone(), *index);
        }
        Event::TimeoutFired {
            branch,
            scope,
            effects,
            steps,
        } => {
            l.timeouts
                .insert((branch.clone(), *scope), (*effects, *steps));
        }
        Event::Skipped { construct, index } => {
            l.skipped.insert((construct.clone(), *index));
        }
        Event::FoldDeliver { construct, index } => {
            l.folds.entry(construct.clone()).or_default().push(*index);
        }
        _ => {}
    }
}

/// Indexes the cache events.
fn index_cache(l: &mut Loaded, ev: &Event) {
    match ev {
        Event::CacheMiss { at, .. } => {
            l.cache_decisions.insert(at.clone(), CacheDecision::Miss);
        }
        Event::CacheWait { at, producer, .. } => {
            l.cache_decisions.insert(
                at.clone(),
                CacheDecision::Wait {
                    producer: producer.clone(),
                },
            );
        }
        Event::CacheCycle { at, .. } => {
            l.cache_decisions.insert(at.clone(), CacheDecision::Cycle);
        }
        Event::CacheHit { at, from, .. } => {
            l.cache_decisions
                .insert(at.clone(), CacheDecision::Hit { from: from.clone() });
        }
        Event::CacheDone { at, outcome, .. } => {
            l.cache_outcomes.insert(at.clone(), outcome.clone());
        }
        Event::CachePromote { at, from, .. } => {
            l.cache_promotions.insert(from.clone(), at.clone());
        }
        _ => {}
    }
}

/// Indexes the clock, reading, fit, select and state events.
fn index_record(l: &mut Loaded, ev: &Event) {
    match ev {
        Event::Clock {
            key,
            micros,
            offset,
        } => {
            l.clocks.insert(key.clone(), (*micros, *offset));
        }
        Event::Reading { key, values, .. } => {
            l.readings.insert(key.clone(), *values);
        }
        Event::Fit { key, rec } => {
            l.fits.insert(key.clone(), rec.clone());
        }
        Event::Select { key, rec } => {
            l.selects.insert(key.clone(), rec.clone());
        }
        Event::StateRead { package, digest } => {
            l.states.insert(package.clone(), digest.clone());
        }
        _ => {}
    }
}

/// Checks every stream entry field by field (its bounds included), whether or not the replay
/// reaches it: a malformed one is refused before the turn starts.
fn check_streams(l: &Loaded) -> Result<(), String> {
    let mut keys: Vec<&String> = l.entries.keys().collect();
    keys.sort();
    for key in keys {
        let e = &l.entries[key];
        if !e.stream {
            continue;
        }
        let v = match &e.res {
            Res::Value(j) => codec::decode(j),
            Res::Blob { name, .. } => match l.blobs.get(name) {
                Some(Some(data)) => json::parse(data).and_then(|j| codec::decode(&j)),
                // Redacted from a headless tape: nothing to check.
                _ => continue,
            },
            Res::Error(_) | Res::ErrorBlob { .. } => continue,
        };
        let v = v.map_err(|m| format!("the stream at `{key}`: {m}"))?;
        let _taped = crate::driver::read_stream_record(&v)
            .map_err(|m| format!("the stream at `{key}`: {m}"))?;
    }
    Ok(())
}

/// Whether the effect key `key` (or a sub-key `key~i`) is of the frame `frame`: the frame is
/// the turn's `root` or ends in a frame segment (`<name>@s<site>#<occurrence>`, the only kind
/// holding `@`), and the key is the frame's path, then only branch segments, then its
/// `e<site>#<occurrence>`. An admission or refusal recorded in another frame would charge, or
/// be checked against, that frame's ledgers instead of the call's own.
fn in_frame(key: &str, frame: &str, root: &str) -> bool {
    if frame != root && !frame.rsplit('/').next().is_some_and(|s| s.contains('@')) {
        return false;
    }
    let Some(rest) = key.strip_prefix(frame).and_then(|r| r.strip_prefix('/')) else {
        return false;
    };
    let mut segments: Vec<&str> = rest.split('/').collect();
    let Some(effect) = segments.pop() else {
        return false;
    };
    let effect = effect.split_once('~').map_or(effect, |(e, _)| e);
    effect.starts_with('e')
        && !effect.contains('@')
        && segments.iter().all(|s| !s.is_empty() && !s.contains('@'))
}

/// Whether a `frame` event's `path` has the shape of a frame opened in `parent`: the parent's
/// path itself (an entry), or the parent's path, then only branch segments, then one frame
/// segment (the only kind holding `@`).
fn frame_shaped(path: &str, parent: &str) -> bool {
    if path == parent {
        return true;
    }
    let Some(rest) = path.strip_prefix(parent).and_then(|r| r.strip_prefix('/')) else {
        return false;
    };
    let mut segments: Vec<&str> = rest.split('/').collect();
    let Some(own) = segments.pop() else {
        return false;
    };
    own.contains('@') && segments.iter().all(|s| !s.is_empty() && !s.contains('@'))
}

/// `event N`, the place a failed check names (the turn sequence counts from 1).
fn event_at(i: usize) -> String {
    format!("event {}", i + 1)
}

/// What `verify` rebuilds while it walks the turn sequence: the ledgers its frame events
/// open, the reservations its admissions hold, and the checkers of its cache and record
/// events.
struct Walk<'a> {
    l: &'a Loaded,
    ledgers: Ledgers,
    nodes: HashMap<&'a str, NodeId>,
    /// Cascade nodes (`cap` events), apart from frames: no frame opens below one, and only
    /// model admissions name one. Each with the node of the frame it is under (a cascade's
    /// refusal is its frame's first) and that frame's path (its calls' own frame).
    cap_nodes: HashMap<&'a str, (NodeId, NodeId, &'a str)>,
    held: HashMap<&'a str, crate::frame::Reservation>,
    floor: floor::FloorVerification<'a>,
    caches: crate::control::graph::Verifier,
    folds: HashMap<&'a str, HashSet<u32>>,
    fit_keys: HashSet<&'a str>,
    select_keys: HashSet<&'a str>,
    /// Each frame's room at its event.
    rooms: &'a mut HashMap<String, Caps>,
}

impl<'a> Walk<'a> {
    fn new(l: &'a Loaded, rooms: &'a mut HashMap<String, Caps>) -> Self {
        let (ledgers, root) = Ledgers::new(l.root_caps, l.root_width.max(1));
        let mut nodes: HashMap<&str, NodeId> = HashMap::new();
        nodes.insert(&l.root, root);
        Walk {
            l,
            ledgers,
            nodes,
            cap_nodes: HashMap::new(),
            held: HashMap::new(),
            floor: floor::FloorVerification::default(),
            caches: crate::control::graph::Verifier::default(),
            folds: HashMap::new(),
            fit_keys: HashSet::new(),
            select_keys: HashSet::new(),
            rooms,
        }
    }

    /// Admits a model call on node `n`, within `outer` (a cascade's frame node) if given.
    fn admit_model(
        &self,
        n: NodeId,
        outer: Option<NodeId>,
        call: &ModelCall,
    ) -> crate::frame::Admission {
        match outer {
            Some(o) => self.ledgers.admit_model_within(n, o, call),
            None => self.ledgers.admit_model(n, call),
        }
    }

    /// Checks event `i` against the state, and moves the state on by it.
    fn step(&mut self, i: usize, ev: &'a Event) -> Result<(), String> {
        self.check_floor_giveback(i, ev)?;
        match ev {
            Event::CacheMiss { .. }
            | Event::CacheWait { .. }
            | Event::CacheCycle { .. }
            | Event::CacheHit { .. }
            | Event::CacheDone { .. }
            | Event::CachePromote { .. }
            | Event::CacheLeave { .. } => self.cache_event(i, ev),
            Event::FoldDeliver { .. } | Event::Fit { .. } | Event::Select { .. } => {
                self.record_once(i, ev)
            }
            Event::Reading {
                key,
                frame,
                kind,
                values,
            } => self.reading(i, key, frame, kind, values),
            Event::Frame {
                path,
                parent,
                caps,
                width,
                ..
            } => self.frame(i, path, parent, *caps, *width),
            Event::Cap { node, frame, caps } => self.cap(i, node, frame, *caps),
            Event::Admit {
                key,
                frame,
                held,
                max,
                model,
            } => self.admit(i, key, frame, (held.0, *max), model.as_ref()),
            Event::Refuse {
                key,
                frame,
                which,
                model,
                by_cap,
            } => self.refuse(i, (key, frame, which), model.as_ref(), *by_cap),
            Event::AgentRefuse { key, limiter } => {
                agent_refusal::check_ancestry(i, key, limiter, &self.l.root, &self.nodes)
            }
            Event::Complete { key, actual } => self.complete(i, key, actual.0),
            Event::Wait { key } => {
                self.record_floor_wait(i, key);
                Ok(())
            }
            Event::Ended {
                key,
                outcome,
                digest,
            } => check_ended(self.l, key, outcome, digest.as_ref())
                .map_err(|e| format!("{}: {e}", event_at(i))),
            Event::Clock { .. }
            | Event::StateRead { .. }
            | Event::Steps { .. }
            | Event::CancelPoint { .. }
            | Event::Reparent { .. }
            | Event::RaceWon { .. }
            | Event::ParFailed { .. }
            | Event::TimeoutFired { .. }
            | Event::Skipped { .. }
            | Event::Issue { .. }
            | Event::Timer { .. }
            | Event::Sleep { .. }
            | Event::Resume { .. }
            | Event::Interrupted { .. }
            | Event::Honoured { .. } => Ok(()),
        }
    }

    fn complete(&mut self, i: usize, key: &str, actual: Amounts) -> Result<(), String> {
        let r = self
            .held
            .remove(key)
            .ok_or_else(|| format!("{}: `{key}` completed without an admission", event_at(i)))?;
        self.ledgers
            .complete(&r, actual)
            .map_err(|_| format!("{}: `{key}` completed twice", event_at(i)))?;
        Ok(())
    }

    fn cache_event(&mut self, i: usize, ev: &Event) -> Result<(), String> {
        let caches = &mut self.caches;
        let r = match ev {
            Event::CacheMiss { at, branch, cache } => caches.miss(at, branch, cache),
            Event::CacheWait {
                at,
                branch,
                cache,
                producer,
            } => caches.wait(at, branch, cache, producer, false),
            Event::CacheCycle {
                at,
                branch,
                cache,
                producer,
            } => caches.wait(at, branch, cache, producer, true),
            Event::CacheHit {
                at,
                branch,
                cache,
                from,
            } => caches.hit(at, branch, cache, from, self.l.entries.contains_key(at)),
            Event::CacheDone { at, cache, outcome } => caches.done(at, cache, outcome),
            Event::CachePromote { at, cache, from } => caches.promote(at, cache, from),
            Event::CacheLeave { at, cache } => caches.leave(at, cache),
            _ => Ok(()),
        };
        r.map_err(|e| format!("{}: {e}", event_at(i)))
    }

    /// Events of which each key or branch may appear once.
    fn record_once(&mut self, i: usize, ev: &'a Event) -> Result<(), String> {
        let twice = match ev {
            Event::FoldDeliver { construct, index } => {
                (!self.folds.entry(construct).or_default().insert(*index))
                    .then(|| format!("`{construct}` delivers branch {index} twice"))
            }
            Event::Fit { key, .. } => (!self.fit_keys.insert(key.as_str()))
                .then(|| format!("the fit `{key}` is recorded twice")),
            Event::Select { key, .. } => (!self.select_keys.insert(key.as_str()))
                .then(|| format!("the select `{key}` is recorded twice")),
            _ => None,
        };
        twice.map_or(Ok(()), |m| Err(format!("{}: {m}", event_at(i))))
    }

    /// A reading must be what the rebuilt ledgers give at that point, for every amount they
    /// carry (`steps` and `wall` are not on the turn sequence).
    fn reading(
        &self,
        i: usize,
        key: &str,
        frame: &str,
        kind: &str,
        values: &Caps,
    ) -> Result<(), String> {
        let n = *self
            .nodes
            .get(frame)
            .ok_or_else(|| format!("{}: a reading in an unknown frame", event_at(i)))?;
        let (tokens, cost, model_calls, tool_calls) = if kind == "left" {
            let r = self.ledgers.remaining(n);
            (r.tokens, r.cost, r.model_calls, r.tool_calls)
        } else {
            let s = self.ledgers.spent(n);
            (
                Some(s.tokens),
                Some(s.cost),
                Some(s.model_calls),
                Some(s.tool_calls),
            )
        };
        if (tokens, cost, model_calls, tool_calls)
            != (
                values.tokens,
                values.cost,
                values.model_calls,
                values.tool_calls,
            )
        {
            return Err(format!(
                "{}: the reading `{key}` does not follow from the rebuilt ledgers",
                event_at(i)
            ));
        }
        Ok(())
    }

    fn frame(
        &mut self,
        i: usize,
        path: &'a str,
        parent: &str,
        caps: Caps,
        width: u32,
    ) -> Result<(), String> {
        if !frame_shaped(path, parent) {
            return Err(format!(
                "{}: the frame `{path}` is not a frame path below `{parent}`",
                event_at(i)
            ));
        }
        let p = *self
            .nodes
            .get(parent)
            .ok_or_else(|| format!("{}: a frame below an unknown frame", event_at(i)))?;
        let mut room = self.ledgers.remaining(p);
        room.steps = caps.steps;
        room.wall = caps.wall;
        self.rooms.insert(path.to_owned(), room);
        let n = self
            .ledgers
            .open(p, caps, width)
            .ok_or_else(|| format!("{}: a frame below a closed frame", event_at(i)))?;
        self.nodes.insert(path, n);
        Ok(())
    }

    fn cap(&mut self, i: usize, node: &'a str, frame: &'a str, caps: Caps) -> Result<(), String> {
        // The node is named by the key of the cascade's first call, of its frame.
        if !in_frame(node, frame, &self.l.root) {
            return Err(format!(
                "{}: the cascade node `{node}` is not a call of `{frame}`",
                event_at(i)
            ));
        }
        let p = *self
            .nodes
            .get(frame)
            .ok_or_else(|| format!("{}: a cascade node below an unknown frame", event_at(i)))?;
        if self.nodes.contains_key(node) || self.cap_nodes.contains_key(node) {
            return Err(format!(
                "{}: the cascade node `{node}` is named twice",
                event_at(i)
            ));
        }
        let n = self
            .ledgers
            .open(p, caps, 1)
            .ok_or_else(|| format!("{}: a cascade node below a closed frame", event_at(i)))?;
        self.cap_nodes.insert(node, (n, p, frame));
        Ok(())
    }

    /// `inputs` is the recorded reservation and its effective `max_tokens`.
    fn admit(
        &mut self,
        i: usize,
        key: &'a str,
        frame: &str,
        inputs: (Amounts, Option<u64>),
        model: Option<&ModelCall>,
    ) -> Result<(), String> {
        // A cascade's attempt is admitted against its node, which is under the call's
        // own frame; any other call in that frame.
        let cap = model.and(self.cap_nodes.get(frame).copied());
        if !in_frame(key, cap.map_or(frame, |c| c.2), &self.l.root) {
            return Err(format!(
                "{}: `{key}` is admitted in `{frame}`, not its own frame",
                event_at(i)
            ));
        }
        let n = self
            .nodes
            .get(frame)
            .copied()
            .or(cap.map(|c| c.0))
            .ok_or_else(|| format!("{}: an admission in an unknown frame", event_at(i)))?;
        let uncoverable = || format!("{}: `{key}` was not coverable", event_at(i));
        let r = match model {
            None => self.ledgers.admit_tool(n).map_err(|_| uncoverable())?,
            Some(call) => match self.admit_model(n, cap.map(|c| c.1), call) {
                crate::frame::Admission::Admitted(r) => r,
                _ => return Err(uncoverable()),
            },
        };
        if r.held != inputs.0 || r.max_tokens != inputs.1 {
            return Err(format!(
                "{}: `{key}`'s reservation does not follow from its recorded inputs",
                event_at(i)
            ));
        }
        if self.held.insert(key, r).is_some() {
            return Err(format!("{}: `{key}` admitted twice", event_at(i)));
        }
        Ok(())
    }

    /// A refusal must have been one: the same admission is refused now, by the same budget, in
    /// the call's own frame, and (a cascade's) by the node the tape says, which is under that
    /// frame. `at` is the refused call's key, its frame and the budget that refused it.
    fn refuse(
        &mut self,
        i: usize,
        at: (&str, &str, &str),
        model: Option<&ModelCall>,
        by_cap: bool,
    ) -> Result<(), String> {
        let (key, frame, which) = at;
        let outer = model.and(self.cap_nodes.get(frame).copied());
        if !in_frame(key, outer.map_or(frame, |c| c.2), &self.l.root) {
            return Err(format!(
                "{}: `{key}` is refused in `{frame}`, not its own frame",
                event_at(i)
            ));
        }
        let cap = outer.map(|c| c.0);
        let n = self
            .nodes
            .get(frame)
            .copied()
            .or(cap)
            .ok_or_else(|| format!("{}: a refusal in an unknown frame", event_at(i)))?;
        let refused = match model {
            None => match self.ledgers.admit_tool(n) {
                Ok(r) => {
                    let _ = self.ledgers.cancel(&r);
                    None
                }
                Err(r) => Some(r),
            },
            Some(call) => match self.admit_model(n, outer.map(|c| c.1), call) {
                crate::frame::Admission::Admitted(r) => {
                    let _ = self.ledgers.cancel(&r);
                    None
                }
                crate::frame::Admission::Refused(r) => Some(r),
                crate::frame::Admission::Wait { .. } if cap.is_none() && !by_cap => {
                    self.floor_refusal(i, key, frame, n, call)
                }
                crate::frame::Admission::Wait { .. } => None,
            },
        };
        if refused.map(|r| r.which.name()) != Some(which) {
            return Err(format!(
                "{}: `{key}` is recorded refused by `{which}`, which its inputs do not give",
                event_at(i)
            ));
        }
        let by_node = cap.is_some() && refused.map(|r| r.node) == cap;
        if by_cap != by_node {
            return Err(format!(
                "{}: `{key}`'s refusal is recorded as {}its cascade node's own, which its \
                 inputs do not give",
                event_at(i),
                if by_cap { "" } else { "not " }
            ));
        }
        Ok(())
    }
}

/// Checks a cancellation outcome against the entries: a drained call has its discarded
/// response and its digest; a call that never ran has neither.
fn check_ended(
    l: &Loaded,
    key: &str,
    outcome: &str,
    digest: Option<&String>,
) -> Result<(), String> {
    match (outcome, digest, l.entries.get(key)) {
        ("drained", Some(d), Some(e)) => {
            let body = match &e.res {
                Res::Value(j) => Some(j.clone()),
                Res::Blob { name, .. } => l
                    .blobs
                    .get(name)
                    .and_then(Option::as_ref)
                    .and_then(|t| json::parse(t).ok()),
                Res::Error(_) | Res::ErrorBlob { .. } => None,
            };
            // A body holding an enum value is read back only in its program: its
            // digest is that of its text without labels, as it was taken.
            let v = body.and_then(|j| match codec::decode(&j) {
                Ok(v) => Some(value_digest(&v).hex()),
                Err(_) if codec::holds_variant(&j) => {
                    Some(blake3(codec::unlabelled(&j).text().as_bytes()).hex())
                }
                Err(_) => None,
            });
            // A keyed digest (a labelled answer of a headless tape) can only be
            // checked with the session's key; its body is redacted anyway.
            let keyed = d.starts_with("k:")
                && matches!(&e.res, Res::Blob { name, .. } if name.starts_with("r:"));
            if !keyed && v.is_none_or(|v| v != *d) {
                return Err(format!(
                    "the drained call `{key}` does not match its response"
                ));
            }
            Ok(())
        }
        // Drained with a failure: the failure is its entry.
        ("drained", None, Some(e)) if matches!(e.res, Res::Error(_) | Res::ErrorBlob { .. }) => {
            Ok(())
        }
        // Never ran, or (`failed`, `unacknowledged`) was ended by the scheduler at
        // its bound or grace, or (`interrupted`, checked above) a restart cut it off.
        (
            "aborted" | "abandoned" | "withdrawn" | "failed" | "unacknowledged" | "interrupted",
            None,
            None,
        ) => Ok(()),
        _ => Err(format!(
            "the outcome of `{key}` disagrees with the tape's entries"
        )),
    }
}

/// Each branch's step total, summed into every prefix node of its path below its nearest
/// enclosing branch. A branch's total includes the branches nested in it, so a cap counts a
/// branch only when no branch between it and the cap's frame encloses it. In time linear in
/// the paths' length: every `/`-prefix of a path is a node of `trie`, built one segment at a
/// time (each segment hashed once).
fn step_sums<'a>(l: &'a Loaded, trie: &mut PrefixTrie<'a>) -> HashMap<u32, u64> {
    // Every branch's prefix ids are a slice `(start, len)` of one shared vector.
    let mut all_ids: Vec<u32> = Vec::new();
    let mut branches: Vec<(usize, usize, u64)> = Vec::with_capacity(l.steps.len());
    let mut is_branch: HashMap<u32, usize> = HashMap::new();
    for (label, n) in &l.steps {
        let (frame, branch) = label.split_once('|').unwrap_or((label.as_str(), ""));
        let start = all_ids.len();
        let at = trie.insert_into(0, frame.split('/'), &mut all_ids);
        if !branch.is_empty() {
            trie.insert_into(at, branch.split('/'), &mut all_ids);
        }
        let last = all_ids.last().copied().unwrap_or(0);
        // Labels naming the same path add up, as before.
        if let Some(&i) = is_branch.get(&last) {
            branches[i].2 = branches[i].2.saturating_add(*n);
            all_ids.truncate(start);
        } else {
            is_branch.insert(last, branches.len());
            branches.push((start, all_ids.len() - start, *n));
        }
    }
    let mut sums: HashMap<u32, u64> = HashMap::new();
    for &(start, len, n) in &branches {
        let ids = &all_ids[start..start + len];
        // The nearest enclosing branch: the longest proper prefix that is a branch.
        let floor = ids[..ids.len().saturating_sub(1)]
            .iter()
            .rposition(|id| is_branch.contains_key(id));
        let from = floor.map_or(0, |f| f + 1);
        for id in &ids[from..] {
            let x = sums.entry(*id).or_insert(0);
            *x = x.saturating_add(n);
        }
    }
    sums
}

/// The branches' step totals stay within every steps cap: the turn's, and each frame's own.
/// Each cap is compared with its frame's node's sum.
fn check_step_totals(l: &Loaded) -> Result<(), String> {
    let mut trie = PrefixTrie::default();
    let sums = step_sums(l, &mut trie);
    let caps = std::iter::once((l.root.as_str(), l.root_caps.steps)).chain(
        l.events.iter().filter_map(|e| match e {
            Event::Frame { path, caps, .. } => Some((path.as_str(), caps.steps)),
            _ => None,
        }),
    );
    for (frame, cap) in caps {
        let Some(cap) = cap else { continue };
        let total = trie
            .find(frame.split('/'))
            .and_then(|id| sums.get(&id).copied())
            .unwrap_or(0);
        if total > cap {
            return Err(format!(
                "the branches' step totals in `{frame}` exceed its steps cap ({total} > {cap})"
            ));
        }
    }
    Ok(())
}

/// Every admitted call was completed, and has its answer or (cancelled) its outcome; every
/// re-parented call has its outcome: deleting an `ended` or `complete` line is caught.
fn check_calls_closed(
    l: &Loaded,
    v10: &resumable::Resumable<'_>,
    walk: &Walk<'_>,
) -> Result<(), String> {
    v10.end()?;
    if let Some(key) = walk.held.keys().next() {
        return Err(format!("`{key}` was admitted but never completed"));
    }
    for (i, ev) in l.events.iter().enumerate() {
        // The further tool calls of one effect (`key~i`, `dispatch_all`) share its answer
        // or outcome. A call refused after its last admission (a part-way refusal: `admit k`,
        // `refuse k~1`) was never issued and records neither. The same holds for a floor batch
        // that gave back every reservation before waiting and was never admitted again.
        if let Event::Admit { key, .. } = ev
            && !l.entries.contains_key(open::base(key))
            && !l.ended.contains_key(open::base(key))
            && !v10.calls().refused_after_admit(key)
            && !walk.returned_for_floor_wait(i)
        {
            return Err(format!("`{key}` has neither an answer nor an outcome"));
        }
    }
    for key in &l.reparented {
        if !l.ended.contains_key(key) {
            return Err(format!("the re-parented call `{key}` has no outcome"));
        }
    }
    // Every outcome needs its call: a withdrawn call never ran, so it has no entry.
    for (key, (outcome, _)) in &l.ended {
        if outcome != "drained" && l.entries.contains_key(key) {
            return Err(format!("`{key}` is recorded {outcome} but has a response"));
        }
    }
    Ok(())
}

/// Verifies the tape against itself: the turn sequence is numbered without gaps; replaying
/// its ledger events in sequence order into ledgers built from its frame events reproduces
/// every admission (its reservation and effective `max_tokens`), refusal and completion; the
/// branches' step totals stay within the turn's limit; and every cancellation outcome agrees
/// with the entries (a drained call has its discarded response and its digest; a call that
/// never ran has neither). Each frame's room at its event goes to `rooms`.
fn verify(
    l: &Loaded,
    rooms: &mut HashMap<String, Caps>,
    mode: Verification,
) -> Result<Vec<OpenCall>, String> {
    if l.reply.as_deref().is_some_and(|r| r.starts_with("seq:")) {
        return Err("the turn sequence is not numbered in order".to_owned());
    }
    agent_refusal::check_conflicts(l)?;
    check_streams(l)?;
    let mut walk = Walk::new(l, rooms);
    // The version 10 rules, and the entries in their places among the events.
    let mut v10 = resumable::Resumable::new(l);
    let mut entries: Vec<(usize, &str)> =
        l.entry_at.iter().map(|(k, at)| (*at, k.as_str())).collect();
    entries.sort_unstable();
    let mut entries = entries.into_iter().peekable();
    for (i, ev) in l.events.iter().enumerate() {
        while let Some((_, key)) = entries.next_if(|(e, _)| *e <= i) {
            v10.entry(key)?;
        }
        v10.check(i, ev, &walk.nodes, &walk.held)?;
        walk.step(i, ev)?;
        v10.apply(ev, l.event_sequences[i]);
    }
    for (_, key) in entries {
        v10.entry(key)?;
    }
    if mode == Verification::Complete {
        walk.caches.end()?;
        check_step_totals(l)?;
        check_calls_closed(l, &v10, &walk)?;
        return Ok(Vec::new());
    }

    check_step_totals(l)?;
    v10.check_resolutions(false)?;
    let calls = v10.calls();
    let mut keys = calls.open();
    keys.extend(
        l.reparented
            .iter()
            .filter(|key| !l.ended.contains_key(*key) && !l.entries.contains_key(*key))
            .map(String::as_str),
    );
    keys.sort_unstable();
    keys.dedup();
    Ok(keys
        .into_iter()
        .map(|key| OpenCall {
            key: key.to_owned(),
            admitted_since_wait: calls.admitted_since_wait(key),
            issue_sequence: calls.current_issue_sequence(key),
            reparented: l.reparented.contains(key),
        })
        .collect())
}

#[cfg(test)]
mod frame_of_key {
    use super::in_frame;

    #[test]
    fn a_key_is_of_its_frame_alone() {
        assert!(in_frame("turn/e3#0", "turn", "turn"));
        assert!(in_frame("turn/e3#0~2", "turn", "turn"));
        assert!(in_frame(
            "turn/h@s1#0/c4#0.b1/c9#2.fold/e3#1",
            "turn/h@s1#0",
            "turn"
        ));
        // A frame below, or above, is another frame.
        assert!(!in_frame("turn/h@s1#0/e3#0", "turn", "turn"));
        assert!(!in_frame("turn/e3#0", "turn/h@s1#0", "turn"));
        assert!(!in_frame("turn/c4#0.b1/h@s1#0/e3#0", "turn", "turn"));
        // A sibling whose path starts with the frame's is not it.
        assert!(!in_frame("turn/h@s1#01/e3#0", "turn/h@s1#0", "turn"));
        assert!(!in_frame("turn//e3#0", "turn", "turn"));
        assert!(!in_frame("turn/c4#0.b1", "turn", "turn"));
        // A frame must be the root or end in a frame segment.
        assert!(!in_frame(
            "turn/h@s1#0/c4#0.b1/e3#0",
            "turn/h@s1#0/c4#0.b1",
            "turn"
        ));
    }

    #[test]
    fn a_frame_path_is_its_parents_then_one_frame_segment() {
        use super::frame_shaped;
        assert!(frame_shaped("turn", "turn"));
        assert!(frame_shaped("turn/h@s1#0", "turn"));
        assert!(frame_shaped("turn/h@s1#0/c4#0.b1/with@s9#0", "turn/h@s1#0"));
        assert!(!frame_shaped("turn/h@s1#0/c4#0.b1", "turn/h@s1#0"));
        assert!(!frame_shaped("turn/h@s1#0/g@s2#0", "turn"));
        assert!(!frame_shaped("turn/h@s1#01", "turn/h@s1#0"));
        assert!(!frame_shaped("turn//h@s1#0", "turn"));
    }
}
