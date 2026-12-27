use std::future::poll_fn;
use std::sync::{Arc, Mutex};
use std::task::{Poll, Waker};
use std::time::Instant;

use ratio_eval::frame::{Card, FrameCtx, Location, Scope};
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
    Usage,
};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{Labels, Value};

use super::Journal;

#[derive(Default)]
struct GateState {
    open: bool,
    waiter: Option<Waker>,
}

#[derive(Default)]
pub(super) struct Gate(Mutex<GateState>);

impl Gate {
    pub(super) fn open(&self) {
        let waiter = {
            let mut state = self.0.lock().unwrap();
            state.open = true;
            state.waiter.take()
        };
        if let Some(waker) = waiter {
            waker.wake();
        }
    }

    async fn wait(&self) {
        poll_fn(|cx| {
            let mut state = self.0.lock().unwrap();
            if state.open {
                Poll::Ready(())
            } else {
                state.waiter = Some(cx.waker().clone());
                Poll::Pending
            }
        })
        .await;
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Phase {
    EmbedFirst,
    CompetingFirst,
    Unblocked,
}

pub(super) struct FixtureHost {
    pub(super) scripted: Arc<ScriptedHost>,
    pub(super) embeds: Mutex<Vec<EffectKey>>,
    pub(super) models: Mutex<Vec<EffectKey>>,
    pub(super) operations: Mutex<Vec<EffectKey>>,
    phase: Phase,
    journal: Arc<Journal>,
    embed_started: Gate,
    model_started: Gate,
}

impl FixtureHost {
    pub(super) fn new(phase: Phase, journal: Arc<Journal>) -> Self {
        let scripted = Arc::new(ScriptedHost::new("turn", Scope::session()));
        scripted.card(ModelCard {
            name: Arc::from("default"),
            location: Location::Local,
            card: Card {
                max_output: Some(4),
                window: Some(8000),
                local: true,
                ..Card::default()
            },
        });
        scripted.op("memory.environment", Ok(Value::text("fixture")));
        Self {
            scripted,
            embeds: Mutex::default(),
            models: Mutex::default(),
            operations: Mutex::default(),
            phase,
            journal,
            embed_started: Gate::default(),
            model_started: Gate::default(),
        }
    }
}

impl Host for FixtureHost {
    fn generate(
        self: Arc<Self>,
        _: FrameCtx,
        cx: EffectCtx,
        _: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.models.lock().unwrap().push(cx.key);
        self.model_started.open();
        Box::pin(async move {
            if matches!(self.phase, Phase::CompetingFirst) {
                self.journal.wait_seen.wait().await;
            }
            // Hold five tokens (one input plus four output), then spend only one.
            Ok(ModelResponse {
                text: Labelled {
                    value: "synthetic".into(),
                    labels: Labels::NONE,
                },
                usage: Usage {
                    input_tokens: 1,
                    ..Usage::default()
                },
                ..ModelResponse::default()
            })
        })
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        self.embeds.lock().unwrap().push(cx.key.clone());
        self.embed_started.open();
        self.scripted.clone().embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        _: Option<EffectCtx>,
        _: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        Box::pin(async move {
            let tokens = match what {
                Countable::Rendered(_) => {
                    if matches!(self.phase, Phase::EmbedFirst) {
                        self.embed_started.wait().await;
                    }
                    1
                }
                Countable::Text(_) => {
                    if matches!(self.phase, Phase::CompetingFirst) {
                        self.model_started.wait().await;
                    }
                    // Each embed batch holds three tokens (two input plus one output).
                    4
                }
            };
            Ok(TokenCount {
                tokens,
                ..TokenCount::default()
            })
        })
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.scripted.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        tool: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.scripted.clone().call_tool(frame, cx, tool)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.scripted.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.scripted.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.scripted.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.scripted.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.scripted.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.scripted.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.scripted.clone().chat(frame, cx, conv, req)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.scripted.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.scripted.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        self.operations.lock().unwrap().push(cx.key.clone());
        self.scripted.clone().operate(frame, cx, op)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        self.scripted.clone().approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.scripted.now()
    }

    fn seed(&self) -> [u8; 32] {
        self.scripted.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.scripted.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.scripted.emit(frame, event)
    }
}
