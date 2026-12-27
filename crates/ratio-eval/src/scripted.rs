//! `ScriptedHost`: a host answering from scripts, for tests and for the host contract suite
//! (chapter 10, "Where cross-repository tests live").
//!
//! It holds a tool table (each tool's cancellation class, declared bound and behaviour), a
//! queue of model replies and model cards, operation and approval scripts, the session's
//! scope and a record of every frame it opened (checked like any host must: against its own
//! record of the parent), and the secret paths. It enforces the secrecy sinks itself from the
//! per-call flag, as an engine does at dispatch, so the contract suite can drive it without
//! the guard. It records what it saw: calls in start order with their deadlines, how each
//! cancelled call ended, the events emitted and the frames opened.
//!
//! **Scripted replies** (slice T). A model call takes the first queued reply ([`Scripted`])
//! whose `when` is a substring of the **request text** (the system text, then each message's
//! role name and text, joined with blank lines), else the first queued reply without `when`;
//! a reply's `attempt` and `sample`, when given, must also match (the request's attempt, and
//! the index of the innermost branch the call is made in). With
//! [`ScriptedHost::strict_branches`] (the testing host), a call made in a concurrent branch takes
//! only a reply that names it (`when`, `attempt` or `sample`), and fails when none or several
//! different ones do, so which branch gets which reply never depends on timing. A call no reply
//! answers fails with "no scripted reply", naming the request's `model.prompt_hash` and its
//! first 200 characters; the failure is also kept ([`ScriptedHost::script_failures`]).
//!
//! The host never answers `eval.script_model`, `eval.script_tool`, `eval.script_agent` or
//! `eval.agent_calls`: those script and read the testing host
//! only ([`crate::testing`]), and every other host answers them `Invalid`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use crate::frame::{FrameCtx, FrameKind, FrameOrigin, Location, MainSystem, Scope, check_within};
use crate::host::{
    ApprovalRequest, CancelClass, CancelOutcome, ChatRequest, ConvId, ConvSelector, CountMethod,
    Countable, DeniedBy, Digest, EffectCtx, EffectKey, Finish, FrameOutcome, Host, HostError,
    HostFuture, Labelled, ModelCard, ModelRef, ModelRequest, ModelResponse, Operation, RatioEvent,
    SinkRule, TokenCount, TokenLogprob, ToolCall, ToolClass, ToolInvocation, ToolOutcome, Usage,
    sink_rule,
};
use crate::labels::Labels;
use crate::value::Value;

mod checkpoint;
mod images;
#[cfg(test)]
mod operation_handler_tests;

pub(crate) use checkpoint::ScriptCheckpoint;
pub use images::{ImageCallPart, ImageModelCall};

use images::{ModelMedia, scripted_input_tokens};

/// The reply to a request its watch stops: the signal and a token's usage, and no scripted
/// reply taken.
fn stopped_for_loop(
    req: &ModelRequest,
    signal: Option<crate::host::LoopSignal>,
) -> Option<ModelResponse> {
    let watch = req.loop_watch?;
    (watch.action == crate::host::LoopAction::Stop && signal.is_some()).then(|| ModelResponse {
        usage: Usage {
            output_tokens: 1,
            ..Usage::default()
        },
        finish: crate::host::Finish::Cancelled,
        loop_signal: signal,
        ..ModelResponse::default()
    })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a scripted tool does when called.
#[derive(Clone, Debug)]
pub enum Behaviour {
    /// Answers at once.
    Reply(Value),
    /// Answers after a delay.
    After(Duration, Value),
    /// Fails (`ToolFailed`).
    Fail(String),
    /// Never finishes by itself: only its deadline, its declared bound or (for an `abort`
    /// tool) its cancellation ends it.
    Never,
    /// Waits until this many calls of the tool are in flight at once, then answers: it can
    /// only finish under real concurrency.
    Barrier(usize, Value),
    /// Answers from the list, one per call, in call order (the last repeats).
    Sequence(Vec<Result<Value, String>>),
    /// Waits for an approval first ([`ScriptedHost::pending_approvals`]); then answers.
    Approval(Value),
    /// By the text of the call's first argument: answers from that argument's list, one per
    /// call, in call order (the last repeats); an argument not listed answers `()`.
    PerArg(Vec<(String, Vec<Result<Value, String>>)>),
}

/// A scripted model reply: which call it answers (`when`, `attempt`, `sample`) and what
/// it answers.
#[derive(Clone, Debug)]
pub struct Scripted {
    /// A substring of the request text the call must have.
    pub when: Option<String>,
    /// The request's attempt it answers (`ModelRequest::attempt`: samples, repairs).
    pub attempt: Option<u32>,
    /// The index of the innermost branch the call must be made in.
    pub sample: Option<u32>,
    /// The reply's text with its labels, or the error the call fails with.
    pub answer: Result<Labelled<String>, HostError>,
    /// What the call used. `None`: no input, and output `⌈bytes / 4⌉` (unless `count_input`).
    pub usage: Option<Usage>,
    /// With no `usage`: count a text request's input as `⌈bytes / 4⌉` (the testing host's default).
    /// Image requests always count input unless `usage` is set.
    pub count_input: bool,
    /// Token log probabilities, given when the request asks for them.
    pub tokens: Option<Vec<TokenLogprob>>,
    pub finish: Finish,
    /// The tool calls the reply carries (`HOST_API_VERSION` 5), in order.
    pub tool_calls: Vec<ToolCall>,
}

impl Scripted {
    /// A reply of `text` with `labels`, answering any call.
    #[must_use]
    pub fn text(text: &str, labels: Labels) -> Scripted {
        Scripted {
            when: None,
            attempt: None,
            sample: None,
            answer: Ok(Labelled::new(text.to_owned(), labels)),
            usage: None,
            count_input: false,
            tokens: None,
            finish: Finish::Done,
            tool_calls: Vec::new(),
        }
    }

    /// The reply with these tool calls, finishing as `tool_calls`.
    #[must_use]
    pub fn with_tool_calls(mut self, calls: Vec<ToolCall>) -> Scripted {
        self.tool_calls = calls;
        self.finish = Finish::ToolCalls;
        self
    }

    /// Whether the reply names the call it answers (what a call in a concurrent branch needs).
    fn names_its_call(&self) -> bool {
        self.when.is_some() || self.attempt.is_some() || self.sample.is_some()
    }

    /// What the reply answers, for comparing two replies that both match.
    fn fingerprint(&self) -> String {
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}",
            self.answer, self.usage, self.count_input, self.tokens, self.finish, self.tool_calls
        )
    }
}

/// The text a scripted reply's `when` is matched against: the system text, then each
/// message's role name and text, joined with blank lines.
#[must_use]
pub fn request_text(r: &crate::prompt::Rendered) -> String {
    let mut parts = Vec::with_capacity(1 + 2 * r.messages.len());
    parts.push(r.system_text());
    for m in &r.messages {
        parts.push(m.role.name().to_owned());
        parts.push(m.text());
    }
    parts.join("\n\n")
}

/// The index of the innermost branch an effect is made in: the last `.b<index>` of its branch
/// path, else of its frame's path; `None` outside every branch.
#[must_use]
pub fn innermost_branch(key: &EffectKey) -> Option<u32> {
    let last = |path: &str| {
        path.split('/')
            .filter(|s| !s.contains('@'))
            .filter_map(|s| s.rsplit_once(".b").and_then(|(_, i)| i.parse::<u32>().ok()))
            .next_back()
    };
    last(&key.branch).or_else(|| last(&key.frame))
}

/// A tool of the scripted table.
#[derive(Clone, Debug)]
pub struct ToolSpec {
    pub class: ToolClass,
    pub behaviour: Behaviour,
}

/// An engine operation the host received: its built-in and arguments.
pub type SeenOp = (String, Vec<(Arc<str>, Value)>);

/// A call the host received.
#[derive(Clone, Debug)]
pub struct Seen {
    pub tool: String,
    pub key: String,
    pub deadline: Option<Instant>,
    pub secret: bool,
    pub args: Vec<(Arc<str>, Value)>,
    /// When the call started, and when it ended (`None` while it runs).
    pub started: Instant,
    pub finished: Option<Instant>,
}

/// A pending approval, answered by a test (or withdrawn by a cancellation), atomically.
#[derive(Debug, Default)]
pub struct ApprovalGate {
    state: Mutex<GateState>,
    wakers: Mutex<Vec<Waker>>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum GateState {
    #[default]
    Pending,
    Answered {
        approve: bool,
        for_session: bool,
    },
    Withdrawn,
}

impl ApprovalGate {
    /// The user answers. `false` when the prompt was already withdrawn: the answer is
    /// discarded entirely.
    pub fn answer(&self, approve: bool, for_session: bool) -> bool {
        let ok = {
            let mut s = lock(&self.state);
            if *s != GateState::Pending {
                return false;
            }
            *s = GateState::Answered {
                approve,
                for_session,
            };
            true
        };
        for w in std::mem::take(&mut *lock(&self.wakers)) {
            w.wake();
        }
        ok
    }

