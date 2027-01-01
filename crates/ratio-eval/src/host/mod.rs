//! The `Host` boundary (chapter 10, "The `Host` trait"; stage 11a).
//!
//! Everything a program does outside the interpreter goes through a [`Host`]: model and tool
//! calls, approvals, the engine's conversations, agents, memory and session, frames, the
//! clock and timers, and the output-only events (`log.*`, `session.emit`, …). The trait takes
//! `&self` or `Arc<Self>`: concurrent branches hold the host at once and their effects run
//! concurrently, so an implementation uses interior mutability and serialises per resource
//! (per conversation) itself.
//!
//! **Executors.** The evaluation, and so every host future and `timer`, may be polled from any
//! executor, not only the host's own (a test drives it with [`crate::block_on`]). A host built
//! on tokio must therefore not rely on a tokio context when its futures are polled: it spawns
//! its own work on its runtime and hands back a `Send` future that waits for the result (and
//! a timer that does not need a tokio context to fire). [`Sleep`] is a timer on the standard
//! library alone.
//!
//! **Frames and their origin.** Every frame carries its [`FrameOrigin`](crate::frame::FrameOrigin),
//! filled from the program's IR: a harness entry (the entry the host started); a `with` block
//! at a site (its package's IR hash and node); or a harness, by package, the package's IR hash
//! and the harness's key. A host checks it against its own knowledge (what it loaded and what
//! it started), so every frame kind is verified against what was loaded and started.
//!
//! **Async without a runtime.** The asynchronous methods take `self: Arc<Self>` and return a
//! [`HostFuture`], a boxed `Send + 'static` future. The trait is therefore object-safe (an
//! engine holds an `Arc<dyn Host>`, and the wrappers [`Guard`] and [`crate::tape::TapeHost`]
//! hold one too), the returned future borrows nothing (the scheduler keeps many in flight
//! next to the machines that wait for them, and a host may spawn them on its own runtime),
//! and no async runtime or `async_trait` crate is needed: the evaluation polls them with the
//! waker of whatever executor polls it.
//!
//! **Labels.** Every value crossing the boundary carries its secrecy labels: [`Value`]s carry
//! their own, text is [`Labelled`]. The interpreter wraps every host in a [`Guard`] that no host
//! can opt out of: it refuses a labelled value at every secrecy sink of chapter 03 before the
//! host sees it, and sets the per-call secrecy flag ([`ToolInvocation::secret`],
//! [`Operation::secret`], [`ModelRequest::secret`]) from the labels, so the engine can enforce
//! the sinks a second time at dispatch. A host must enforce them from the flag on its own:
//! the contract suite ([`crate::host_tests`], feature `host-tests`) drives it without the
//! guard.
//!
//! **Effects, cancellation and deadlines.** Every asynchronous call receives its
//! [`EffectCtx`]: the effect's key, a cancellation token and its deadline. The host bounds the
//! call by the deadline. When the token fires it ends the call by its tool's class
//! ([`Host::tool_class`]) and reports how it ended ([`HostError::Cancelled`] with a
//! [`CancelOutcome`]): an `abort` call is stopped and acknowledged (`aborted`, or `abandoned`
//! once it reached a remote server); a `drain` call runs to its end within its declared bound
//! (at most [`MAX_DRAIN`]) and reports `drained`; a call still waiting for an approval or a
//! hook is `withdrawn`, atomically with the user's answer, and never runs.

