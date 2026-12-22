//! The host that notes what a scored run asked of its host.

use std::sync::Arc;
use std::time::Instant;

use crate::commitments::refinement::Snapshot;
use crate::host::Host;
use crate::testing::RunNotes;
use crate::value::Value;

/// A host that forwards everything to the host under it and, on the way, notes the run's
/// `eval.score`, `eval.label` and `eval.expect` calls that the host answers, so a live run's
/// notes are the program's own calls, as a scripted run's are, never the host's report.
pub(super) struct NoteHost {
    inner: Arc<dyn Host>,
    notes: std::sync::Mutex<RunNotes>,
}

impl NoteHost {
    pub(super) fn new(inner: Arc<dyn Host>) -> NoteHost {
        NoteHost {
            inner,
            notes: std::sync::Mutex::new(RunNotes::default()),
        }
    }

    pub(super) fn notes(&self) -> RunNotes {
        self.notes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn note(&self, op: &crate::host::Operation) {
        let text = |n: &str| {
            op.args
                .iter()
                .find(|(k, _)| &**k == n)
                .and_then(|(_, v)| v.as_text())
                .unwrap_or_default()
                .to_owned()
        };
        let arg = |n: &str| op.args.iter().find(|(k, _)| &**k == n).map(|(_, v)| v);
        let mut notes = self
            .notes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match &*op.builtin {
            "eval.score" => {
                if let Some(v) = arg("value").and_then(Value::as_float)
                    && (0.0..=1.0).contains(&v)
                {
                    notes.scores.push((text("name"), v));
                }
            }
            "eval.label" => notes.labels.push((text("key"), text("value"))),
            "eval.expect" => {
                let cond = arg("cond").and_then(Value::as_bool).unwrap_or(false);
                notes.expectations.push((text("name"), cond));
            }
            _ => {}
        }
    }
}

impl Host for NoteHost {
    fn generate(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        req: crate::host::ModelRequest,
    ) -> crate::host::HostFuture<Result<crate::host::ModelResponse, crate::host::HostError>> {
        Arc::clone(&self.inner).generate(frame, cx, req)
    }

    fn stream(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        req: crate::host::ModelRequest,
    ) -> Box<dyn crate::host::ModelStream> {
        Arc::clone(&self.inner).stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        texts: Vec<crate::host::Labelled<String>>,
        model: Option<crate::host::ModelRef>,
    ) -> crate::host::HostFuture<Result<Vec<Vec<f32>>, crate::host::HostError>> {
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: Option<crate::host::EffectCtx>,
        model: crate::host::ModelRef,
        what: crate::host::Countable,
    ) -> crate::host::HostFuture<Result<crate::host::TokenCount, crate::host::HostError>> {
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(
        &self,
        frame: &crate::frame::FrameCtx,
        model: &crate::host::ModelRef,
    ) -> Result<crate::host::ModelCard, crate::host::HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        call: crate::host::ToolInvocation,
    ) -> crate::host::HostFuture<Result<crate::host::ToolOutcome, crate::host::HostError>> {
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn offers_typed_agent_reports(&self) -> bool {
        self.inner.offers_typed_agent_reports()
    }

    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
    }

    fn tool_class(&self, frame: &crate::frame::FrameCtx, tool: &str) -> crate::host::ToolClass {
        self.inner.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &crate::frame::FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }

    fn source_labels(
        &self,
        frame: &crate::frame::FrameCtx,
        builtin: &str,
        args: &[(Arc<str>, Value)],
    ) -> crate::labels::Labels {
        self.inner.source_labels(frame, builtin, args)
    }

    fn conversation(
        &self,
        frame: &crate::frame::FrameCtx,
        which: crate::host::ConvSelector,
    ) -> Result<crate::host::ConvId, crate::host::HostError> {
        self.inner.conversation(frame, which)
    }

    fn conversation_digest(
        &self,
        frame: &crate::frame::FrameCtx,
        conv: crate::host::ConvId,
    ) -> Result<crate::host::Digest, crate::host::HostError> {
        self.inner.conversation_digest(frame, conv)
    }

    fn conversation_labels(
        &self,
        frame: &crate::frame::FrameCtx,
        conv: crate::host::ConvId,
    ) -> Result<crate::labels::Labels, crate::host::HostError> {
        self.inner.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        conv: crate::host::ConvId,
        req: crate::host::ChatRequest,
    ) -> crate::host::HostFuture<Result<crate::host::ModelResponse, crate::host::HostError>> {
        Arc::clone(&self.inner).chat(frame, cx, conv, req)
    }

    fn open_frame(
        &self,
        parent: &crate::frame::FrameCtx,
        child: &crate::frame::FrameCtx,
    ) -> Result<(), crate::host::HostError> {
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &crate::frame::FrameCtx, outcome: crate::host::FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        op: crate::host::Operation,
    ) -> crate::host::HostFuture<Result<Value, crate::host::HostError>> {
        let fut = Arc::clone(&self.inner).operate(frame, cx, op.clone());
        Box::pin(async move {
            let r = fut.await;
            if r.is_ok() {
                self.note(&op);
            }
            r
        })
    }

    fn operate_refinement(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        op: crate::host::Operation,
    ) -> crate::host::HostFuture<Result<Value, crate::host::HostError>> {
        Arc::clone(&self.inner).operate_refinement(frame, cx, op)
    }

    fn refinement_snapshot(
        &self,
        frame: &crate::frame::FrameCtx,
        key: &crate::host::EffectKey,
        op: &crate::host::Operation,
        receipt: &Value,
    ) -> Result<Arc<Snapshot>, crate::host::HostError> {
        self.inner.refinement_snapshot(frame, key, op, receipt)
    }

    fn verify_refinement_commit(
        &self,
        frame: &crate::frame::FrameCtx,
        key: &crate::host::EffectKey,
        op: &crate::host::Operation,
        receipt: &Value,
    ) -> Result<(), crate::host::HostError> {
        self.inner.verify_refinement_commit(frame, key, op, receipt)
    }

    fn approve(
        self: Arc<Self>,
        frame: crate::frame::FrameCtx,
        cx: crate::host::EffectCtx,
        req: crate::host::ApprovalRequest,
    ) -> crate::host::HostFuture<Result<bool, crate::host::HostError>> {
        Arc::clone(&self.inner).approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> crate::host::WallClock {
        self.inner.wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: Instant) -> crate::host::HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(
        &self,
        frame: &crate::frame::FrameCtx,
        event: crate::host::RatioEvent,
    ) -> Result<(), crate::host::HostError> {
        self.inner.emit(frame, event)
    }
}