    /// The call's scope was cancelled. `false` when the answer came first.
    fn withdraw(&self) -> bool {
        let mut s = lock(&self.state);
        if *s != GateState::Pending {
            return false;
        }
        *s = GateState::Withdrawn;
        true
    }

    fn state(&self, waker: &Waker) -> GateState {
        let s = *lock(&self.state);
        if s == GateState::Pending {
            lock(&self.wakers).push(waker.clone());
        }
        *lock(&self.state)
    }
}

#[derive(Debug, Default)]
struct Barrier {
    arrived: usize,
    wakers: Vec<Waker>,
}

/// The element a child frame's path adds to its parent's: zero or more branch elements
/// (`c<site>#<occurrence>.b<index>`), then one frame element `<name>@s<site>#<occurrence>`;
/// `None` unless `child` is `parent` and exactly that.
fn child_element<'a>(parent: &str, child: &'a str) -> Option<(&'a str, u32)> {
    let rest = child.strip_prefix(parent)?.strip_prefix('/')?;
    let mut parts: Vec<&str> = rest.split('/').collect();
    let last = parts.pop()?;
    // Canonical digits: no leading zero unless the number is 0.
    let number = |s: &str| {
        !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'))
    };
    for b in parts {
        let (c, idx) = b.split_once(".b")?;
        let (site, occ) = c.strip_prefix('c')?.split_once('#')?;
        if !(number(site) && number(occ) && number(idx)) {
            return None;
        }
    }
    let (name, tail) = last.rsplit_once("@s")?;
    let (site, occ) = tail.split_once('#')?;
    if name.is_empty() || !number(site) || !number(occ) {
        return None;
    }
    Some((name, site.parse().ok()?))
}

/// A frame the host has a record of.
#[derive(Clone, Debug)]
struct Record {
    scope: Scope,
    #[allow(dead_code, reason = "kept with the record for inspection")]
    kind: FrameKind,
    /// Opened by `open_frame` (the session's own record is not, and is never closed).
    created: bool,
}

type OperationHandler =
    dyn Fn(&FrameCtx, &Operation) -> Option<Result<Value, HostError>> + Send + Sync;

type ToolHandler = dyn Fn(&ToolInvocation) -> Option<Result<Value, HostError>> + Send + Sync;

/// A frame's effective authority at a scripted host boundary.
#[derive(Clone, Debug)]
pub struct ScopeObservation {
    /// `open_frame` for an admitted frame, otherwise the operation or event builtin.
    pub action: String,
    /// The frame path supplied to the host.
    pub path: String,
    /// The effective scope supplied to the host.
    pub scope: Arc<Scope>,
}

/// The host's state.
#[derive(Default)]
struct State {
    tools: HashMap<String, ToolSpec>,
    // Share unchanged queues across cuts and keep reply payloads shared on mutation.
    replies: Arc<VecDeque<Arc<Scripted>>>,
    /// Calls the script could not answer, with why (the test fails on any).
    script_failures: Vec<String>,
    cards: HashMap<String, ModelCard>,
    /// Programs' counts received (slice D), with their model.
    counts: Vec<(String, Countable)>,
    /// Every count received, admission's included.
    count_calls: usize,
    embed_calls: usize,
    /// Chat requests received, as the host saw them.
    chats: Vec<ChatRequest>,
    /// Engine operations received whole (their rendered prompt arguments included).
    operations: Vec<Operation>,
    ops: HashMap<String, VecDeque<Result<Value, String>>>,
    /// What the compactor used while each next call of a built-in was answered.
    compactions: HashMap<String, VecDeque<Vec<Usage>>>,
    operation_handler: Option<Arc<OperationHandler>>,
    tool_handler: Option<Arc<ToolHandler>>,
    /// The commitments store (R-HL/S8): what `commitments.*` is answered from when no answer
    /// is queued for it.
    commitments: crate::commitments::store::Store,
    /// `[harness.settings."<package>"]` of the user's and the environment's configuration, by
    /// `(package, key)`: what `meta.setting` is answered from (a key not listed is unset).
    settings: HashMap<(String, String), Value>,
    approvals: VecDeque<bool>,
    frames: HashMap<String, Vec<Record>>,
    secret_paths: Vec<String>,
    seen: Vec<Seen>,
    ended: Vec<(String, CancelOutcome)>,
    events: Vec<RatioEvent>,
    opened: Vec<String>,
    scope_trace: Option<Vec<ScopeObservation>>,
    closed: Vec<(String, FrameOutcome)>,
    sequence: HashMap<String, usize>,
    barriers: HashMap<String, Barrier>,
    gates: Vec<(String, Arc<ApprovalGate>)>,
    session_allowed: HashSet<String>,
    /// The packages loaded (name and IR hash), the harnesses and `with` sites they hold, and
    /// the entries this host started (each opens at most one entry frame).
    packages: HashSet<(Arc<str>, [u8; 32])>,
    harnesses: HashSet<FrameOrigin>,
    blocks: HashSet<([u8; 32], u32)>,
    entries: HashSet<FrameOrigin>,
    ops_seen: Vec<SeenOp>,
    asked: Vec<ApprovalRequest>,
    conversation_labels: HashMap<u64, Labels>,
    denied: HashSet<String>,
    model_calls: Vec<ModelRequest>,
    image_model_calls: Vec<ImageModelCall>,
    /// Scripted streams, one per `model.stream` call, in call order: the deltas, and the
    /// usage reported if the stream is cancelled (`None`: the host counts the text received).
    streams: VecDeque<(Vec<String>, Option<Usage>, StreamEnding)>,
    /// How each stream ended: the deltas delivered and whether it was cancelled.
    streamed: Vec<(usize, bool)>,
    /// Token log probabilities given with the next replies, in order.
    tokens: VecDeque<Vec<crate::host::TokenLogprob>>,
    /// The reasoning each next watched call streams, as deltas, in order.
    reasoning: VecDeque<Vec<String>>,
    /// The main-conversation system prompts the entry frames applied, in order, each with how
    /// it was applied (replacing the host's or appended to it).
    main_systems: Vec<MainSystem>,
}

impl State {
    fn record_scope(&mut self, action: &str, frame: &FrameCtx) {
        if let Some(trace) = &mut self.scope_trace {
            trace.push(ScopeObservation {
                action: action.to_owned(),
                path: frame.path.to_string(),
                scope: Arc::clone(&frame.scope),
            });
        }
    }
}

/// A host answering from scripts (see the module documentation).
pub struct ScriptedHost {
    st: Mutex<State>,
    root: Arc<str>,
    seed: [u8; 32],
    in_flight: AtomicUsize,
    peak: AtomicUsize,
    stopping: AtomicBool,
    jitter: AtomicU64,
    rogue: AtomicBool,
    frozen: AtomicBool,
    instant: AtomicBool,
    count_fails: AtomicBool,
    images: AtomicBool,
    /// Breaks the decoding contract (slice D): 1 answers a request that requires its schema
    /// enforced without a mechanism; 2 claims `grammar` for every request.
    lax_decoding: std::sync::atomic::AtomicU8,
    /// A call in a concurrent branch takes only a reply that names it (the testing host).
    strict: AtomicBool,
    /// The wall clock: UTC microseconds, advanced a millisecond at every reading.
    wall: std::sync::atomic::AtomicI64,
    /// Plays a host that does not offer Ratio tools (`HOST_API_VERSION` 7, R-HL/S1).
    no_ratio_tools: AtomicBool,
    no_typed_agent_reports: AtomicBool,
    /// Plays a host that assembles no section policy (`HOST_API_VERSION` 11).
    no_context_policy: AtomicBool,
    no_scoped_context: AtomicBool,
}

/// The scripted wall clock's first reading: 2026-01-01T00:00:00Z.
const WALL_START: i64 = 1_767_225_600_000_000;

impl std::fmt::Debug for ScriptedHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ScriptedHost")
    }
}

impl ScriptedHost {
    /// A host for a session with `scope`, whose frame paths start with `root`.
    /// Plays a host that does not offer Ratio tools (R-HL/S1): a program that declares one is
    /// refused at load.
    pub fn refuse_ratio_tools(&self) {
        self.no_ratio_tools.store(true, Ordering::SeqCst);
    }

    /// Refuses programs that use typed subagent reports.
    pub fn refuse_typed_agent_reports(&self) {
        self.no_typed_agent_reports.store(true, Ordering::SeqCst);
    }

    /// Makes [`Host::offers_scoped_context`] answer `false`: a host without scopes or culling.
    pub fn refuse_scoped_context(&self) {
        self.no_scoped_context.store(true, Ordering::SeqCst);
    }

    /// Refuses an append that carries a section policy.
    pub fn refuse_context_policy(&self) {
        self.no_context_policy.store(true, Ordering::SeqCst);
    }