pub(crate) mod bridge;
mod guard;
mod interface;
mod models;
mod tools;
mod watch;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use crate::ratio_tools::RatioTool;
pub(crate) use guard::Refused;
pub(crate) use guard::unoffered;
pub use guard::{Guard, SinkRule, operation_rule, sink_rule};
pub(crate) use guard::{in_branch as guard_in_branch, is_script as guard_is_script};
pub use interface::Host;
pub use models::{
    ChatRequest, CountMethod, Countable, Finish, MAX_STREAM_BYTES, MAX_STREAM_DELTAS, Mechanism,
    ModelCard, ModelRef, ModelRequest, ModelResponse, ModelStream, StreamEnd, StreamItem,
    TokenCount, TokenLogprob, Usage,
};
pub(crate) use tools::read_results as tools_read_results;
pub use tools::{
    CallOutcome, MAX_ACTIVE_TOOL_EFFECTS_PER_SESSION, MAX_TOOL_COMPLETION_PAGE, MAX_TOOL_CALLS,
    ToolAdmissionFailure, ToolCall,
    ToolCompletion, ToolDeliveryReceipt, ToolResult, ToolRun, ToolStartReceipt, ToolStartRequest,
    ToolTake, ToolTicket, answered_in, tool_calls_in,
};
pub use watch::{LoopAction, LoopDetector, LoopSignal, LoopWatch, Resample};

use crate::frame::FrameCtx;
pub use crate::frame::Structured;
use crate::labels::Labels;
use crate::machine::CancelToken;
use crate::value::Value;

