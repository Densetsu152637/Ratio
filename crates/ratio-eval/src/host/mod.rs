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
mod tools;

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub use crate::ratio_tools::RatioTool;
pub(crate) use guard::Refused;
pub use guard::{Guard, SinkRule, operation_rule, sink_rule};
pub(crate) use guard::{in_branch as guard_in_branch, is_script as guard_is_script};
pub(crate) use tools::read_results as tools_read_results;
pub use tools::{CallOutcome, MAX_TOOL_CALLS, ToolCall, ToolResult, answered_in, tool_calls_in};

use crate::commitments::refinement::Snapshot;
pub use crate::frame::Structured;
use crate::frame::{Card, FrameCtx, Location};
use crate::labels::Labels;
use crate::machine::CancelToken;
use crate::value::Value;

/// The version of the `Host` trait and every type that crosses it (chapter 10, "Versions").
/// A host asserts the version it was written for at compile time:
///
/// ```
/// const _: () = assert!(ratio_eval::host::HOST_API_VERSION == 9);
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
/// [`Card::thinking_cap`] (the backend can enforce one). The cap is never part of a request's
/// tape digest (a cap on the call's `opts` is digested with them already, a frame's `thinking`
/// never was), so every tape recorded before version 6 keeps its digests and replays.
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
/// Version 9 adds opt-in typed agent reports ([`Host::offers_typed_agent_reports`]), dedicated
/// refinement operations, and read-only receipt evidence through [`Host::operate_refinement`],
/// [`Host::refinement_snapshot`], and [`Host::verify_refinement_commit`]. Hosts can retain
/// the defaults to decline typed reports and refinement.
pub const HOST_API_VERSION: u32 = 9;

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

/// A model, by the name a program gives (`"local:qwen"`, a configured name).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModelRef(pub Arc<str>);

/// What [`Host::resolve_model`] says about a model: its location (a secrecy sink when
/// `cloud`) and the card admission reads (maximum output, window, prices).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelCard {
    pub name: Arc<str>,
    pub location: Location,
    pub card: Card,
}

/// A model request, rendered (chapter 05): the host sends exactly [`ModelRequest::rendered`],
/// each part in the channel its trust says (the program's own text as instructions, framed
/// data and prior turns as what they are), and nothing it builds from the program's values by
/// itself.
#[derive(Clone, Debug)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent switches of one request"
)]
pub struct ModelRequest {
    /// The built-in (`model.generate`, …).
    pub builtin: Arc<str>,
    pub model: ModelRef,
    /// The messages to send, framed, with each part's trust and labels.
    pub rendered: Arc<crate::prompt::Rendered>,
    /// The effective `max_tokens` the admission reserved (chapter 04): the host sends it.
    pub max_tokens: Option<u64>,
    /// The program's other arguments, by parameter name (`opts` and the built-in's own); the
    /// inputs a built-in frames are in `rendered`, never only here.
    pub options: Vec<(Arc<str>, Value)>,
    /// Structured generation: the JSON Schema the reply must match. The host uses the
    /// strongest mechanism the backend has (native schema output, constrained decoding). The
    /// rendered request always holds the schema in its `format` part, whatever the backend;
    /// a host that enforces the schema may leave that part out of what it sends. The
    /// interpreter validates the reply whatever the host did. `None` for a plain call, and for
    /// `GenOpts.decoding: prompted` (and an over-bound schema under `auto`): the schema is
    /// then only in the prompt.
    pub schema: Option<Arc<str>>,
    /// `GenOpts.decoding: constrained`: the host must enforce [`ModelRequest::schema`]
    /// by native schema output or grammar-constrained decoding, or fail **before sending**
    /// (`Unsupported`, nothing spent), and report what it used
    /// ([`ModelResponse::constrained`]). Never set without a schema.
    pub require_schema: bool,
    /// Which call of the built-in this is: 0 first, then repairs, retries and samples.
    pub attempt: u32,
    /// The temperature to use when neither the frame nor `opts` sets one (`generate_n`'s 0.8).
    pub temperature: Option<f64>,
    /// Whether token log probabilities are wanted ([`ModelResponse::tokens`]).
    pub logprobs: bool,
    /// A raw completion without a chat template (`model.complete`): `rendered` holds one
    /// trusted user part, the text.
    pub raw: bool,
    /// Whether any part of the request is labelled.
    pub secret: bool,
    /// The hard cap on the call's reasoning tokens (`HOST_API_VERSION` 6, R-TC):
    /// `opts.thinking.budget_tokens`, else the frame's `thinking` setting, `None` when neither
    /// sets one. A host whose backend can enforce a cap ([`Card::thinking_cap`]) must not let
    /// the model reason past it, by the backend's own control or by stopping and truncating
    /// the reasoning; one that cannot is warned about once per site (the cap is then
    /// advisory) and sends the call as before. Reasoning counts against `max_tokens`
    /// whatever the cap.
    pub thinking_cap: Option<u64>,
}