    #[must_use]
    pub fn new(root: &str, scope: Scope) -> ScriptedHost {
        let mut st = State::default();
        st.frames.insert(
            root.to_owned(),
            vec![Record {
                scope,
                kind: FrameKind::Entry,
                created: false,
            }],
        );
        ScriptedHost {
            st: Mutex::new(st),
            root: Arc::from(root),
            seed: [42; 32],
            in_flight: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            stopping: AtomicBool::new(false),
            jitter: AtomicU64::new(0),
            rogue: AtomicBool::new(false),
            frozen: AtomicBool::new(false),
            instant: AtomicBool::new(false),
            count_fails: AtomicBool::new(false),
            images: AtomicBool::new(false),
            lax_decoding: std::sync::atomic::AtomicU8::new(0),
            strict: AtomicBool::new(false),
            wall: std::sync::atomic::AtomicI64::new(WALL_START),
            no_ratio_tools: AtomicBool::new(false),
            no_typed_agent_reports: AtomicBool::new(false),
            no_context_policy: AtomicBool::new(false),
            no_scoped_context: AtomicBool::new(false),
        }
    }

    /// The host with the turn's seed `seed` (what [`Host::seed`] answers).
    #[must_use]
    pub fn with_seed(mut self, seed: [u8; 32]) -> ScriptedHost {
        self.seed = seed;
        self
    }

    /// Resets the wall clock to its first reading, 2026-01-01T00:00:00Z (the testing host does
    /// at the start of every test and of its replay).
    pub fn reset_clock(&self) -> &Self {
        self.wall.store(WALL_START, Ordering::SeqCst);
        self
    }

    /// A call made in a concurrent branch takes only a reply that names it (`when`, `attempt`
    /// or `sample`), and fails when none, or several different ones, do (the testing host).
    pub fn strict_branches(&self) -> &Self {
        self.strict.store(true, Ordering::SeqCst);
        self
    }

    /// Queues a scripted reply.
    pub fn script(&self, reply: Scripted) -> &Self {
        let mut state = lock(&self.st);
        Arc::make_mut(&mut state.replies).push_back(Arc::new(reply));
        self
    }

    /// Records a call the script could not answer (the test fails on any).
    pub fn script_failure(&self, why: String) {
        lock(&self.st).script_failures.push(why);
    }

    /// The calls the script could not answer, with why, in order.
    #[must_use]
    pub fn script_failures(&self) -> Vec<String> {
        lock(&self.st).script_failures.clone()
    }

    /// How many queued model replies no call took.
    #[must_use]
    pub fn unconsumed_replies(&self) -> usize {
        lock(&self.st).replies.len()
    }

    /// Takes the reply for a model call (see the module documentation), or says why none
    /// answers it.
    fn take_reply(&self, req: &ModelRequest, key: &EffectKey) -> Result<Scripted, String> {
        let text = request_text(&req.rendered);
        let sample = innermost_branch(key);
        let branch = crate::host::guard_in_branch(key);
        let strict = branch && self.strict.load(Ordering::SeqCst);
        let mut st = lock(&self.st);
        let fits = |r: &Scripted| {
            r.attempt.is_none_or(|a| a == req.attempt)
                && r.sample.is_none_or(|s| Some(s) == sample)
                && r.when.as_deref().is_none_or(|w| text.contains(w))
        };
        let chosen = if strict {
            let named: Vec<usize> = (0..st.replies.len())
                .filter(|&i| st.replies[i].names_its_call() && fits(&st.replies[i]))
                .collect();
            match named.as_slice() {
                [] => None,
                [first, rest @ ..] => {
                    let f = st.replies[*first].fingerprint();
                    if rest.iter().any(|&i| st.replies[i].fingerprint() != f) {
                        return Err(format!(
                            "several different scripted replies match a call in the concurrent branch `{}`: script this call with `when`",
                            key.branch
                        ));
                    }
                    Some(*first)
                }
            }
        } else {
            (0..st.replies.len())
                .find(|&i| st.replies[i].when.is_some() && fits(&st.replies[i]))
                .or_else(|| {
                    (0..st.replies.len())
                        .find(|&i| st.replies[i].when.is_none() && fits(&st.replies[i]))
                })
        };
        let preview = || {
            if req.secret && req.rendered.has_images() {
                "[redacted]".to_owned()
            } else {
                text.chars().take(200).collect::<String>()
            }
        };
        match chosen.and_then(|i| Arc::make_mut(&mut st.replies).remove(i)) {
            Some(r) => Ok(Arc::unwrap_or_clone(r)),
            None if strict => Err(format!(
                "no scripted reply for a call in the concurrent branch `{}`: script this call with `when` (request {}: {})",
                key.branch,
                req.rendered.hash(),
                preview()
            )),
            None => Err(format!(
                "no scripted reply (request {}: {})",
                req.rendered.hash(),
                preview()
            )),
        }
    }

    /// The session a program runs in on this host (its root and scope).
    #[must_use]
    pub fn session(&self) -> crate::frame::Session {
        let scope = lock(&self.st)
            .frames
            .get(&*self.root)
            .and_then(|r| r.first())
            .map_or_else(Scope::session, |r| r.scope.clone());
        crate::frame::Session {
            scope,
            root: Arc::clone(&self.root),
        }
    }

    /// Adds a tool to the table.
    pub fn tool(&self, name: &str, class: ToolClass, behaviour: Behaviour) -> &Self {
        lock(&self.st)
            .tools
            .insert(name.to_owned(), ToolSpec { class, behaviour });
        self
    }

    /// Queues a model reply.
    pub fn reply(&self, text: &str, labels: Labels) -> &Self {
        self.script(Scripted::text(text, labels))
    }

    /// Queues a streamed reply for the next `model.stream`: its deltas, and what a cancelled
    /// request reports it used (`None`: the host counts the text it sent, as an engine does when
    /// the provider reports nothing).
    pub fn stream_reply(&self, deltas: &[&str], cancelled_usage: Option<Usage>) -> &Self {
        self.stream_script(deltas, cancelled_usage, StreamEnding::Normally)
    }

    /// Queues a streamed reply that ends as `ending` says.
    pub fn stream_script(
        &self,
        deltas: &[&str],
        cancelled_usage: Option<Usage>,
        ending: StreamEnding,
    ) -> &Self {
        lock(&self.st).streams.push_back((
            deltas.iter().map(|d| (*d).to_owned()).collect(),
            cancelled_usage,
            ending,
        ));
        self
    }

    /// Queues token log probabilities for the next reply that asks for them.
    pub fn reply_tokens(&self, tokens: Vec<crate::host::TokenLogprob>) -> &Self {
        lock(&self.st).tokens.push_back(tokens);
        self
    }

    /// How each stream ended: the deltas it delivered and whether it was cancelled.
    #[must_use]
    pub fn streamed(&self) -> Vec<(usize, bool)> {
        lock(&self.st).streamed.clone()
    }

    /// The main-conversation system prompts applied (one per entry frame that set one), each
    /// as [`MainSystem::Replace`] or [`MainSystem::Append`] with its rendered text.
    #[must_use]
    pub fn main_systems(&self) -> Vec<MainSystem> {
        lock(&self.st).main_systems.clone()
    }

    /// Adds a model card.
    pub fn card(&self, card: ModelCard) -> &Self {
        lock(&self.st).cards.insert(card.name.to_string(), card);
        self
    }

    /// The commitments store as it stands (its journal and owners).
    #[must_use]
    pub fn commitment_store(&self) -> crate::commitments::store::Store {
        lock(&self.st).commitments.clone()
    }

    /// Queues an answer for an engine operation.
    pub fn op(&self, builtin: &str, answer: Result<Value, String>) -> &Self {
        lock(&self.st)
            .ops
            .entry(builtin.to_owned())
            .or_default()
            .push_back(answer);
        self
    }

    /// The reasoning the next watched call (`ModelRequest::loop_watch`) with none queued yet
    /// streams. The host feeds it to a [`LoopDetector`](crate::host::LoopDetector): on a loop
    /// under [`LoopAction::Stop`](crate::host::LoopAction::Stop) the call takes no scripted
    /// reply; otherwise it is answered as scripted, with the signal.
    pub fn reasoning(&self, deltas: &[&str]) -> &Self {
        lock(&self.st)
            .reasoning
            .push_back(deltas.iter().map(|d| (*d).to_owned()).collect());
        self
    }

    /// What the watch finds in the next queued reasoning. The text goes no further.
    fn watched_signal(&self, req: &ModelRequest) -> Option<crate::host::LoopSignal> {
        req.loop_watch?;
        let deltas = lock(&self.st).reasoning.pop_front()?;
        let mut detector = crate::host::LoopDetector::new();
        deltas.iter().find_map(|d| detector.push(d))
    }