/// The version of the `Host` trait and every type that crosses it (chapter 10, "Versions").
/// A host asserts the version it was written for at compile time:
///
/// ```
/// const _: () = assert!(ratio_eval::host::HOST_API_VERSION == 15);
/// ```
///
/// Version 2 (stage 11b) adds [`Host::wall_clock`] and [`WallClock`], and to what an evaluation
/// gives its host, `Suspend::Control`, `Finished::notices` and the session store
/// (`Evaluation::with_store`, whose journal the host must take: see
/// [`crate::control::SessionStore::take_journal`]).
///
/// Version 3 (stage 12) sends a model request **rendered** ([`ModelRequest::rendered`], the
/// framed messages of chapter 05, in place of the prompt value), with its structured-generation
/// schema, attempt, default temperature and the `logprobs` and `raw` switches; adds
/// [`ModelResponse::tokens`] and [`ModelResponse::finish`], streaming ([`Host::stream`],
/// [`ModelStream`], [`StreamItem`], [`StreamEnd`]), [`Countable::Rendered`] (in place of
/// `Countable::Prompt`), and the entry frame's main-conversation system prompt
/// ([`FrameCtx::main_system`](crate::frame::FrameCtx::main_system), a
/// [`MainSystem`](crate::frame::MainSystem): `Replace` makes its text the whole system prompt,
/// `Append` adds it as a trusted section after the host's own assembled prompt) and the
/// configuration setting it is read from ([`Settings::system_append`](crate::frame::Settings)).
///
/// Version 4 (slice D) adds the card's decoding capabilities
/// ([`Card::structured`](crate::frame::Card), [`Card::logprobs`](crate::frame::Card),
/// [`Structured`]), [`ModelRequest::require_schema`], [`ModelResponse::constrained`]
/// ([`Mechanism`]), and a typed [`Host::count_tokens`] (the model, the effect context of a
/// program's count, `None` for admission's own, and a [`TokenCount`] with its [`CountMethod`]).
/// **No host renders a `Prompt` value:** every prompt crossing the trait is a
/// [`Rendered`](crate::prompt::Rendered) the interpreter made, so the framing rules (rule 6 for
/// an included prompt's `context`) stay in the interpreter: [`ChatRequest::instructions`] (with
/// the structured request's [`ChatRequest::schema`], [`ChatRequest::require_schema`] and
/// [`ChatRequest::attempt`], for `model.chat_as`), and [`Operation::rendered`] (`context.new`'s
/// `system`, `context.append_user`'s `content`, `context.fits`'s `extra`). The guard refuses a
/// `Prompt` value anywhere else in a request (`Invalid`).
///
/// Version 5 (R-HOST5) carries a model's tool calls: [`ModelResponse::tool_calls`] (each a
/// [`ToolCall`]: id, name and labelled JSON arguments, in the model's order) and
/// [`Finish::ToolCalls`], delivered to the program as `model.chat`'s `ModelReply.tool_calls`;
/// the tools a `model.chat` offers ([`ChatRequest::tools`]); and typed results a host answers
/// `tools.dispatch`, `tools.dispatch_all` and `tools.refuse` with ([`ToolResult`], each with a
/// [`CallOutcome`]: `ok`, `failed`, `denied { by }`, `blocked { hook }` or `refused { reason }`;
/// [`ToolOutcome::result`], [`ToolOutcome::results`], [`ToolResult::into_value`]), which the
/// interpreter pairs with their calls by id. A reply to a request that offers no tools (every
/// request but `model.chat`'s) with tool calls is refused (`ModelFailed`).
///
/// Version 6 (R-TC) carries the hard thinking cap: [`ModelRequest::thinking_cap`] and
/// [`ChatRequest::thinking_cap`] (the resolved `thinking.budget_tokens`), and
/// [`Card::thinking_cap`](crate::frame::Card::thinking_cap) (the backend can enforce one).
/// The cap is never part of a request's tape digest (a cap on the call's `opts` is digested
/// with them already, a frame's `thinking` never was), so every tape recorded before version 6
/// keeps its digests and replays.
///
/// Version 7 (R-HL/S1) carries Ratio tools, harnesses declared with `tool` that a model calls
/// as tools: [`ChatRequest::ratio_tools`] (each a [`RatioTool`]: name, description and
/// parameter schema), which the host sends beside the engine's tool specs;
/// [`Host::offers_ratio_tools`], without which a program that declares a tool is refused at
/// load; and the `answered` argument of a `tools.dispatch` or `tools.dispatch_all` whose calls
/// include routed ones ([`ToolInvocation::answered`]): the host runs only the other calls and
/// answers with every result, the answered ones exactly as given, in any order. A request
/// with no Ratio tool and a dispatch with no `answered` are digested as before, so every
/// earlier tape replays.
///
/// Version 8 (R-HL/S8) adds the `commitments` operations ([`OpFamily::Commitments`]) and a
/// frame's commitment authority ([`Scope::commitments`](crate::frame::Scope), the keys it may
/// read and write, which [`check_within`](crate::frame::check_within) checks). Each request
/// carries the keys the interpreter derived (`key` for `propose`, `derived_keys` for `read`,
/// `none` meaning every key; `writable` for `cas` and `supersede`), the kind or status as
/// text (`kind_name`, `status_name`) and a write's `taint`; the host's store keeps the rules of
/// chapter 06 (append-only, one owner per decision key, compare and set on the key's epoch),
/// takes the author from its own record of the frame, and answers entries as records of text
/// ([`crate::commitments::store`] is the reference). No earlier request changes, so every
/// earlier tape replays.
///
/// Version 9 adds opt-in typed agent reports ([`Host::offers_typed_agent_reports`]), ordered
/// image attachments in [`Part`](crate::prompt::Part), and dedicated refinement operations
/// and read-only evidence hooks ([`Host::operate_refinement`], [`Host::refinement_snapshot`],
/// and [`Host::verify_refinement_commit`]). An image-aware host advertises
/// [`Host::supports_images`] for the selected model and accepts attachments through
/// [`Host::generate_images`], [`Host::stream_images`], [`Host::chat_images`] and
/// [`Host::count_image_tokens`]. The tape format is unchanged.
///
/// Version 10 adds [`EffectCtx::compactor`], where a host reports the model calls its compactor
/// made while it answered a call ([`CompactorMeter`]); Ratio counts them against the run's
/// budget. `context.safe_point` is admitted for one model call, so it is refused when none is
/// left. The tape format is unchanged: the calls are part of the recorded completion.
///
/// Version 11 adds an entry's section policy: the `policy` argument of `context.append_turn` and
/// `context.append_task` ([`ContextPolicy`](crate::context_policy::ContextPolicy), with a
/// reference assembler), sent only to a host that answers [`Host::offers_context_policy`], and
/// the configuration setting it is read from ([`Settings::sections`](crate::frame::Settings)).
/// An append without a policy is the request it was, so every earlier tape replays.
///
/// Version 12 adds the hidden-reasoning loop watch of `model.generate_watched`: the stream hook
/// [`LoopDetector`], which a host feeds a call's reasoning deltas, the watch a request carries
/// ([`ModelRequest::loop_watch`]), the signal a reply carries ([`ModelResponse::loop_signal`]) and
/// the card's [`Card::reasoning_stream`](crate::frame::Card::reasoning_stream). The reasoning
/// text does not cross the boundary. A request without a watch is the request it was.
///
/// Version 13 adds the task scopes and culling of `context.scope_open`, `context.scope_close`,
/// `context.recall`, `context.cull_candidates` and `context.cull`, asked only of a host that
/// answers [`Host::offers_scoped_context`], and lets a tape store the image
/// `tools.browser_screenshot` answers with ([`Value::host_image`]). Version 14 adds the
/// default-false [`Host::offers_async_tools`] capability and typed asynchronous tool-run
/// operations. Version 15 adds typed spawn context in `agents.spawn_as`'s `SpawnOpts.context`:
/// `SpawnContext::Fresh` explicitly starts with no selected parent messages, while
/// `SpawnContext::Excerpt { transcript }` carries the exact typed, labelled `Transcript` value
/// selected by the caller. An omitted field retains the host's legacy eligible-prefix behavior.
/// The host binds an excerpt to the current frame's own parent conversation and validates the
/// exact ordered authorized subset, labels, and coherent tool pairs before provider effects; it
/// never trusts caller-supplied ownership claims. The tape binds the complete typed request and
/// label shape in a digest only; transcript text is not stored in the tape or diagnostics.
pub const HOST_API_VERSION: u32 = 15;

