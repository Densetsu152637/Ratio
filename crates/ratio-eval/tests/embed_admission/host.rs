use std::future::{poll_fn, ready};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Poll, Wake, Waker};
use std::time::Instant;

use ratio_eval::frame::{Card, FrameCtx, Location};
use ratio_eval::host::{
    ApprovalRequest, CancelOutcome, ChatRequest, ConvId, ConvSelector, CountMethod, Countable,
    Digest, EffectCtx, FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef,
    ModelRequest, ModelResponse, NoHost, Operation, RatioEvent, TokenCount, ToolClass,
    ToolInvocation, ToolOutcome, Usage,
};
use ratio_eval::{Labels, Value};

#[derive(Default)]
struct ReleaseWakes(AtomicUsize);

impl Wake for ReleaseWakes {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Default)]
pub(super) struct AdmissionHost {
    flights: AtomicUsize,
    embeddings: Mutex<Vec<Vec<String>>>,
    reply_allowed: AtomicBool,
    releases: Arc<ReleaseWakes>,
}

impl AdmissionHost {
    pub(super) fn flight_count(&self) -> usize {
        self.flights.load(Ordering::Relaxed)
    }

    pub(super) fn embeddings(&self) -> Vec<Vec<String>> {
        self.embeddings.lock().expect("embedding requests").clone()
    }

    pub(super) fn allow_reply(&self) {
        self.reply_allowed.store(true, Ordering::Relaxed);
    }

    pub(super) fn release_wakes(&self) -> usize {
        self.releases.0.load(Ordering::Relaxed)
    }
}

impl Host for AdmissionHost {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        effect: EffectCtx,
        request: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        assert_eq!(request.max_tokens, Some(50));
        self.flights.fetch_add(1, Ordering::Relaxed);
        let release = Waker::from(Arc::clone(&self.releases));
        assert!(
            frame
                .ledgers
                .register_waker(frame.ledgers.releases(), &release)
        );
        Box::pin(poll_fn(move |context| {
            effect.cancel.register(context.waker());
            if effect.cancel.is_cancelled() {
                return Poll::Ready(Err(HostError::Cancelled(CancelOutcome::Aborted)));
            }
            if !self.reply_allowed.load(Ordering::Relaxed) {
                return Poll::Pending;
            }
            Poll::Ready(Ok(ModelResponse {
                text: Labelled::plain("ok".to_owned()),
                usage: Usage {
                    input_tokens: 1,
                    output_tokens: 1,
                    cost: 0,
                },
                ..ModelResponse::default()
            }))
        }))
    }

    fn embed(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        texts: Vec<Labelled<String>>,
        _: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        let vectors = vec![vec![1.0]; texts.len()];
        let inputs = texts.into_iter().map(|text| text.value).collect();
        self.embeddings
            .lock()
            .expect("embedding requests")
            .push(inputs);
        Box::pin(ready(Ok(vectors)))
    }

    fn count_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        _: Option<EffectCtx>,
        _: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        // Generation holds 51 tokens. Embedding holds 31 for each of its two batches.
        let tokens = match what {
            Countable::Rendered(_) => 1,
            Countable::Text(_) => 60,
        };
        Box::pin(ready(Ok(TokenCount {
            tokens,
            method: CountMethod::Exact,
        })))
    }

    fn resolve_model(&self, _: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        Ok(ModelCard {
            name: Arc::clone(&model.0),
            location: Location::Local,
            card: Card {
                max_output: Some(50),
                local: true,
                ..Card::default()
            },
        })
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        effect: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        Arc::new(NoHost).call_tool(frame, effect, call)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        NoHost.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        NoHost.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        NoHost.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, selector: ConvSelector) -> Result<ConvId, HostError> {
        NoHost.conversation(frame, selector)
    }

    fn conversation_digest(&self, frame: &FrameCtx, id: ConvId) -> Result<Digest, HostError> {
        NoHost.conversation_digest(frame, id)
    }

    fn conversation_labels(&self, frame: &FrameCtx, id: ConvId) -> Result<Labels, HostError> {
        NoHost.conversation_labels(frame, id)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        effect: EffectCtx,
        id: ConvId,
        request: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::new(NoHost).chat(frame, effect, id, request)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        NoHost.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        NoHost.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        effect: EffectCtx,
        operation: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        Arc::new(NoHost).operate(frame, effect, operation)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        effect: EffectCtx,
        request: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        Arc::new(NoHost).approve(frame, effect, request)
    }

    fn now(&self) -> Instant {
        NoHost.now()
    }

    fn seed(&self) -> [u8; 32] {
        NoHost.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        NoHost.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        NoHost.emit(frame, event)
    }
}
