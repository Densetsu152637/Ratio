//! Model requests, replies, accounting, and streams across the host boundary.

use std::sync::Arc;

use super::{HostError, Labelled, ToolCall};
use crate::frame::{Card, Location};
use crate::ratio_tools::RatioTool;
use crate::value::Value;

/// A model, by the name a program gives (`"local:qwen"`, a configured name).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModelRef(pub Arc<str>);

/// What [`Host::resolve_model`](crate::host::Host::resolve_model) says about a model: its
/// location (a secrecy sink when `cloud`) and the card admission reads (maximum output,
/// window, prices). [`Host::supports_images`](crate::host::Host::supports_images) reports
/// its image-input capability.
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
    /// The messages to send, framed, with each part's trust and labels. Image parts preserve
    /// their position among the message's other parts.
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
    /// The loop watch of `model.generate_watched` (`HOST_API_VERSION` 12), `None` for every
    /// other call. A host feeds the request's reasoning deltas to a
    /// [`LoopDetector`](crate::host::LoopDetector), does what the watch says when it reports a
    /// loop, and reports the signal ([`ModelResponse::loop_signal`]). Sent only to a model whose
    /// card says its backend streams reasoning. A host must not log, keep or return the
    /// reasoning text.
    pub loop_watch: Option<crate::host::LoopWatch>,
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
    /// within a reply, at most [`MAX_TOOL_CALLS`](crate::host::MAX_TOOL_CALLS) calls, and each
    /// call's arguments are JSON text. A reply that breaks any of these fails the call
    /// (`ModelFailed`). Only a request
    /// that offers tools (`model.chat`'s, [`ChatRequest::tools`]) may be answered with tool
    /// calls; any other is refused (`ModelFailed`). A host reports [`Finish::ToolCalls`] when
    /// the model stopped for them.
    pub tool_calls: Vec<ToolCall>,
    /// The loop the host detected in the reasoning of a watched request
    /// ([`ModelRequest::loop_watch`], `HOST_API_VERSION` 12). Ignored for a request without a
    /// watch.
    pub loop_signal: Option<crate::host::LoopSignal>,
}

/// What [`Host::count_tokens`](crate::host::Host::count_tokens) counts.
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

/// What [`Host::count_tokens`](crate::host::Host::count_tokens) answers: the input tokens
/// of what it counted, and how.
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

/// A streamed model reply ([`Host::stream`](crate::host::Host::stream)). Once the request's
/// cancellation token fires, the host ends the stream promptly with [`StreamItem::End`]
/// (`finish: Cancelled`) and the usage of the cancelled request. It yields nothing after an
/// `End` or a `Failed`.
pub trait ModelStream: Send {
    fn poll_next(&mut self, cx: &mut std::task::Context<'_>) -> std::task::Poll<StreamItem>;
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