/// The longest a `drain`-class tool may declare it runs once started (chapter 10, host
/// contract): the drain fence waits for no call longer than this.
pub const MAX_DRAIN: Duration = Duration::from_secs(3600);

/// What an asynchronous host method returns: a boxed future that borrows nothing.
pub type HostFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

/// A value with its secrecy labels.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Labelled<T> {
    pub value: T,
    pub labels: Labels,
}

impl<T> Labelled<T> {
    /// An unlabelled value.
    pub fn plain(value: T) -> Labelled<T> {
        Labelled {
            value,
            labels: Labels::NONE,
        }
    }

    pub fn new(value: T, labels: Labels) -> Labelled<T> {
        Labelled { value, labels }
    }

    /// Whether the value is secret.
    pub fn is_labelled(&self) -> bool {
        !self.labels.is_empty()
    }
}

/// An effect's key (chapter 01, "The effect tape"): the frame path, the branch path within
/// the frame, the site id (the package's IR hash and the node index) and the occurrence of
/// the site in that frame and branch path. It depends only on the program and its data.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EffectKey {
    pub frame: Arc<str>,
    pub branch: Arc<str>,
    pub site: ([u8; 32], u32),
    pub occurrence: u32,
}

impl fmt::Display for EffectKey {
    /// `turn/critic@s41#0/c12#0.b2/e30#1` (the site's node, then its occurrence).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.frame)?;
        if !self.branch.is_empty() {
            write!(f, "/{}", self.branch)?;
        }
        write!(f, "/e{}#{}", self.site.1, self.occurrence)
    }
}

/// What every asynchronous host call receives with its request.
#[derive(Clone, Debug)]
pub struct EffectCtx {
    pub key: EffectKey,
    /// Fires when the effect's scope is cancelled: the host ends the call by its class and
    /// reports the outcome ([`HostError::Cancelled`]). [`CancelToken::cancelled`] is a future
    /// that resolves when it fires.
    pub cancel: CancelToken,
    /// The earliest enclosing `with timeout` deadline and the end of the frame's `wall`
    /// budget: the host bounds the call by it (a request timeout; `run_command`'s effective
    /// timeout). `None`: unbounded by the program.
    pub deadline: Option<Instant>,
    /// Where the host reports the model calls its compactor made while it answered this call
    /// (`HOST_API_VERSION` 10): see [`CompactorMeter`].
    pub compactor: CompactorMeter,
}

