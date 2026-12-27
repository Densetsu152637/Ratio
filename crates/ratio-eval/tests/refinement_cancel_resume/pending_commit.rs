//! Delay delivery of a durable COMMIT receipt until its effect is cancelled.

use std::future::poll_fn;
use std::sync::Arc;
use std::task::Poll;
use std::time::Instant;

use ratio_eval::commitments::refinement::{COMMIT, Snapshot};
use ratio_eval::frame::FrameCtx;
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
};
use ratio_eval::{Labels, Value};

use super::refinement::RefinementHost;

/// Gives the scheduler a genuine in-flight drain backed by the shared fixture journal.
pub(super) struct PendingCommit(pub(super) Arc<RefinementHost>);

impl Host for PendingCommit {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.0).generate(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        Arc::clone(&self.0).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        Arc::clone(&self.0).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.0.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        Arc::clone(&self.0).call_tool(frame, cx, call)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.0.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.0.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.0.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.0.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.0.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.0.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.0).chat(frame, cx, conv, req)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.0.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.0.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        Arc::clone(&self.0).operate(frame, cx, op)
    }

    fn operate_refinement(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        let commit = op.builtin.as_ref() == COMMIT;
        let cancel = cx.cancel.clone();
        let result = Arc::clone(&self.0).operate_refinement(frame, cx, op);
        Box::pin(async move {
            let receipt = result.await?;
            if commit {
                // The winning branch wakes the scheduler. Waiting for the effect's own
                // cancellation puts this receipt on the drain path deterministically.
                poll_fn(|_| {
                    if cancel.is_cancelled() {
                        Poll::Ready(())
                    } else {
                        Poll::Pending
                    }
                })
                .await;
            }
            Ok(receipt)
        })
    }

    fn refinement_snapshot(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<Arc<Snapshot>, HostError> {
        self.0.refinement_snapshot(frame, key, op, receipt)
    }

    fn verify_refinement_commit(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<(), HostError> {
        self.0.verify_refinement_commit(frame, key, op, receipt)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        Arc::clone(&self.0).approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.0.now()
    }

    fn seed(&self) -> [u8; 32] {
        self.0.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.0.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.0.emit(frame, event)
    }
}