    /// Reports the compactor's model calls while the next call of `builtin` that has none queued
    /// yet is answered, as a host that compacts does through
    /// [`EffectCtx::compactor`](crate::host::EffectCtx::compactor). Answered operations,
    /// generations and chats report them; streams do not.
    pub fn compacts(&self, builtin: &str, calls: &[Usage]) -> &Self {
        lock(&self.st)
            .compactions
            .entry(builtin.to_owned())
            .or_default()
            .push_back(calls.to_vec());
        self
    }

    fn report_compaction(&self, builtin: &str, cx: &EffectCtx) {
        let queued = lock(&self.st)
            .compactions
            .get_mut(builtin)
            .and_then(VecDeque::pop_front);
        for usage in queued.into_iter().flatten() {
            cx.compactor.record(usage);
        }
    }

    /// Set a live fallback for operations without a queued or built-in scripted answer.
    /// The handler runs outside the scripted host's state lock.
    /// Replacing it also releases the previous handler outside the lock.
    pub fn operation_handler(
        &self,
        handler: impl Fn(&FrameCtx, &Operation) -> Option<Result<Value, HostError>>
        + Send
        + Sync
        + 'static,
    ) -> &Self {
        let handler: Arc<OperationHandler> = Arc::new(handler);
        let previous = lock(&self.st).operation_handler.replace(handler);
        drop(previous);
        self
    }

    /// Answers a call of a scripted tool from the call itself, so that a `dispatch` or
    /// `dispatch_all` can answer with results for the calls it carries. It is asked after the
    /// host's scope and secrecy checks, only for a tool registered with
    /// [`ScriptedHost::tool`]; `None` keeps that tool's behaviour. It runs outside the
    /// scripted host's state lock.
    pub fn tool_handler(
        &self,
        handler: impl Fn(&ToolInvocation) -> Option<Result<Value, HostError>> + Send + Sync + 'static,
    ) -> &Self {
        let handler: Arc<ToolHandler> = Arc::new(handler);
        let previous = lock(&self.st).tool_handler.replace(handler);
        drop(previous);
        self
    }

    /// Sets `key` in `[harness.settings."<package>"]`, as the host would read it from the user's
    /// or the environment's configuration. `meta.setting` is answered from these, by the
    /// package of its call site and its key; a key not set (or set for another package) is
    /// `none`. An answer queued with [`ScriptedHost::op`] for `meta.setting` comes first.
    /// `value` is the host's answer as given, so a test can also set what no host should answer
    /// (text over 4 KiB, a non-text value).
    pub fn setting(&self, package: &str, key: &str, value: Value) -> &Self {
        lock(&self.st)
            .settings
            .insert((package.to_owned(), key.to_owned()), value);
        self
    }

    /// Queues an approval answer.
    pub fn approval(&self, approve: bool) -> &Self {
        lock(&self.st).approvals.push_back(approve);
        self
    }

    /// A path pattern of `ratio.secret_paths` (`*.env` ends with `.env`; anything else is a
    /// whole path or a path's last component).
    pub fn secret_path(&self, pattern: &str) -> &Self {
        lock(&self.st).secret_paths.push(pattern.to_owned());
        self
    }

    /// Answers are delayed by a pseudo-random number of polls from `seed` (random
    /// completion orders); 0 turns it off.
    pub fn jitter(&self, seed: u64) -> &Self {
        self.jitter.store(seed, Ordering::Relaxed);
        self
    }

    /// Loads a program, as a host loads the packages it runs: their names and IR hashes, and
    /// the harnesses in them. Frames are checked against what was loaded.
    pub fn load(&self, program: &crate::Prepared) -> &Self {
        let l = program.loaded();
        lock(&self.st).blocks.extend(l.blocks);
        self.load_packages(l.packages, l.harnesses)
    }

    /// Loads `with` block sites (a package's IR hash and the block's node).
    pub fn load_blocks(&self, sites: impl IntoIterator<Item = ([u8; 32], u32)>) -> &Self {
        lock(&self.st).blocks.extend(sites);
        self
    }

    /// The host starts the session's entry: a harness entry (as its
    /// [`FrameOrigin::Entry`]) may then open its frame, once.
    pub fn start_entry(&self, entry: FrameOrigin) -> &Self {
        lock(&self.st).entries.insert(entry);
        self
    }

    /// Loads packages (name and IR hash) and the harnesses they hold.
    pub fn load_packages(
        &self,
        packages: impl IntoIterator<Item = (Arc<str>, [u8; 32])>,
        harnesses: impl IntoIterator<Item = FrameOrigin>,
    ) -> &Self {
        let mut st = lock(&self.st);
        st.packages.extend(packages);
        st.harnesses.extend(harnesses);
        self
    }

    /// Labels conversation `conv` (it holds a labelled message).
    pub fn label_conversation(&self, conv: u64, labels: Labels) -> &Self {
        lock(&self.st).conversation_labels.insert(conv, labels);
        self
    }

    /// A host that breaks the contract: it ignores cancellation tokens and declared bounds
    /// (for the scheduler's own bounds).
    pub fn rogue(&self) -> &Self {
        self.rogue.store(true, Ordering::SeqCst);
        self
    }

    /// A host that breaks the decoding contract (slice D): it answers a request with
    /// `require_schema` without enforcing the schema (no mechanism reported).
    pub fn ignore_require_schema(&self) -> &Self {
        self.lax_decoding.store(1, Ordering::SeqCst);
        self
    }

    /// A host that breaks the decoding contract (slice D): it claims `grammar` for every reply,
    /// a request without a schema included.
    pub fn claim_grammar(&self) -> &Self {
        self.lax_decoding.store(2, Ordering::SeqCst);
        self
    }

    /// A host whose tokenizer fails.
    pub fn failing_tokenizer(&self) -> &Self {
        self.count_fails.store(true, Ordering::SeqCst);
        self
    }

    /// A host whose timer never fires.
    pub fn frozen_timer(&self) -> &Self {
        self.frozen.store(true, Ordering::SeqCst);
        self
    }

    /// A host whose timer fires at once, whatever the deadline.
    pub fn instant_timer(&self) -> &Self {
        self.instant.store(true, Ordering::SeqCst);
        self
    }

    /// The engine operations received, with their arguments as the host saw them.
    #[must_use]
    pub fn ops_seen(&self) -> Vec<SeenOp> {
        lock(&self.st).ops_seen.clone()
    }

    /// `session.control stop`: from now on every in-flight call drains, whatever its class.
    pub fn stop_session(&self) {
        self.stopping.store(true, Ordering::SeqCst);
    }

    /// The tool calls received, in start order.
    #[must_use]
    pub fn seen(&self) -> Vec<Seen> {
        lock(&self.st).seen.clone()
    }

    /// How each cancelled call ended, by key.
    #[must_use]
    pub fn ended(&self) -> Vec<(String, CancelOutcome)> {
        lock(&self.st).ended.clone()
    }

    /// The output-only events emitted.
    #[must_use]
    pub fn events(&self) -> Vec<RatioEvent> {
        lock(&self.st).events.clone()
    }

    /// Records subsequent admitted frame opens, operations received, and delivered events.
    /// Calling this again preserves the observations already recorded.
    pub fn enable_scope_trace(&self) {
        lock(&self.st).scope_trace.get_or_insert_with(Vec::new);
    }

    /// Returns a snapshot of the recorded scopes in observation order.
    /// The snapshot is empty until recording is enabled and an observation is made.
    #[must_use]
    pub fn scope_trace(&self) -> Vec<ScopeObservation> {
        lock(&self.st).scope_trace.clone().unwrap_or_default()
    }

    /// The approvals the user was asked, as the host received them.
    #[must_use]
    pub fn asked(&self) -> Vec<ApprovalRequest> {
        lock(&self.st).asked.clone()
    }

    /// Every program's count received (`model.count_tokens`), with its model.
    #[must_use]
    pub fn counts(&self) -> Vec<(String, Countable)> {
        lock(&self.st).counts.clone()
    }

    /// How many embedding requests the host received.
    #[must_use]
    pub fn embed_calls(&self) -> usize {
        lock(&self.st).embed_calls
    }

    /// How many counts the host was asked for, admission's included.
    #[must_use]
    pub fn count_calls(&self) -> usize {
        lock(&self.st).count_calls
    }

    /// Every engine operation received whole, its rendered prompt arguments included.
    #[must_use]
    pub fn operations(&self) -> Vec<Operation> {
        lock(&self.st).operations.clone()
    }

    /// Every chat request received (`model.chat`, `model.chat_as`), as the host saw it.
    #[must_use]
    pub fn chats(&self) -> Vec<ChatRequest> {
        lock(&self.st).chats.clone()
    }

    /// The text model requests received.
    #[must_use]
    pub fn model_calls(&self) -> Vec<ModelRequest> {
        lock(&self.st).model_calls.clone()
    }

    /// The frames opened, by path, in order.
    #[must_use]
    pub fn opened(&self) -> Vec<String> {
        lock(&self.st).opened.clone()
    }

    /// The frames closed, in order.
    #[must_use]
    pub fn closed(&self) -> Vec<(String, FrameOutcome)> {
        lock(&self.st).closed.clone()
    }