/// The model calls a compactor made while a host call was answered (`HOST_API_VERSION` 10).
///
/// A host that compacts, for `context.compact`, `context.safe_point` or implicitly before a
/// model call, records each of the compactor's model calls here before the call's future
/// resolves, also when the call then fails. Ratio counts them against the run's budget with
/// the call. A call recorded after the future resolved is not counted. Streams have no
/// conversation to compact, and their meter is not read.
#[derive(Clone, Debug, Default)]
pub struct CompactorMeter(Arc<std::sync::Mutex<crate::frame::Amounts>>);

impl CompactorMeter {
    /// Records one model call the compactor made, with what it used.
    pub fn record(&self, usage: Usage) {
        let mut total = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        total.tokens = total
            .tokens
            .saturating_add(usage.input_tokens)
            .saturating_add(usage.output_tokens);
        total.cost = total.cost.saturating_add(usage.cost);
        total.model_calls = total.model_calls.saturating_add(1);
    }

    /// Everything recorded so far.
    pub(crate) fn used(&self) -> crate::frame::Amounts {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// A tool's cancellation class (chapter 06, `tools`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CancelClass {
    /// Stopped at once and acknowledged.
    Abort,
    /// Runs to its end (or its deadline, or its declared bound); its result is discarded.
    Drain,
}

/// A tool's class, as the host's table gives it: an unlisted tool is `drain`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ToolClass {
    pub class: CancelClass,
    /// For a `drain` tool, the longest it runs once started (at most [`MAX_DRAIN`]); the host
    /// fails the call there. `None` for `abort` tools.
    pub max_running: Option<Duration>,
    /// Whether the call reaches a remote server (`web_*`, MCP): cancelled, it is `abandoned`.
    pub remote: bool,
}

impl ToolClass {
    /// The class of an unlisted tool: `drain`, bounded at [`MAX_DRAIN`].
    pub const UNLISTED: ToolClass = ToolClass {
        class: CancelClass::Drain,
        max_running: Some(MAX_DRAIN),
        remote: false,
    };

    /// An `abort` tool.
    #[must_use]
    pub const fn abort(remote: bool) -> ToolClass {
        ToolClass {
            class: CancelClass::Abort,
            max_running: None,
            remote,
        }
    }

    /// A `drain` tool bounded at `max` (clamped to [`MAX_DRAIN`]).
    #[must_use]
    pub fn drain(max: Duration) -> ToolClass {
        ToolClass {
            class: CancelClass::Drain,
            max_running: Some(max.min(MAX_DRAIN)),
            remote: false,
        }
    }

    /// Whether the class meets the host contract: a `drain` tool declares a bound of at most
    /// [`MAX_DRAIN`].
    #[must_use]
    pub fn is_bounded(&self) -> bool {
        match self.class {
            CancelClass::Abort => true,
            CancelClass::Drain => self.max_running.is_some_and(|d| d <= MAX_DRAIN),
        }
    }
}

/// How a cancelled call ended (chapter 03, "Cancellation"): never returned to the program,
/// recorded on the turn sequence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CancelOutcome {
    /// An `abort` call, stopped and acknowledged.
    Aborted,
    /// An `abort` call that had reached a remote server, which may still act on it.
    Abandoned,
    /// A `drain` call that ran to its end; its result is discarded.
    Drained,
    /// A call still waiting for an approval or a hook: it never ran.
    Withdrawn,
}

