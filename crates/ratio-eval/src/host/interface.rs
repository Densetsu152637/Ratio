//! The methods an embedding host supplies to the interpreter.

use std::sync::Arc;
use std::time::Instant;

use super::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, HostError, HostFuture, Labelled, MAX_ACTIVE_TOOL_EFFECTS_PER_SESSION,
    MAX_TOOL_COMPLETION_PAGE, ModelCard, ModelRef, ModelRequest,
    ModelResponse, ModelStream, OpFamily, Operation, RatioEvent, StreamEnd, StreamItem, TokenCount,
    ToolClass, ToolCompletion, ToolDeliveryReceipt, ToolInvocation, ToolOutcome, ToolRun,
    ToolStartReceipt, ToolStartRequest, ToolTake, WallClock, unsupported,
};
use crate::commitments::refinement::Snapshot;
use crate::frame::FrameCtx;
use crate::labels::Labels;
use crate::value::Value;

fn async_tool_operation(builtin: &str, args: Vec<(&str, Value)>) -> Operation {
    Operation {
        family: OpFamily::Other,
        builtin: Arc::from(builtin),
        args: args
            .into_iter()
            .map(|(name, value)| (Arc::from(name), value))
            .collect(),
        rendered: Vec::new(),
        secret: false,
    }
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

    /// Generates from a request holding ordered image and text parts. The host sends each
    /// image as an attachment in its original position and enforces `req.secret`, just as for
    /// a text request. An implementation must keep image bytes out of logs and tape data.
    ///
    /// The default returns `Unsupported` before sending anything.
    fn generate_images(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        images_unsupported()
    }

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

    /// Streams a request holding image parts with the same transport and secrecy contract as
    /// [`Host::generate_images`]. The default yields its whole reply as one delta.
    fn stream_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        Box::new(Whole {
            fut: Some(self.generate_images(frame, cx, req)),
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

    /// Counts the rendered text and image parts for an image-bearing request. The result must
    /// account for the actual model's image input and use
    /// [`CountMethod::Exact`](crate::host::CountMethod::Exact).
    /// A host counts labelled images only on the machine.
    ///
    /// The default returns `Unsupported` without passing the request to a text tokenizer.
    fn count_image_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        _: Option<EffectCtx>,
        _: ModelRef,
        _: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        images_unsupported()
    }

    /// The card of a model: its location, maximum output, window and prices.
    ///
    /// # Errors
    ///
    /// `NotFound` for an unknown model.
    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError>;

    /// The resolved model card's image-input capability. Report `true` only when this
    /// model and its transport accept native image parts. Unknown or unsupported models
    /// return `false`. This query neither inspects attachments nor runs a model call.
    fn supports_images(&self, _: &FrameCtx, _: &ModelRef) -> bool {
        false
    }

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

    /// Whether this host implements the opt-in asynchronous tool-run contract
    /// (`HOST_API_VERSION` 15). The default is false. This query is side-effect free and lets
    /// an opt-in Ratio workflow refuse the mode before it starts any tool.
    fn offers_async_tools(&self) -> bool {
        false
    }

    /// Starts provider calls in a durable asynchronous run. Repeating the same effect key and
    /// request fingerprint returns the same receipt and never duplicates a queued call or tool
    /// effect. The host accepts calls into an unbounded session queue; queued calls do not consume
    /// active-effect capacity. Before starting queued work, the host atomically reserves one of
    /// [`MAX_ACTIVE_TOOL_EFFECTS_PER_SESSION`] slots shared by the session's parent and all child
    /// agents. There is no per-agent cap. On terminal completion, including an acknowledged
    /// abort, the host refunds that slot exactly once and wakes eligible queued work. Agent
    /// creation and waits remain serviceable while all slots are occupied. The owner is derived
    /// from host-owned session and frame records, never caller fields. Apply the same tool offer,
    /// authorization, argument, and cancellation-class rules as `call_tool` to each eligible call
    /// independently; report child refusals with their original `input_index`, call id and name
    /// in `rejected`. The full request and eligibility list are part of the idempotency
    /// fingerprint. A refusal is not a terminal tool result.
    fn start_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        let op = async_tool_operation(
            "tools.start",
            vec![
                (
                    "conv",
                    Value::int(i64::try_from(conv.0).unwrap_or(i64::MAX)),
                ),
                ("request", request.into_value()),
            ],
        );
        Box::pin(async move {
            let value = self.operate(frame, cx, op).await?;
            ToolStartReceipt::from_value(&value)
        })
    }

    /// Adds fresh provider calls to an existing run, preserving prior tickets and run-global
    /// ordinals. The host verifies that the session and frame belong to the run's recorded owner.
    /// The queued-work and shared active-effect rules and per-call policy checks from
    /// [`Host::start_tools`] apply. An admission error leaves the prior run intact.
    fn start_more_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        let op = async_tool_operation(
            "tools.start_more",
            vec![("run", run.into_value()), ("request", request.into_value())],
        );
        Box::pin(async move {
            let value = self.operate(frame, cx, op).await?;
            ToolStartReceipt::from_value(&value)
        })
    }

    /// Returns immediately with a stable page of completions after `after`. Repeating the same
    /// cursor returns the same page. `limit` is bounded by [`MAX_TOOL_COMPLETION_PAGE`].
    fn take_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
        after: u64,
        limit: usize,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        let op = async_tool_operation(
            "tools.take",
            vec![
                ("run", run.into_value()),
                (
                    "after",
                    Value::int(i64::try_from(after).unwrap_or(i64::MAX)),
                ),
                (
                    "limit",
                    Value::int(i64::try_from(limit).unwrap_or(i64::MAX)),
                ),
            ],
        );
        Box::pin(async move {
            let value = self.operate(frame, cx, op).await?;
            ToolTake::from_value(&value)
        })
    }

    /// Waits on the host's completion notification and returns the next page after `after`, with
    /// no more than [`MAX_TOOL_COMPLETION_PAGE`] completions. Implementations must register the
    /// caller's waker and suspend only this caller; busy polling and blocking a runtime thread
    /// are not permitted.
    fn await_tools_next(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
        after: u64,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        let op = async_tool_operation(
            "tools.await_next",
            vec![
                ("run", run.into_value()),
                (
                    "after",
                    Value::int(i64::try_from(after).unwrap_or(i64::MAX)),
                ),
            ],
        );
        Box::pin(async move {
            let value = self.operate(frame, cx, op).await?;
            ToolTake::from_value(&value)
        })
    }

    /// Requests cancellation for a run owned by the host-derived session and agent identity and
    /// returns only confirmed terminal completions. Abort-class work
    /// is reported stopped only after host acknowledgement; drain-class work remains outstanding
    /// until completion. The returned page is capped at [`MAX_TOOL_COMPLETION_PAGE`]. Cancellation
    /// never claims to undo side effects already performed.
    fn cancel_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        let op = async_tool_operation("tools.cancel", vec![("run", run.into_value())]);
        Box::pin(async move {
            let value = self.operate(frame, cx, op).await?;
            ToolTake::from_value(&value)
        })
    }

    /// Idempotently records terminal completion notices for the bound conversation after
    /// verifying the host-derived session and agent identity that owns the run. A repeat delivery
    /// of the same ticket/completion is acknowledged as a duplicate, not appended twice.
    fn deliver_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        run: ToolRun,
        completions: Vec<ToolCompletion>,
    ) -> HostFuture<Result<ToolDeliveryReceipt, HostError>> {
        let completions = Value::list(
            completions
                .into_iter()
                .map(ToolCompletion::into_value)
                .collect(),
        )
        .unwrap_or_default();
        let op = async_tool_operation(
            "tools.deliver",
            vec![
                (
                    "conv",
                    Value::int(i64::try_from(conv.0).unwrap_or(i64::MAX)),
                ),
                ("run", run.into_value()),
                ("completions", completions),
            ],
        );
        Box::pin(async move {
            let value = self.operate(frame, cx, op).await?;
            ToolDeliveryReceipt::from_value(&value)
        })
    }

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

    /// Whether the host assembles the message of `context.append_turn` and
    /// `context.append_task` from the section policy the request carries
    /// ([`ContextPolicy::from_operation`](crate::context_policy::ContextPolicy::from_operation);
    /// `HOST_API_VERSION` 11): the policy's sections in its order, the manifest always among
    /// them, the memories within its cap. An append with a policy is `Unsupported` on a host
    /// that does not. A host that wraps another answers as the inner one does.
    fn offers_context_policy(&self) -> bool {
        false
    }

    /// Whether the host keeps task scopes and culls context: `context.scope_open`,
    /// `context.scope_close`, `context.recall`, `context.cull_candidates` and `context.cull`
    /// (`HOST_API_VERSION` 13), answered through [`Host::operate`]. Without it each of them is
    /// `Unsupported` before the host is asked. A host that wraps another answers as the inner
    /// one does.
    fn offers_scoped_context(&self) -> bool {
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

    /// A model call on a conversation. A host that retains images from
    /// [`Host::chat_images`] must check the model's capability and the conversation's secrecy
    /// before sending an image carried over from the conversation.
    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>>;

    /// A conversation call whose instructions include ordered image parts.
    /// The attachment transport and secrecy contract is that of [`Host::generate_images`].
    /// Any retained image remains subject to the conversation's secrecy and model capability
    /// checks on subsequent calls and stays out of logs and tape data.
    ///
    /// The default returns `Unsupported` before changing the conversation.
    fn chat_images(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        _: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        images_unsupported()
    }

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
    /// [`Host::operate_refinement`]. For `agents.spawn_as`, preserve the complete typed `opts`
    /// value, including `opts.context`: an omitted context keeps the host's legacy eligible
    /// prefix, `SpawnContext::Fresh` is empty, and `SpawnContext::Excerpt { transcript }` is the
    /// exact selected `Transcript` value. Bind an excerpt to the current frame's own parent
    /// conversation; validate exact ordered authorized membership, labels and tool-call pairs
    /// before provider effects. Caller-supplied owner claims are not authority. Refuse malformed,
    /// cross-frame, secret or out-of-scope context before starting the child. Never fall back to
    /// the eligible prefix when an explicit excerpt fails validation.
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

fn images_unsupported<T: Send + 'static>() -> HostFuture<Result<T, HostError>> {
    Box::pin(async {
        Err(HostError::unsupported(
            "the host does not handle image requests",
        ))
    })
}

/// The default model stream yields the whole reply as one delta.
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