    /// The approvals waiting for an answer, with their tool.
    #[must_use]
    pub fn pending_approvals(&self) -> Vec<(String, Arc<ApprovalGate>)> {
        lock(&self.st).gates.clone()
    }

    /// Tools allowed for the session by an answer, and tools whose denial was remembered.
    #[must_use]
    pub fn remembered(&self) -> (HashSet<String>, HashSet<String>) {
        let st = lock(&self.st);
        (st.session_allowed.clone(), st.denied.clone())
    }

    /// The most calls in flight at once.
    #[must_use]
    pub fn peak_in_flight(&self) -> usize {
        self.peak.load(Ordering::SeqCst)
    }

    /// The tool table's names and classes.
    #[must_use]
    pub fn tool_table(&self) -> Vec<(String, ToolClass)> {
        lock(&self.st)
            .tools
            .iter()
            .map(|(n, t)| (n.clone(), t.class))
            .collect()
    }

    fn matches_secret(&self, path: &str) -> bool {
        lock(&self.st).secret_paths.iter().any(|p| {
            p.strip_prefix('*').map_or_else(
                || path == p || path.rsplit(['/', '\\']).next() == Some(p.as_str()),
                |suffix| path.ends_with(suffix),
            )
        })
    }

    fn polls(&self) -> u32 {
        let mut x = self.jitter.load(Ordering::Relaxed);
        if x == 0 {
            return 0;
        }
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.jitter.store(x, Ordering::Relaxed);
        u32::try_from(x % 6).unwrap_or(0)
    }

    /// The engine's dispatch check of a secret call, from the per-call flag.
    fn refuse_secret(&self, frame: &FrameCtx, call: &ToolInvocation) -> Option<HostError> {
        if !call.secret {
            return None;
        }
        match sink_rule(&call.builtin, &call.tool) {
            SinkRule::Open => None,
            SinkRule::Refuse => Some(HostError::secrecy(format!(
                "the engine refuses a secret to `{}`",
                call.tool
            ))),
            SinkRule::UnlessSecretPath => {
                let p = call
                    .arg("path")
                    .and_then(Value::as_text)
                    .unwrap_or_default();
                (!self.is_secret_path(frame, p)).then(|| {
                    HostError::secrecy(format!("the engine refuses a secret to `{}`", call.tool))
                })
            }
        }
    }

    /// The frame's scope must allow the tool (the engine's `CallScope` check).
    fn refuse_scope(&self, frame: &FrameCtx, tool: &str) -> Option<HostError> {
        let st = lock(&self.st);
        let scope = st
            .frames
            .get(&*frame.path)
            .and_then(|r| r.last())
            .map(|r| &r.scope);
        match scope {
            Some(s) if s.tools.allows(tool) => None,
            Some(_) => Some(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!("`{tool}` is outside the frame's tools"),
            }),
            None => Some(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!("the host has no record of the frame `{}`", frame.path),
            }),
        }
    }
}

/// Resolves when the first of two futures does.
struct Either<A, B>(A, B);

enum Which<T, U> {
    First(T),
    Second(U),
}

impl<A: Future + Unpin, B: Future + Unpin> Future for Either<A, B> {
    type Output = Which<A::Output, B::Output>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        if let Poll::Ready(a) = Pin::new(&mut self.0).poll(cx) {
            return Poll::Ready(Which::First(a));
        }
        if let Poll::Ready(b) = Pin::new(&mut self.1).poll(cx) {
            return Poll::Ready(Which::Second(b));
        }
        Poll::Pending
    }
}

/// Never resolves.
struct Never;

impl Future for Never {
    type Output = ();
    fn poll(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<()> {
        Poll::Pending
    }
}

/// Resolves after a number of polls.
struct Polls(u32);

impl Future for Polls {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 == 0 {
            return Poll::Ready(());
        }
        self.0 -= 1;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// A sleep until `at`, or never.
fn sleep_until(at: Option<Instant>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
    match at {
        Some(at) => Box::pin(crate::host::sleep::Sleep::until(at)),
        None => Box::pin(Never),
    }
}

/// Waits for a barrier of `n` calls of `tool`.
struct BarrierWait {
    host: Arc<ScriptedHost>,
    tool: String,
    n: usize,
    joined: bool,
}

impl Future for BarrierWait {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let joined = self.joined;
        let mut st = lock(&self.host.st);
        let b = st.barriers.entry(self.tool.clone()).or_default();
        if !joined {
            b.arrived += 1;
        }
        if b.arrived >= self.n {
            for w in std::mem::take(&mut b.wakers) {
                w.wake();
            }
            return Poll::Ready(());
        }
        b.wakers.push(cx.waker().clone());
        drop(st);
        self.joined = true;
        Poll::Pending
    }
}

/// Waits for an approval gate.
struct GateWait(Arc<ApprovalGate>);

impl Future for GateWait {
    type Output = GateState;
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<GateState> {
        match self.0.state(cx.waker()) {
            GateState::Pending => Poll::Pending,
            s => Poll::Ready(s),
        }
    }
}

impl ScriptedHost {
    /// The call itself, by its behaviour, without cancellation.
    async fn work(
        self: Arc<Self>,
        tool: String,
        first: String,
        behaviour: Behaviour,
    ) -> Result<Value, HostError> {
        let behaviour = match behaviour {
            Behaviour::PerArg(map) => {
                let list = map
                    .into_iter()
                    .find(|(a, _)| *a == first)
                    .map_or_else(|| vec![Ok(Value::unit())], |(_, l)| l);
                return self.sequence(&format!("{tool}#{first}"), &list);
            }
            b => b,
        };
        match behaviour {
            Behaviour::Reply(v) => Ok(v),
            Behaviour::After(d, v) => {
                crate::host::sleep::Sleep::until(Instant::now() + d).await;
                Ok(v)
            }
            Behaviour::Fail(m) => Err(HostError::ToolFailed {
                message: Labelled::plain(m),
                data: Value::unit(),
            }),
            Behaviour::Never => {
                Never.await;
                Ok(Value::unit())
            }
            Behaviour::Barrier(n, v) => {
                BarrierWait {
                    host: Arc::clone(&self),
                    tool,
                    n,
                    joined: false,
                }
                .await;
                Ok(v)
            }
            Behaviour::Sequence(list) => self.sequence(&tool, &list),
            Behaviour::Approval(v) => Ok(v),
            Behaviour::PerArg(_) => Ok(Value::unit()),
        }
    }

    /// The next answer of a list, counted under `counter`.
    fn sequence(&self, counter: &str, list: &[Result<Value, String>]) -> Result<Value, HostError> {
        let i = {
            let mut st = lock(&self.st);
            let c = st.sequence.entry(counter.to_owned()).or_insert(0);
            let i = *c;
            *c += 1;
            i
        };
        match list.get(i).or(list.last()) {
            Some(Ok(v)) => Ok(v.clone()),
            Some(Err(m)) => Err(HostError::ToolFailed {
                message: Labelled::plain(m.clone()),
                data: Value::unit(),
            }),
            None => Ok(Value::unit()),
        }
    }

    async fn run_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> Result<ToolOutcome, HostError> {
        let key = cx.key.to_string();
        let tool = call.tool.to_string();
        let spec = lock(&self.st).tools.get(&tool).cloned();
        lock(&self.st).seen.push(Seen {
            tool: tool.clone(),
            key: key.clone(),
            deadline: cx.deadline,
            secret: call.secret,
            args: call.args.clone(),
            started: Instant::now(),
            finished: None,
        });
        let index = lock(&self.st).seen.len() - 1;
        // A dispatch whose calls the interpreter routed to Ratio tools (R-HL/S1): their results
        // are appended as given; only the other calls run (a dispatch that runs none needs no
        // scope).
        let answered = call.answered()?;
        if !answered.is_empty() {
            let calls = call.tool_calls()?;
            if calls
                .iter()
                .all(|c| answered.iter().any(|a| a.call_id == c.id))
            {
                return Ok(ToolOutcome::results(&answered));
            }
        }
        // The engine's own checks: the frame's scope, then secrecy from the flag.
        if let Some(e) = self
            .refuse_scope(&frame, &tool)
            .or_else(|| self.refuse_secret(&frame, &call))
        {
            return Err(e);
        }
        let Some(spec) = spec else {
            return Err(HostError::NotFound {
                message: format!("no tool `{tool}`"),
            });
        };
        let n = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(n, Ordering::SeqCst);
        let first = call
            .args
            .first()
            .and_then(|(_, v)| v.as_text())
            .unwrap_or_default()
            .to_owned();
        let handler = lock(&self.st).tool_handler.clone();
        let r = match handler.and_then(|handler| handler(&call)) {
            Some(answer) => answer,
            None => {
                Arc::clone(&self)
                    .dispatch(&key, &tool, &first, spec, &cx)
                    .await
            }
        };
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        if let Some(s) = lock(&self.st).seen.get_mut(index) {
            s.finished = Some(Instant::now());
        }
        Polls(self.polls()).await;
        // The source rules: a read of a secret path is labelled, and so is its failure.
        let extra = self.source_labels(&frame, &call.builtin, &call.args);
        let r = r
            .map(|value| {
                let own = value.labels() | extra;
                ToolOutcome {
                    value: value.with_labels(own),
                }
            })
            .map_err(|e| e.with_labels(extra));
        if let Err(HostError::Cancelled(o)) = &r {
            lock(&self.st).ended.push((key, *o));
        }
        if answered.is_empty() {
            return r;
        }
        // The other calls' scripted results, with the routed ones, in the calls' order (the
        // order a host appends them to the conversation in).
        let order = call.tool_calls().unwrap_or_default();
        r.and_then(|out| {
            let mut all = answered;
            match crate::host::tools_read_results(&out.value) {
                Some(Ok(rs)) => all.extend(rs),
                Some(Err(message)) => return Err(HostError::Invalid { message }),
                None => return Ok(out),
            }
            all.sort_by_key(|r| order.iter().position(|c| c.id == r.call_id));
            Ok(ToolOutcome::results(&all))
        })
    }