impl CancelOutcome {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            CancelOutcome::Aborted => "aborted",
            CancelOutcome::Abandoned => "abandoned",
            CancelOutcome::Drained => "drained",
            CancelOutcome::Withdrawn => "withdrawn",
        }
    }

    #[must_use]
    pub fn named(name: &str) -> Option<CancelOutcome> {
        [
            CancelOutcome::Aborted,
            CancelOutcome::Abandoned,
            CancelOutcome::Drained,
            CancelOutcome::Withdrawn,
        ]
        .into_iter()
        .find(|o| o.name() == name)
    }
}

/// What refused a call (`Denied { by }`, chapter 03).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DeniedBy {
    Rule,
    Mode,
    Floor,
    User,
    Hook,
    Profile,
    Attenuation,
    Unattended,
    Secrecy,
    Sees,
}

impl DeniedBy {
    /// The variant named `name` (`rule`, `mode`, …).
    #[must_use]
    pub fn named(name: &str) -> Option<DeniedBy> {
        [
            DeniedBy::Rule,
            DeniedBy::Mode,
            DeniedBy::Floor,
            DeniedBy::User,
            DeniedBy::Hook,
            DeniedBy::Profile,
            DeniedBy::Attenuation,
            DeniedBy::Unattended,
            DeniedBy::Secrecy,
            DeniedBy::Sees,
        ]
        .into_iter()
        .find(|d| d.name() == name)
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            DeniedBy::Rule => "rule",
            DeniedBy::Mode => "mode",
            DeniedBy::Floor => "floor",
            DeniedBy::User => "user",
            DeniedBy::Hook => "hook",
            DeniedBy::Profile => "profile",
            DeniedBy::Attenuation => "attenuation",
            DeniedBy::Unattended => "unattended",
            DeniedBy::Secrecy => "secrecy",
            DeniedBy::Sees => "sees",
        }
    }
}

/// Why a host call did not give a result.
#[derive(Clone, Debug)]
pub enum HostError {
    /// The call was refused (`Denied { by }`).
    Denied {
        by: DeniedBy,
        message: String,
    },
    /// A tool ran and reported failure (`ToolFailed`); `data` is the kind's details.
    ToolFailed {
        message: Labelled<String>,
        data: Value,
    },
    /// An endpoint error, an empty reply or a refusal (`ModelFailed`).
    ModelFailed {
        message: Labelled<String>,
    },
    /// The call's deadline, or its declared bound, elapsed (`Timeout`).
    Timeout {
        message: String,
    },
    NotFound {
        message: String,
    },
    Unsupported {
        message: String,
    },
    Invalid {
        message: String,
    },
    RateLimited {
        message: String,
    },
    /// The call's token fired, and this is how the host ended it.
    Cancelled(CancelOutcome),
}

impl HostError {
    /// The error with these labels added (never removed) to its message and data, as a
    /// value's source rules add them.
    #[must_use]
    pub(crate) fn with_labels(self, extra: Labels) -> HostError {
        match self {
            HostError::ToolFailed { mut message, data } => {
                message.labels |= extra;
                let own = data.labels() | extra;
                HostError::ToolFailed {
                    message,
                    data: data.with_labels(own),
                }
            }
            HostError::ModelFailed { mut message } => {
                message.labels |= extra;
                HostError::ModelFailed { message }
            }
            e => e,
        }
    }

    /// `Unsupported` with a message.
    pub fn unsupported(message: impl Into<String>) -> HostError {
        HostError::Unsupported {
            message: message.into(),
        }
    }

    /// `Denied { by: secrecy }`.
    pub fn secrecy(message: impl Into<String>) -> HostError {
        HostError::Denied {
            by: DeniedBy::Secrecy,
            message: message.into(),
        }
    }
}

/// A tool call: the tool's name (`read_file`, `mcp__server__tool`), the built-in that made it,
/// the arguments by parameter name with their labels, and the per-call secrecy flag.
#[derive(Clone, Debug)]
pub struct ToolInvocation {
    pub tool: Arc<str>,
    pub builtin: Arc<str>,
    pub args: Vec<(Arc<str>, Value)>,
    /// Whether any argument is labelled. The engine enforces its sinks from it.
    pub secret: bool,
    /// Whether the call is made from a `defer` block (exempt from cancellation and from the
    /// drain fence, chapter 03).
    pub in_defer: bool,
}

