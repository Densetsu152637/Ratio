use std::future::poll_fn;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
    WallClock,
};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::{Labels, Prepared, Value};

pub(super) struct CacheHost {
    pub(super) scripted: Arc<ScriptedHost>,
    origin: Instant,
    clock: Arc<AtomicU64>,
    starts: Mutex<Vec<EffectKey>>,
}

impl CacheHost {
    pub(super) fn new(program: &Arc<Prepared>) -> Arc<Self> {
        let scripted = Arc::new(ScriptedHost::new("turn", Scope::session()));
        scripted.load(program);
        scripted.tool(
            "read_file",
            ToolClass::abort(true),
            Behaviour::Reply(Value::text("synthetic read")),
        );
        Arc::new(Self {
            scripted,
            origin: Instant::now(),
            clock: Arc::default(),
            starts: Mutex::default(),
        })
    }

    pub(super) fn elapsed(&self) -> Duration {
        Duration::from_secs(self.clock.load(Ordering::Relaxed))
    }

    pub(super) fn tick(&self) {
        self.clock.fetch_add(1, Ordering::Relaxed);
    }

    pub(super) fn starts(&self) -> Vec<EffectKey> {
        self.starts.lock().expect("tool starts").clone()
    }
}

impl Host for CacheHost {
    fn generate(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        panic!("cache fixture invoked a model")
    }

    fn resolve_model(&self, _: &FrameCtx, _: &ModelRef) -> Result<ModelCard, HostError> {
        panic!("cache fixture resolved a model")
    }

    fn count_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        _: Option<EffectCtx>,
        _: ModelRef,
        _: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        panic!("cache fixture consulted a tokenizer")
    }

    fn embed(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: Vec<Labelled<String>>,
        _: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        panic!("cache fixture invoked an embedder")
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        assert_eq!(&*call.tool, "read_file");
        self.starts
            .lock()
            .expect("tool starts")
            .push(cx.key.clone());
        Arc::clone(&self.scripted).call_tool(frame, cx, call)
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
        _: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        _: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        panic!("cache fixture invoked chat")
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.scripted.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.scripted.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        panic!("cache fixture invoked an operation")
    }

    fn approve(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        panic!("cache fixture requested approval")
    }

    fn now(&self) -> Instant {
        self.origin + self.elapsed()
    }

    fn wall_clock(&self) -> WallClock {
        self.scripted.wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.scripted.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        let origin = self.origin;
        let clock = Arc::clone(&self.clock);
        // The evaluation driver advances the clock and polls it directly.
        Box::pin(poll_fn(move |_| {
            if origin + Duration::from_secs(clock.load(Ordering::Relaxed)) >= at {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        }))
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.scripted.emit(frame, event)
    }
}