/// A generated token with its log probability and the most likely alternatives.
#[derive(Clone, Debug, PartialEq)]
pub struct TokenLogprob {
    pub token: String,
    pub logprob: f64,
    pub top: Vec<(String, f64)>,
}

/// Why a generation ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Finish {
    /// The model stopped by itself (or at a stop sequence).
    #[default]
    Done,
    /// At `max_tokens`.
    MaxTokens,
    /// The request was cancelled (a stream stopped by `until`, or a cancelled scope).
    Cancelled,
    /// The model stopped to have its tool calls run ([`ModelResponse::tool_calls`];
    /// `HOST_API_VERSION` 5).
    ToolCalls,
}

impl Finish {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Finish::Done => "done",
            Finish::MaxTokens => "max_tokens",
            Finish::Cancelled => "cancelled",
            Finish::ToolCalls => "tool_calls",
        }
    }

    #[must_use]
    pub fn named(s: &str) -> Option<Finish> {
        Some(match s {
            "done" => Finish::Done,
            "max_tokens" => Finish::MaxTokens,
            "cancelled" => Finish::Cancelled,
            "tool_calls" => Finish::ToolCalls,
            _ => return None,
        })
    }
}

/// What a model call used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Micro-units of money.
    pub cost: u64,
}

/// How a backend enforced a structured request's schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mechanism {
    /// Native schema output.
    Native,
    /// Grammar-constrained decoding.
    Grammar,
}

impl Mechanism {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Mechanism::Native => "native",
            Mechanism::Grammar => "grammar",
        }
    }

    #[must_use]
    pub fn named(s: &str) -> Option<Mechanism> {
        Some(match s {
            "native" => Mechanism::Native,
            "grammar" => Mechanism::Grammar,
            _ => return None,
        })
    }
}

/// A model reply.
#[derive(Clone, Debug, Default)]
pub struct ModelResponse {
    pub text: Labelled<String>,
    pub usage: Usage,
    /// The tokens with their log probabilities, when the request asked and the backend gave
    /// them (`None` otherwise: `model.logprobs` then raises `Unsupported`).
    pub tokens: Option<Vec<TokenLogprob>>,
    pub finish: Finish,
    /// The mechanism that enforced the request's schema, `None` when none did. A host
    /// claims one only for a request with a schema (a claim for one without is refused:
    /// `Unsupported` live, `Replay` from a tape); a request with
    /// [`ModelRequest::require_schema`] answered without one is refused (`Unsupported`, the call
    /// charged as reported). A claim, never a validation: the reply is validated whatever it
    /// says.
    pub constrained: Option<Mechanism>,
    /// The tool calls the model requested, in its order (`HOST_API_VERSION` 5): given to the
    /// program as `model.chat`'s `ModelReply.tool_calls`, each with its id, name and JSON
    /// arguments, labelled with the reply's labels and its own. Ids are non-empty and distinct
    /// within a reply, at most [`MAX_TOOL_CALLS`] calls, and each call's arguments are JSON
    /// text; a reply that breaks any of these fails the call (`ModelFailed`). Only a request
    /// that offers tools (`model.chat`'s, [`ChatRequest::tools`]) may be answered with tool
    /// calls; any other is refused (`ModelFailed`). A host reports [`Finish::ToolCalls`] when
    /// the model stopped for them.
    pub tool_calls: Vec<ToolCall>,
}

/// What [`Host::count_tokens`] counts.
#[derive(Clone, Debug)]
pub enum Countable {
    Text(Labelled<String>),
    /// A rendered request (a model call's input, a program's prompt).
    Rendered(Arc<crate::prompt::Rendered>),
}