impl ToolInvocation {
    /// The argument named `name`.
    #[must_use]
    pub fn arg(&self, name: &str) -> Option<&Value> {
        self.args.iter().find(|(n, _)| &**n == name).map(|(_, v)| v)
    }
}

/// A tool's result: the value the built-in returns (built with [`Value`]'s constructors,
/// labelled by the host's source rules).
#[derive(Clone, Debug)]
pub struct ToolOutcome {
    pub value: Value,
}

/// An engine-owned conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConvId(pub u64);

/// Which conversation [`Host::conversation`] names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConvSelector {
    /// The frame's current conversation.
    Current,
    /// The agent's main conversation.
    Main,
}

/// A 32-byte digest (BLAKE3 unless said otherwise).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest(pub [u8; 32]);

impl Digest {
    /// Lower-case hex.
    #[must_use]
    pub fn hex(&self) -> String {
        crate::tape::hex(&self.0)
    }
}

/// Which family of engine operations an [`Operation`] belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OpFamily {
    Agents,
    Memory,
    /// `commitments.*` (`HOST_API_VERSION` 8, R-HL/S8).
    Commitments,
    Session,
    Context,
    Eval,
    Time,
    Meta,
    Other,
}

impl OpFamily {
    /// The family of a built-in, by its module.
    #[must_use]
    pub fn of(builtin: &str) -> OpFamily {
        match builtin.split('.').next().unwrap_or("") {
            "agents" => OpFamily::Agents,
            "memory" => OpFamily::Memory,
            "commitments" => OpFamily::Commitments,
            "session" => OpFamily::Session,
            "context" => OpFamily::Context,
            "eval" => OpFamily::Eval,
            "time" => OpFamily::Time,
            "meta" => OpFamily::Meta,
            _ => OpFamily::Other,
        }
    }
}

/// An engine operation not yet given a typed request of its own (agents, memory, session,
/// context, eval, time): the built-in, its arguments by parameter name, its prompt-valued
/// arguments rendered, and the secrecy flag. The stages that implement these built-ins type
/// them (each such change bumps [`HOST_API_VERSION`]).
#[derive(Clone, Debug)]
pub struct Operation {
    pub family: OpFamily,
    pub builtin: Arc<str>,
    /// The arguments that are not prompts, by parameter name.
    pub args: Vec<(Arc<str>, Value)>,
    /// The prompt-valued arguments (`context.new`'s `system`, `context.append_user`'s
    /// `content`, `context.fits`'s `extra`), by parameter name, rendered by the interpreter
    /// (chapter 05): never in [`Operation::args`]. The host uses each part in the channel its
    /// trust says and renders nothing itself.
    pub rendered: Vec<(Arc<str>, Arc<crate::prompt::Rendered>)>,
    pub secret: bool,
}

impl Operation {
    /// The rendered prompt argument named `name`.
    #[must_use]
    pub fn prompt(&self, name: &str) -> Option<&Arc<crate::prompt::Rendered>> {
        self.rendered
            .iter()
            .find(|(n, _)| &**n == name)
            .map(|(_, r)| r)
    }
}

/// What an approval is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApprovalKind {
    /// `declassify(x, because)`: always asks; refused unattended.
    Declassify,
    /// `session.request_approval(summary, detail)`.
    Request,
}

/// An approval the user answers.
#[derive(Clone, Debug)]
pub struct ApprovalRequest {
    pub kind: ApprovalKind,
    pub summary: Labelled<String>,
    pub detail: Option<Value>,
}