    async fn dispatch(
        self: Arc<Self>,
        key: &str,
        tool: &str,
        first: &str,
        spec: ToolSpec,
        cx: &EffectCtx,
    ) -> Result<Value, HostError> {
        // An approval first: withdrawn atomically if the scope is cancelled before the answer.
        if let Behaviour::Approval(_) = &spec.behaviour {
            let gate = Arc::new(ApprovalGate::default());
            lock(&self.st)
                .gates
                .push((key.to_owned(), Arc::clone(&gate)));
            let w = Either(
                Box::pin(GateWait(Arc::clone(&gate))),
                Box::pin(cx.cancel.cancelled()),
            )
            .await;
            let answered = match w {
                Which::First(s) => s,
                Which::Second(()) => {
                    if gate.withdraw() {
                        // Withdrawn: the call never runs, and nothing is remembered.
                        return Err(HostError::Cancelled(CancelOutcome::Withdrawn));
                    }
                    *lock(&gate.state)
                }
            };
            if let GateState::Answered {
                approve,
                for_session,
            } = answered
            {
                let mut st = lock(&self.st);
                if approve && for_session {
                    st.session_allowed.insert(tool.to_owned());
                }
                if !approve {
                    st.denied.insert(tool.to_owned());
                    return Err(HostError::Denied {
                        by: DeniedBy::User,
                        message: format!("the user refused `{tool}`"),
                    });
                }
            }
        }
        if self.rogue.load(Ordering::SeqCst) {
            // Neither the token nor the bound ends the call.
            return Arc::clone(&self)
                .work(tool.to_owned(), first.to_owned(), spec.behaviour)
                .await;
        }
        let stopping = self.stopping.load(Ordering::SeqCst);
        let class = if stopping {
            CancelClass::Drain
        } else {
            spec.class.class
        };
        let work =
            Box::pin(Arc::clone(&self).work(tool.to_owned(), first.to_owned(), spec.behaviour));
        match class {
            CancelClass::Abort => {
                // Stopped at once when cancelled, and bounded by the deadline.
                let ended = Either(
                    work,
                    Box::pin(Either(
                        Box::pin(cx.cancel.cancelled()),
                        sleep_until(cx.deadline),
                    )),
                )
                .await;
                match ended {
                    Which::First(r) => r,
                    Which::Second(Which::First(())) => {
                        if self.stopping.load(Ordering::SeqCst) {
                            return Err(HostError::Cancelled(CancelOutcome::Drained));
                        }
                        Err(HostError::Cancelled(if spec.class.remote {
                            CancelOutcome::Abandoned
                        } else {
                            CancelOutcome::Aborted
                        }))
                    }
                    Which::Second(Which::Second(())) => Err(HostError::Timeout {
                        message: format!("`{tool}` passed its deadline"),
                    }),
                }
            }
            CancelClass::Drain => {
                // Runs to its end, its deadline or its declared bound (then failed there).
                let bound = spec.class.max_running.map(|d| Instant::now() + d);
                let limit = [bound, cx.deadline].into_iter().flatten().min();
                match Either(work, sleep_until(limit)).await {
                    Which::First(r) => {
                        if cx.cancel.is_cancelled() {
                            lock(&self.st)
                                .ended
                                .push((key.to_owned(), CancelOutcome::Drained));
                        }
                        r
                    }
                    Which::Second(()) => Err(HostError::Timeout {
                        message: format!("`{tool}` was failed at its bound"),
                    }),
                }
            }
        }
    }
}

/// How a scripted stream ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StreamEnding {
    /// After its last delta, or at its cancellation, reporting what it used.
    #[default]
    Normally,
    /// It never acknowledges a cancellation (the scheduler's grace ends it).
    IgnoresCancel,
    /// It fails after its last delta, reporting nothing.
    FailsAtEnd,
}

/// A scripted stream: its deltas one by one (after the host's jitter), ending at the last or
/// at the request's cancellation, which it reports with the usage of what it sent.
struct ScriptedStream {
    ending: StreamEnding,
    host: Arc<ScriptedHost>,
    deltas: VecDeque<String>,
    sent: usize,
    bytes: u64,
    input_tokens: u64,
    cancelled_usage: Option<Usage>,
    cancel: crate::machine::CancelToken,
    wait: u32,
    done: bool,
    failed: Option<HostError>,
}

impl crate::host::ModelStream for ScriptedStream {
    fn poll_next(&mut self, cx: &mut Context<'_>) -> Poll<crate::host::StreamItem> {
        use crate::host::{Finish, StreamEnd, StreamItem};
        if self.done {
            return Poll::Pending;
        }
        if let Some(e) = self.failed.take() {
            self.done = true;
            return Poll::Ready(StreamItem::Failed(e, None));
        }
        let output = self.bytes.div_ceil(4);
        if self.cancel.is_cancelled() && self.ending == StreamEnding::IgnoresCancel {
            return Poll::Pending;
        }
        if self.cancel.is_cancelled() {
            self.done = true;
            lock(&self.host.st).streamed.push((self.sent, true));
            let usage = self.cancelled_usage.unwrap_or(Usage {
                input_tokens: self.input_tokens,
                output_tokens: output,
                cost: 0,
            });
            return Poll::Ready(StreamItem::End(StreamEnd {
                usage,
                finish: Finish::Cancelled,
            }));
        }
        if self.wait > 0 {
            self.wait -= 1;
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        self.wait = self.host.polls();
        if let Some(d) = self.deltas.pop_front() {
            self.sent += 1;
            self.bytes += d.len() as u64;
            return Poll::Ready(StreamItem::Delta(Labelled::plain(d)));
        }
        self.done = true;
        lock(&self.host.st).streamed.push((self.sent, false));
        if self.ending == StreamEnding::FailsAtEnd {
            return Poll::Ready(StreamItem::Failed(
                HostError::ModelFailed {
                    message: Labelled::plain("the stream broke".to_owned()),
                },
                None,
            ));
        }
        Poll::Ready(StreamItem::End(StreamEnd {
            usage: Usage {
                input_tokens: self.input_tokens,
                output_tokens: output,
                cost: 0,
            },
            finish: Finish::Done,
        }))
    }
}

impl ScriptedHost {
    /// Commits and returns a scripted operation answer at invocation time, without polling.
    pub(crate) fn operation_answer(
        &self,
        frame: &FrameCtx,
        op: &Operation,
    ) -> Result<Value, HostError> {
        let refuse = op.secret && crate::host::operation_rule(&op.builtin) == SinkRule::Refuse;
        // The script operations are the testing host's alone.
        if crate::host::guard_is_script(&op.builtin) {
            let e = HostError::Invalid {
                message: format!(
                    "`{}` scripts the testing host only (`ratio test`)",
                    op.builtin
                ),
            };
            let mut st = lock(&self.st);
            st.record_scope(&op.builtin, frame);
            st.ops_seen.push((op.builtin.to_string(), op.args.clone()));
            return Err(e);
        }
        let answer = {
            let mut st = lock(&self.st);
            st.record_scope(&op.builtin, frame);
            st.ops_seen.push((op.builtin.to_string(), op.args.clone()));
            st.operations.push(op.clone());
            let queued = st.ops.get_mut(&*op.builtin).and_then(VecDeque::pop_front);
            match queued {
                None if &*op.builtin == "meta.setting" => {
                    let text = |name: &str| {
                        op.args
                            .iter()
                            .find(|(n, _)| &**n == name)
                            .and_then(|(_, v)| v.as_text())
                            .unwrap_or_default()
                            .to_owned()
                    };
                    let set = st.settings.get(&(text("package"), text("key")));
                    Some(Ok(set.cloned().unwrap_or_else(Value::none)))
                }
                // The store answers for the frame the host recorded, never a program's word.
                None if op.builtin.starts_with("commitments.") && !refuse => {
                    return st.commitments.operate(&frame.path, op);
                }
                queued => queued,
            }
        };
        if refuse {
            return Err(HostError::secrecy(format!(
                "the engine refuses a secret to `{}`",
                op.builtin
            )));
        }
        match answer {
            Some(Ok(v)) => Ok(v),
            Some(Err(m)) => Err(HostError::Invalid { message: m }),
            None => {
                let handler = lock(&self.st).operation_handler.clone();
                if let Some(answer) = handler.and_then(|handler| handler(frame, op)) {
                    return answer;
                }
                Err(HostError::unsupported(format!(
                    "no scripted answer for `{}`",
                    op.builtin
                )))
            }
        }
    }