/// How a count was made (`CountMethod` in the language).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CountMethod {
    /// The model's own tokenizer.
    #[default]
    Exact,
    /// An estimate calibrated against the model's tokenizer.
    Calibrated,
    /// The engine's fallback rate (one token per four bytes).
    Estimated,
}

impl CountMethod {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            CountMethod::Exact => "exact",
            CountMethod::Calibrated => "calibrated",
            CountMethod::Estimated => "estimated",
        }
    }

    #[must_use]
    pub fn named(s: &str) -> Option<CountMethod> {
        Some(match s {
            "exact" => CountMethod::Exact,
            "calibrated" => CountMethod::Calibrated,
            "estimated" => CountMethod::Estimated,
            _ => return None,
        })
    }
}

/// What [`Host::count_tokens`] answers: the input tokens of what it counted, and how.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TokenCount {
    pub tokens: u64,
    pub method: CountMethod,
}

/// The most deltas one streamed reply may have, and the most bytes of text: a host that sends
/// more fails the call (`ModelFailed`), so a stream and its tape entry are bounded.
pub const MAX_STREAM_DELTAS: usize = 65_536;
pub const MAX_STREAM_BYTES: usize = crate::value::MAX_STR_BYTES;

/// How a stream ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StreamEnd {
    /// What the request used. For a cancelled request: what the provider reported, or, when it
    /// reported nothing, the host's count of the text received.
    pub usage: Usage,
    pub finish: Finish,
}

/// What a [`ModelStream`] yields next.
#[derive(Clone, Debug)]
pub enum StreamItem {
    /// The next text delta.
    Delta(Labelled<String>),
    /// The end: after the last delta, or once the request's token fired (`Cancelled`).
    End(StreamEnd),
    /// The request failed, with what it used when the host knows (else the scheduler counts
    /// the text delivered).
    Failed(HostError, Option<Usage>),
}