/// An output-only event (`log.*`, `trace.*`, `session.emit`, `session.stream`,
/// `session.notify`): no result, never on the tape, suppressed in replay.
#[derive(Clone, Debug)]
pub struct RatioEvent {
    pub builtin: Arc<str>,
    pub key: EffectKey,
    pub args: Vec<(Arc<str>, Value)>,
    /// Whether any argument is labelled: the host redacts it (`[secret: <digest>]`).
    pub secret: bool,
}

/// How a frame closed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FrameOutcome {
    Returned,
    Raised,
    Cancelled,
}

/// A reading of the wall clock ([`Host::wall_clock`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WallClock {
    /// Microseconds since 1970-01-01T00:00:00Z.
    pub utc_micros: i64,
    /// The local zone's offset from UTC, in minutes (`time.today()`'s `local`).
    pub offset_minutes: i32,
}

impl WallClock {
    /// The system clock, with the local zone taken as UTC (the standard library knows no
    /// zones; a host that does passes its own offset).
    #[must_use]
    pub fn system() -> WallClock {
        let micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_micros()).unwrap_or(i64::MAX));
        WallClock {
            utc_micros: micros,
            offset_minutes: 0,
        }
    }
}

/// A host that answers every effect with `Unsupported`: what [`crate::evaluate`] runs a pure
/// entry with.
#[derive(Debug, Default)]
pub struct NoHost;

fn unsupported<T: Send + 'static>(what: &str) -> HostFuture<Result<T, HostError>> {
    let e = HostError::unsupported(format!("`{what}` makes effects, which need a host"));
    Box::pin(async move { Err(e) })
}

impl Host for NoHost {
    fn generate(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        unsupported(&req.builtin)
    }

    fn embed(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: Vec<Labelled<String>>,
        _: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        unsupported("model.embed")
    }

    fn count_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        _: Option<EffectCtx>,
        _: ModelRef,
        _: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        Box::pin(async {
            Ok(TokenCount {
                tokens: 0,
                method: CountMethod::Estimated,
            })
        })
    }

    fn resolve_model(&self, _: &FrameCtx, m: &ModelRef) -> Result<ModelCard, HostError> {
        Err(HostError::NotFound {
            message: format!("no model `{}` without a host", m.0),
        })
    }

    fn call_tool(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        unsupported(&call.builtin)
    }

    fn tool_class(&self, _: &FrameCtx, _: &str) -> ToolClass {
        ToolClass::UNLISTED
    }

    fn is_secret_path(&self, _: &FrameCtx, _: &str) -> bool {
        false
    }

    fn source_labels(&self, _: &FrameCtx, _: &str, _: &[(Arc<str>, Value)]) -> Labels {
        Labels::NONE
    }

    fn conversation_labels(&self, _: &FrameCtx, _: ConvId) -> Result<Labels, HostError> {
        Err(HostError::unsupported("conversations need a host"))
    }

    fn conversation(&self, _: &FrameCtx, _: ConvSelector) -> Result<ConvId, HostError> {
        Err(HostError::unsupported("conversations need a host"))
    }

    fn conversation_digest(&self, _: &FrameCtx, _: ConvId) -> Result<Digest, HostError> {
        Err(HostError::unsupported("conversations need a host"))
    }

    fn chat(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        unsupported(&req.builtin)
    }

    fn open_frame(&self, _: &FrameCtx, _: &FrameCtx) -> Result<(), HostError> {
        Ok(())
    }

    fn close_frame(&self, _: &FrameCtx, _: FrameOutcome) {}

    fn operate(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        unsupported(&op.builtin)
    }

    fn approve(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        unsupported(match req.kind {
            ApprovalKind::Declassify => "declassify",
            ApprovalKind::Request => "session.request_approval",
        })
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn seed(&self) -> [u8; 32] {
        [0; 32]
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        Box::pin(crate::host::sleep::Sleep::until(at))
    }

    fn emit(&self, _: &FrameCtx, _: RatioEvent) -> Result<(), HostError> {
        Ok(())
    }
}

pub mod sleep;

pub use sleep::Sleep;