    /// Consumes a scripted approval at invocation time, without polling.
    pub(crate) fn approval_answer(&self, request: ApprovalRequest) -> Result<bool, HostError> {
        let mut state = lock(&self.st);
        state.asked.push(request);
        state
            .approvals
            .pop_front()
            .ok_or_else(|| HostError::Denied {
                by: DeniedBy::Unattended,
                message: "no scripted approval".to_owned(),
            })
    }

    fn scripted_stream(
        self: Arc<Self>,
        frame: &FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
        media: ModelMedia,
    ) -> Box<dyn crate::host::ModelStream> {
        let support = self.check_model_media(media, req.rendered.has_images(), frame, &req.model);
        let valid_media = support.is_ok();
        let mut failed = support.err();
        if failed.is_none()
            && req.secret
            && !self
                .resolve_model(frame, &req.model)
                .is_ok_and(|c| c.location == Location::Local)
        {
            failed = Some(HostError::secrecy(
                "the engine refuses a secret to a hosted model",
            ));
        }
        let input_tokens = media.input_tokens(&req.rendered);
        // A refused image request must leave the stream script untouched.
        let script = if valid_media && (failed.is_none() || media == ModelMedia::Text) {
            let mut st = lock(&self.st);
            st.record_model_call(req, media);
            st.streams.pop_front()
        } else {
            None
        };
        let (deltas, cancelled_usage, ending) = script.unwrap_or_default();
        if failed.is_none() && deltas.is_empty() && cancelled_usage.is_none() {
            failed = Some(HostError::ModelFailed {
                message: Labelled::plain("no scripted stream left".to_owned()),
            });
        }
        let wait = self.polls();
        Box::new(ScriptedStream {
            ending,
            host: self,
            deltas: deltas.into(),
            sent: 0,
            bytes: 0,
            input_tokens,
            cancelled_usage,
            cancel: cx.cancel,
            wait,
            done: false,
            failed,
        })
    }

    fn scripted_generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
        media: ModelMedia,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        if let Err(error) =
            self.check_model_media(media, req.rendered.has_images(), &frame, &req.model)
        {
            return Box::pin(async move { Err(error) });
        }
        self.report_compaction(&req.builtin, &cx);
        // What the backend enforces of a schema (slice D): its card says. A request that requires
        // it on a model that enforces none is refused before it is sent, as the contract says.
        let structured = self
            .resolve_model(&frame, &req.model)
            .map_or(crate::frame::Structured::None, |c| c.card.structured);
        let lax = self.lax_decoding.load(Ordering::SeqCst);
        let constrained = match (lax, structured) {
            (2, _) => Some(crate::host::Mechanism::Grammar),
            (1, _) => None,
            (_, crate::frame::Structured::JsonSchema) if req.schema.is_some() => {
                Some(crate::host::Mechanism::Native)
            }
            (_, crate::frame::Structured::Grammar) if req.schema.is_some() => {
                Some(crate::host::Mechanism::Grammar)
            }
            _ => None,
        };
        let refuse = req.require_schema && lax == 0 && constrained.is_none();
        Box::pin(async move {
            if refuse {
                return Err(HostError::unsupported(
                    "this backend cannot enforce the schema the request requires",
                ));
            }
            if media == ModelMedia::Text {
                lock(&self.st).record_model_call(req.clone(), media);
            }
            if req.secret {
                let local = self
                    .resolve_model(&frame, &req.model)
                    .is_ok_and(|c| c.location == Location::Local);
                if !local {
                    return Err(HostError::secrecy(
                        "the engine refuses a secret to a hosted model",
                    ));
                }
            }
            if media == ModelMedia::Images {
                lock(&self.st).record_model_call(req.clone(), media);
            }
            let signal = self.watched_signal(&req);
            if let Some(stopped) = stopped_for_loop(&req, signal) {
                return Ok(stopped);
            }
            let r = self.take_reply(&req, &cx.key);
            let cancelled = Either(
                Box::pin(Polls(self.polls())),
                Box::pin(cx.cancel.cancelled()),
            )
            .await;
            if let Which::Second(()) = cancelled {
                return Err(HostError::Cancelled(CancelOutcome::Aborted));
            }
            let r = match r {
                Ok(r) => r,
                Err(why) => {
                    self.script_failure(why.clone());
                    return Err(HostError::ModelFailed {
                        message: Labelled::plain(why),
                    });
                }
            };
            let text = r.answer?;
            let output = (text.value.len() as u64).div_ceil(4);
            let usage = r.usage.unwrap_or(Usage {
                input_tokens: if media == ModelMedia::Images {
                    scripted_input_tokens(&req.rendered)
                } else if r.count_input {
                    (req.rendered.len() as u64).div_ceil(4)
                } else {
                    0
                },
                output_tokens: output,
                cost: 0,
            });
            let tokens = match (req.logprobs, r.tokens) {
                (false, _) => None,
                (true, Some(t)) => Some(t),
                (true, None) => lock(&self.st).tokens.pop_front(),
            };
            Ok(ModelResponse {
                text,
                usage,
                tokens,
                finish: r.finish,
                constrained,
                tool_calls: r.tool_calls,
                loop_signal: signal,
            })
        })
    }

    fn scripted_chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ChatRequest,
        media: ModelMedia,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        let has_images = req
            .instructions
            .as_ref()
            .is_some_and(|rendered| rendered.has_images());
        if let Err(error) = self.check_media(media, has_images) {
            return Box::pin(async move { Err(error) });
        }
        if media == ModelMedia::Text {
            lock(&self.st).chats.push(req.clone());
        }
        // A chat is answered as a model call of its instructions (`model.chat_as`'s, rendered by
        // the interpreter; none for `model.chat`).
        let m = ModelRequest {
            builtin: req.builtin,
            model: req.model.unwrap_or_else(|| ModelRef(Arc::from("default"))),
            rendered: req.instructions.unwrap_or_default(),
            max_tokens: req.max_tokens,
            options: req.options,
            schema: req.schema,
            require_schema: req.require_schema,
            attempt: req.attempt,
            temperature: None,
            logprobs: false,
            raw: false,
            secret: req.secret,
            thinking_cap: req.thinking_cap,
            loop_watch: None,
        };
        // A chat's reply is the model's whole reply, tool calls included: answered here, not
        // through the guard's single-request rule.
        self.scripted_generate(frame, cx, m, media)
    }
}

impl Host for ScriptedHost {
    fn supports_images(&self, _: &FrameCtx, model: &ModelRef) -> bool {
        self.images.load(Ordering::SeqCst) && lock(&self.st).cards.contains_key(&*model.0)
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn crate::host::ModelStream> {
        self.scripted_stream(&frame, cx, req, ModelMedia::Text)
    }

    fn stream_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn crate::host::ModelStream> {
        self.scripted_stream(&frame, cx, req, ModelMedia::Images)
    }

    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.scripted_generate(frame, cx, req, ModelMedia::Text)
    }