/// A streamed model reply ([`Host::stream`]). Once the request's cancellation token fires, the
/// host ends the stream promptly with [`StreamItem::End`] (`finish: Cancelled`) and the usage of
/// the cancelled request; it yields nothing after an `End` or a `Failed`.
pub trait ModelStream: Send {
    fn poll_next(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<StreamItem>;
}

/// The stream [`Host::stream`]'s default gives: the whole reply as one delta.
struct Whole {
    fut: Option<HostFuture<Result<ModelResponse, HostError>>>,
    end: Option<StreamEnd>,
}

impl ModelStream for Whole {
    fn poll_next(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<StreamItem> {
        if let Some(end) = self.end.take() {
            return std::task::Poll::Ready(StreamItem::End(end));
        }
        let Some(fut) = &mut self.fut else {
            return std::task::Poll::Pending;
        };
        match fut.as_mut().poll(cx) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(r) => {
                self.fut = None;
                std::task::Poll::Ready(match r {
                    Ok(resp) => {
                        self.end = Some(StreamEnd {
                            usage: resp.usage,
                            finish: resp.finish,
                        });
                        StreamItem::Delta(resp.text)
                    }
                    Err(e) => StreamItem::Failed(e, None),
                })
            }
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

/// A chat request on a conversation (`model.chat`, `model.chat_as`).
#[derive(Clone, Debug)]
pub struct ChatRequest {
    pub builtin: Arc<str>,
    pub model: Option<ModelRef>,
    pub max_tokens: Option<u64>,
    /// The program's other arguments, by parameter name (`conv`, `tools`, `opts`). Never a
    /// prompt: those are rendered ([`ChatRequest::instructions`]).
    pub options: Vec<(Arc<str>, Value)>,
    /// `model.chat_as`'s `instructions` and its `format` part, rendered by the interpreter
    /// (chapter 05, rule 6 for an included prompt's `context` included): the host appends them to
    /// the conversation as the user's message, each part in the channel its trust says, and
    /// renders nothing itself. `chat_as` always sends the `format` part, even without
    /// `instructions`. A repair's instructions are the original's with the previous reply and its
    /// violations as data. `None` for `model.chat`, or when the rendered request is empty.
    pub instructions: Option<Arc<crate::prompt::Rendered>>,
    /// `model.chat_as`'s schema, as [`ModelRequest::schema`].
    pub schema: Option<Arc<str>>,
    /// As [`ModelRequest::require_schema`].
    pub require_schema: bool,
    /// Which call of the built-in this is: 0 first, then repairs.
    pub attempt: u32,
    pub secret: bool,
    /// The tools the request offers the model (`HOST_API_VERSION` 5): for `model.chat`, the
    /// program's `tools` argument met with the frame's tool set, or `None` when it passes none
    /// (the host then offers the frame's offered set, chapter 06); `Some` of the empty set for
    /// `model.chat_as`, which offers none. The host sends the specs of the tools it has that
    /// the set allows ([`ToolSet::allows`](crate::frame::ToolSet::allows)), never a tool
    /// outside the frame's scope; the set is the program's word, the specs the host's.
    pub tools: Option<crate::frame::ToolSet>,
    /// The hard cap on the call's reasoning tokens (`HOST_API_VERSION` 6): as
    /// [`ModelRequest::thinking_cap`].
    pub thinking_cap: Option<u64>,
    /// The Ratio tools the request offers (`HOST_API_VERSION` 7, R-HL/S1): harnesses declared
    /// with `tool`, which the host sends to the model beside the engine's tools, as function
    /// tools with these names (all `ratio__…`), descriptions and parameter schemas. Empty for
    /// every request but a `model.chat` whose `tools` names one; a name in it is never in
    /// [`ChatRequest::tools`] (the engine's name won any collision before the request was
    /// built). A host never runs one: a call to it is the interpreter's to route.
    pub ratio_tools: Vec<RatioTool>,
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

/// The host: everything outside the interpreter (chapter 10).
///
/// The asynchronous methods return futures that borrow nothing ([`HostFuture`]); take what
/// you need from `self` (an `Arc`) and the arguments into the future. Every request carries
/// the frame it is made in ([`FrameCtx`]): a host checks its scope against **its own record**
/// of the frame (by [`FrameCtx::path`]), never trusting it to be narrow.
pub trait Host: Send + Sync + 'static {
    // ---- models ----

    /// A model call (`model.generate` and the other single-request built-ins).
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>>;

    /// A streamed model call (`model.stream`). The default answers through [`Host::generate`]
    /// and yields the whole reply as one delta.
    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        Box::new(Whole {
            fut: Some(self.generate(frame, cx, req)),
            end: None,
        })
    }

    /// Embeddings of each text.
    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>>;

    /// Counts the input tokens of `what` for `model` (asynchronously: an exact tokenizer may
    /// be), and says how ([`TokenCount::method`]). Equal input and model give an equal count.
    ///
    /// Two callers, told apart by `cx`:
    ///
    /// - **A program's count** (`model.count_tokens`): an input-bearing effect with its own
    ///   key, `Some(cx)`; the tape records it as a `count` entry and a replay answers it from
    ///   there after checking its digest (of the model and what is counted).
    /// - **Admission's count** of a model call's input: `None`. It is the call's, has no effect
    ///   of its own and is never recorded (the admission's recorded input stands for it); a
    ///   replay never asks it. A failure is the model call's error.
    ///
    /// **Host contract:** a host never sends labelled input off the machine to count it (to a
    /// remote tokenizer or a provider's counting endpoint), whatever carries it: a labelled
    /// `Countable` here, or a labelled conversation counted through [`Host::operate`]
    /// (`model.count_tokens` of a conversation, `context.tokens`): it counts it locally, with
    /// method `Calibrated` or `Estimated`. The guard refuses, before the host sees it
    /// (`Denied { by: secrecy }`), every typed count of a secret for a hosted model (a
    /// program's and admission's) and `model.count_tokens` of a labelled conversation for one;
    /// `context.tokens` is held by this contract alone.
    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>>;

    /// The card of a model: its location, maximum output, window and prices.
    ///
    /// # Errors
    ///
    /// `NotFound` for an unknown model.
    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError>;

    // ---- tools ----

    /// A tool call. The host checks the frame's scope and the secrecy flag before its own
    /// checks, bounds the call by the deadline and honours the token by the tool's class.
    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>>;

    /// A tool's cancellation class (an unlisted tool is [`ToolClass::UNLISTED`]; a server's
    /// own read-only claim never makes a tool `abort`).
    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass;

    /// Whether the host offers Ratio tools (`HOST_API_VERSION` 7, R-HL/S1): it sends each
    /// [`ChatRequest::ratio_tools`] spec to the model beside the engine's tools, and answers a
    /// dispatch that carries `answered` results ([`ToolInvocation::answered`]) by appending them
    /// for their calls without running them. A program that declares a tool is refused at load
    /// by a host that does not (`StartError::RatioTools`). A host that wraps another answers
    /// as the inner one does.
    fn offers_ratio_tools(&self) -> bool {
        false
    }

    /// Handles `agents.spawn_as` and `agents.join_as` with the report schema and repair limit
    /// described in chapter 10. Hosts that wrap another forward its capability.
    fn offers_typed_agent_reports(&self) -> bool {
        false
    }

    /// Whether `path` matches `ratio.secret_paths` (a write of secret content to such a path
    /// is not a sink, chapter 03).
    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool;

    /// The labels the host's source rules give a call's result (`ratio.secret_paths`, secret
    /// commands, private memory): a replay adds them to the recorded labels, so a tape
    /// recorded under weaker secrecy settings cannot launder a value the current ones label.
    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels;

    // ---- conversations ----

    /// A conversation handle.
    ///
    /// # Errors
    ///
    /// When the frame has no such conversation.
    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError>;

    /// The head of a conversation's chained digest, `d(k) = H(d(k−1), H(message k with its
    /// labels))` (chapter 01), in O(1).
    ///
    /// # Errors
    ///
    /// When the conversation does not exist.
    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError>;

    /// The labels of a conversation (chapter 03: a conversation holding a labelled message is
    /// labelled, and a call on it is a sink as if its whole content were secret). The guard
    /// refuses a call on a labelled conversation to a hosted model.
    ///
    /// # Errors
    ///
    /// When the conversation does not exist (the guard then treats it as labelled).
    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError>;

    /// A model call on a conversation.
    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>>;

    // ---- frames ----

    /// A frame opens below `parent`: the host verifies, against its own record of the parent
    /// (looked up by `parent.path`, never from `parent.scope`), that `child.scope` is within
    /// it in every dimension (`frame::check_within`), and records the child.
    ///
    /// **The kind is checked through `child.origin`**, filled by Ratio from the program's IR
    /// and consistent with `child.kind`; a host verifies it against its own knowledge:
    ///
    /// - [`FrameOrigin::Harness`](crate::frame::FrameOrigin::Harness): a harness the host loaded
    ///   (its package, the package's IR hash and the harness's key), named as its key says;
    /// - [`FrameOrigin::Block`](crate::frame::FrameOrigin::Block): a `with` site the host loaded
    ///   (`Prepared::loaded().blocks`), so a harness call passed off as a block fails whatever
    ///   node of a loaded package it claims;
    /// - [`FrameOrigin::Entry`](crate::frame::FrameOrigin::Entry): only the entry the host itself
    ///   started for this session, once, at the session's path; its record goes on top of the
    ///   session's and never replaces it, and closing it never closes the session's;
    /// - [`FrameOrigin::Session`](crate::frame::FrameOrigin::Session) is never opened.
    ///
    /// The path, too: one live frame per path (the entry the host started, on its session's record, excepted), and a child's path is its parent's followed by exactly one element: any branch elements (`c<site>#<occurrence>.b<index>`), then `<harness>@s<site>#<occurrence>` naming the frame's harness, a block's site being its origin's.
    ///
    /// **A documented residual (in the scope of stage 24's review):** which open frame an
    /// effect belongs to is still Ratio's word. The host finds a call's scope by its frame's
    /// path, and Ratio says which path a call is made in; a Ratio bug that made a call in one
    /// open frame under another's path would give it that frame's scope (never a scope wider
    /// than some frame the host opened and checked). The ledger handle and node (the host keeps
    /// its own budgets) and the settings (the host applies its own policy) carry no authority.
    /// The contract suite checks every case above, the consistent forgeries included.
    ///
    /// # Errors
    ///
    /// `Denied { by: attenuation }` for a child not within its parent.
    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError>;

    /// A frame closed.
    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome);

    // ---- the engine: agents, memory, session, context, eval, time ----

    /// An engine operation (see [`Operation`]). Private refinement operations use
    /// [`Host::operate_refinement`].
    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>>;

    /// Runs a private refinement operation. Only `commitments.refinement_begin` and
    /// `commitments.refinement_commit` may use this entry point. [`Host::operate`] must
    /// refuse these operations.
    /// Use [`begin_fields`](crate::commitments::refinement::begin_fields) and
    /// [`commit_answer`](crate::commitments::refinement::commit_answer) to decode the arguments.
    ///
    /// The host looks up the current turn and frame in its own records and enforces the
    /// exact targets and their read and write permissions on both operations.
    /// Begin captures the snapshot for those targets. Before commit, revalidate the begin
    /// receipt against its turn, frame, effect key, and exact targets from the recorded
    /// snapshot. Apply the answer only by atomic compare and set against that snapshot.
    /// A stale snapshot fails the commit.
    ///
    /// Return only an opaque, nonempty, unlabelled text receipt of at most 128 UTF-8 bytes
    /// with no control characters. Durably associate each successful result with its
    /// host-owned turn, frame, and effect key. Commit must store the changes and their
    /// journal result in the same atomic transaction. An effect key can recur in a different
    /// turn and carries no turn authority on its own.
    ///
    /// # Errors
    ///
    /// The default returns `Unsupported` before performing any operation. An implementation
    /// refuses invalid bindings, unauthorized targets, stale snapshots, and unavailable
    /// durable evidence. It observes the call's cancellation and deadline.
    fn operate_refinement(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        unsupported(&op.builtin)
    }

    /// Looks up the original snapshot for a successful refinement begin.
    ///
    /// Authenticate the full historical journal result against the host's own turn identity,
    /// exact frame, effect key, operation, and supplied receipt. Return the recorded snapshot.
    /// Live evaluation and replay both use this read-only hook. A tape receipt is only a
    /// lookup input. This method performs no operation or journal write.
    ///
    /// # Errors
    ///
    /// The default returns `Unsupported`. Refuse absent or mismatched evidence.
    fn refinement_snapshot(
        &self,
        _: &FrameCtx,
        _: &EffectKey,
        _: &Operation,
        _: &Value,
    ) -> Result<Arc<Snapshot>, HostError> {
        Err(HostError::unsupported(
            "refinement snapshot evidence is unavailable",
        ))
    }

    /// Verifies a successful refinement commit against its durable journal result.
    ///
    /// Authenticate the full journal result against the host's own turn identity, exact
    /// frame, effect key, operation (including its begin receipt and answer), and supplied
    /// commit receipt. This read-only verification must never run or reissue the commit.
    ///
    /// # Errors
    ///
    /// The default returns `Unsupported`. Refuse absent or mismatched evidence.
    fn verify_refinement_commit(
        &self,
        _: &FrameCtx,
        _: &EffectKey,
        _: &Operation,
        _: &Value,
    ) -> Result<(), HostError> {
        Err(HostError::unsupported(
            "refinement commit evidence is unavailable",
        ))
    }

    /// Asks the user. For `declassify` the answer is only whether they agreed: the
    /// interpreter itself removes the labels, from the argument alone.
    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>>;

    // ---- recorded, authority-free ----

    /// The monotonic clock deadlines are measured on.
    fn now(&self) -> Instant;

    /// The wall clock (`time.now`, `time.since`, `time.today`; stage 11b): UTC microseconds
    /// since the Unix epoch and the local zone's offset. Every reading is recorded on the tape
    /// and a replay takes the recorded one, so it carries no authority. The default reads the
    /// system clock, in UTC.
    fn wall_clock(&self) -> WallClock {
        WallClock::system()
    }

    /// The turn's random seed, drawn once per turn and recorded.
    fn seed(&self) -> [u8; 32];

    /// A future that resolves at `at` (the scheduler's timeouts; there is no runtime here).
    fn timer(&self, at: Instant) -> HostFuture<()>;

    /// An output-only event. A host refuses a labelled `session.emit` from the secrecy flag
    /// (a sink) and redacts labelled logs, traces and streams.
    ///
    /// # Errors
    ///
    /// `Denied { by: secrecy }` for a secret at a sink.
    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError>;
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