    fn generate_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.scripted_generate(frame, cx, req, ModelMedia::Images)
    }

    fn embed(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        texts: Vec<Labelled<String>>,
        _: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        lock(&self.st).embed_calls += 1;
        #[allow(clippy::cast_precision_loss, reason = "a scripted embedding")]
        let v = texts.iter().map(|t| vec![t.value.len() as f32]).collect();
        Box::pin(async move { Ok(v) })
    }

    fn count_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        if let Countable::Rendered(rendered) = &what
            && let Err(error) = self.check_media(ModelMedia::Text, rendered.has_images())
        {
            return Box::pin(async move { Err(error) });
        }
        {
            let mut st = lock(&self.st);
            st.count_calls += 1;
            if cx.is_some() {
                st.counts.push((model.0.to_string(), what.clone()));
            }
        }
        let n = match &what {
            Countable::Text(t) => (t.value.len() as u64).div_ceil(4),
            Countable::Rendered(r) => (r.len() as u64).div_ceil(4),
        };
        // One token per four bytes: the engine's fallback rate.
        self.scripted_count(TokenCount {
            tokens: n,
            method: CountMethod::Estimated,
        })
    }

    fn count_image_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        _: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        let Countable::Rendered(rendered) = what else {
            return Box::pin(async {
                Err(HostError::unsupported("expected a rendered image prompt"))
            });
        };
        if let Err(error) =
            self.check_model_media(ModelMedia::Images, rendered.has_images(), &frame, &model)
        {
            return Box::pin(async move { Err(error) });
        }
        lock(&self.st).count_calls += 1;
        self.scripted_count(TokenCount {
            tokens: scripted_input_tokens(&rendered),
            method: CountMethod::Exact,
        })
    }

    fn resolve_model(&self, _: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        lock(&self.st)
            .cards
            .get(&*model.0)
            .cloned()
            .ok_or_else(|| HostError::NotFound {
                message: format!("no model `{}`", model.0),
            })
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        Box::pin(self.run_tool(frame, cx, call))
    }

    fn offers_typed_agent_reports(&self) -> bool {
        !self.no_typed_agent_reports.load(Ordering::SeqCst)
    }

    fn offers_scoped_context(&self) -> bool {
        !self.no_scoped_context.load(Ordering::SeqCst)
    }

    fn offers_context_policy(&self) -> bool {
        !self.no_context_policy.load(Ordering::SeqCst)
    }

    fn offers_ratio_tools(&self) -> bool {
        !self.no_ratio_tools.load(Ordering::SeqCst)
    }

    fn tool_class(&self, _: &FrameCtx, tool: &str) -> ToolClass {
        lock(&self.st)
            .tools
            .get(tool)
            .map_or(ToolClass::UNLISTED, |t| t.class)
    }

    fn is_secret_path(&self, _: &FrameCtx, path: &str) -> bool {
        self.matches_secret(path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        let reads = matches!(builtin, "tools.read_file" | "tools.grep" | "tools.list_dir");
        let path = args
            .iter()
            .find(|(n, _)| &**n == "path")
            .and_then(|(_, v)| v.as_text())
            .unwrap_or_default();
        if reads && self.is_secret_path(frame, path) {
            Labels::source(0)
        } else {
            Labels::NONE
        }
    }

    fn conversation(&self, _: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        Ok(ConvId(u64::from(which == ConvSelector::Main)))
    }

    fn conversation_digest(&self, _: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        let mut d = [0u8; 32];
        d[..8].copy_from_slice(&conv.0.to_le_bytes());
        Ok(Digest(d))
    }

    fn conversation_labels(&self, _: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        Ok(lock(&self.st)
            .conversation_labels
            .get(&conv.0)
            .copied()
            .unwrap_or(Labels::NONE))
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        _: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.scripted_chat(frame, cx, req, ModelMedia::Text)
    }

    fn chat_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        _: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.scripted_chat(frame, cx, req, ModelMedia::Images)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        let mut st = lock(&self.st);
        // The parent from the host's own record, never from the context passed in.
        let Some(record) = st
            .frames
            .get(&*parent.path)
            .and_then(|r| r.last())
            .map(|r| r.scope.clone())
        else {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!("no record of the frame `{}`", parent.path),
            });
        };
        // The kind must fit the path and the origin: a block is `with`, a harness call is not;
        // an entry's frame has its parent's path, every other frame names its parent. The origin
        // is checked against what the host loaded: a harness by package, IR hash and key; a
        // block by the package of its site.
        let block = &*child.harness == "with";
        let parent_ok = match child.kind {
            FrameKind::Entry => child.path == parent.path,
            FrameKind::Harness | FrameKind::Block => child.parent.as_deref() == Some(&*parent.path),
        };
        let name_of = |key: &str| key.rsplit("::").next().unwrap_or("").to_owned();
        let origin_ok = child.origin.fits(child.kind)
            && match &child.origin {
                // The session's frame is the host's; it is never opened.
                FrameOrigin::Session => false,
                // Only an entry this host started, once, at its session's path.
                FrameOrigin::Entry { key, .. } => {
                    st.entries.contains(&child.origin)
                        && *child.harness == name_of(key)
                        && st.frames.get(&*child.path).is_some_and(|r| r.len() == 1)
                }
                // Only a `with` site the host loaded.
                FrameOrigin::Block { site } => st.blocks.contains(site),
                // Only a harness the host loaded, named as its key says.
                FrameOrigin::Harness {
                    package,
                    entry_hash,
                    key,
                } => {
                    st.packages.contains(&(Arc::clone(package), *entry_hash))
                        && st.harnesses.contains(&child.origin)
                        && *child.harness == name_of(key)
                }
            };
        // One live frame per path (the started entry's record on the session's excepted, which
        // `origin_ok` allows once), and a child's path is its parent's and one element: any
        // branch elements, then `<harness>@s<site>#<occurrence>`, a block's site its origin's.
        let fresh_path = child.kind == FrameKind::Entry || !st.frames.contains_key(&*child.path);
        let path_ok = child.kind == FrameKind::Entry
            || child_element(&parent.path, &child.path).is_some_and(|(name, site)| {
                name == &*child.harness
                    && match &child.origin {
                        FrameOrigin::Block { site: s } => s.1 == site,
                        _ => true,
                    }
            });
        if (child.kind == FrameKind::Block) != block
            || !parent_ok
            || !origin_ok
            || !fresh_path
            || !path_ok
        {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!("the frame `{}` does not fit its kind", child.path),
            });
        }
        if let Err(d) = check_within(&record, &child.scope, child.kind) {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!(
                    "the frame `{}` is wider than its parent in `{}`",
                    child.path,
                    d.name()
                ),
            });
        }
        // An entry's frame has its session's path: its record goes on top of the session's,
        // which it never replaces.
        st.frames
            .entry(child.path.to_string())
            .or_default()
            .push(Record {
                scope: (*child.scope).clone(),
                kind: child.kind,
                created: true,
            });
        st.opened.push(child.path.to_string());
        st.record_scope("open_frame", child);
        // An entry's replacement of, or addition to, the main conversation's system prompt,
        // applied before the turn's first model call (only an entry's own frame may carry
        // one). This host has no prompt of its own to append to: it records both as given.
        if let Some(sys) = &child.main_system
            && matches!(child.origin, FrameOrigin::Entry { .. })
        {
            st.main_systems.push(sys.clone());
        }
        Ok(())
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        let mut st = lock(&self.st);
        // Only a record this host created by `open_frame` is closed; the session's stays.
        let empty = match st.frames.get_mut(&*frame.path) {
            Some(r) if r.last().is_some_and(|x| x.created) => {
                r.pop();
                r.is_empty()
            }
            _ => false,
        };
        if empty {
            st.frames.remove(&*frame.path);
        }
        st.closed.push((frame.path.to_string(), outcome));
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        self.report_compaction(&op.builtin, &cx);
        Box::pin(std::future::ready(self.operation_answer(&frame, &op)))
    }

    fn approve(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        Box::pin(std::future::ready(self.approval_answer(req)))
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall_clock(&self) -> crate::host::WallClock {
        crate::host::WallClock {
            utc_micros: self.wall.fetch_add(1_000, Ordering::SeqCst),
            offset_minutes: 0,
        }
    }

    fn seed(&self) -> [u8; 32] {
        self.seed
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        if self.frozen.load(Ordering::SeqCst) {
            return Box::pin(Never);
        }
        if self.instant.load(Ordering::SeqCst) {
            return Box::pin(std::future::ready(()));
        }
        Box::pin(crate::host::sleep::Sleep::until(at))
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        // The engine's own check: a secret at a sink (`session.emit`) is refused.
        if event.secret && crate::host::operation_rule(&event.builtin) == SinkRule::Refuse {
            return Err(HostError::secrecy(format!(
                "the engine refuses a secret to `{}`",
                event.builtin
            )));
        }
        let mut st = lock(&self.st);
        st.record_scope(&event.builtin, frame);
        st.events.push(event);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::ScriptedHost;
    use crate::frame::{Scope, stack::FrameStack};
    use crate::host::{EffectKey, Host, RatioEvent};
    use std::sync::Arc;

    #[test]
    fn scope_trace_records_only_after_opt_in() {
        let host = ScriptedHost::new("turn", Scope::session());
        let frames = FrameStack::new(&host.session(), 32);
        let frame = &frames.top().ctx;
        let event = RatioEvent {
            builtin: Arc::from("session.emit"),
            key: EffectKey {
                frame: Arc::clone(&frame.path),
                branch: Arc::from(""),
                site: ([0; 32], 1),
                occurrence: 0,
            },
            args: Vec::new(),
            secret: false,
        };

        host.emit(frame, event.clone()).unwrap();
        assert_eq!(host.events().len(), 1);
        assert!(host.scope_trace().is_empty());

        host.enable_scope_trace();
        assert!(host.scope_trace().is_empty());
        host.emit(frame, event).unwrap();
        let trace = host.scope_trace();
        assert_eq!(trace.len(), 1);
        assert_eq!(trace[0].action, "session.emit");
        assert_eq!(trace[0].path, "turn");
        assert_eq!(trace[0].scope.budget.steps, Some(32));

        host.enable_scope_trace();
        assert_eq!(host.scope_trace().len(), 1);
    }
}
