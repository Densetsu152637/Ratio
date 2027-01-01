//! Routes checked requests to the wrapped host.

use crate::context_policy::ContextPolicy;
use std::sync::Arc;
use std::time::Instant;

use super::{Guard, Refused, no_prompts, redact, refusal, refused};
use crate::commitments::refinement::{self, BEGIN, COMMIT, Snapshot};
use crate::frame::{FrameCtx, check_within};
use crate::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, CountMethod, Countable, DeniedBy, Digest,
    EffectCtx, EffectKey, FrameOutcome, Host, HostError, HostFuture, Labelled,
    MAX_ASYNC_TOOL_CALLS, ModelCard, ModelRef, ModelRequest, ModelResponse, ModelStream, Operation,
    RatioEvent, TokenCount, ToolAdmissionFailure, ToolCall, ToolClass, ToolCompletion,
    ToolDeliveryReceipt, ToolInvocation, ToolOutcome, ToolRun, ToolStartReceipt, ToolStartRequest,
    ToolTake, WallClock, bridge,
};
use crate::labels::Labels;
use crate::value::Value;

/// A reply to a request that offered no tools, refused when it carries tool calls
/// (`HOST_API_VERSION` 5): nothing could have offered the tools it names.
fn no_tool_calls(
    fut: HostFuture<Result<ModelResponse, HostError>>,
    builtin: &str,
) -> HostFuture<Result<ModelResponse, HostError>> {
    only_tool_calls(fut, builtin, crate::frame::ToolSet::none(), Vec::new())
}

fn async_dispatch_invocation(call: &ToolCall) -> ToolInvocation {
    let calls = Value::list(vec![call.clone().into_value()]).unwrap_or_default();
    ToolInvocation {
        tool: Arc::from("dispatch"),
        builtin: Arc::from("tools.dispatch"),
        args: vec![(Arc::from("calls"), calls)],
        secret: false,
        in_defer: false,
    }
}

fn admission_reason(error: HostError) -> Arc<str> {
    match error {
        HostError::Denied { message, .. } | HostError::Invalid { message } => Arc::from(message),
        _ => Arc::from("the call was refused by the Ratio guard"),
    }
}

fn preflight_async_calls(
    guard: &Guard,
    frame: &FrameCtx,
    calls: &[ToolCall],
) -> (Vec<u64>, Vec<ToolAdmissionFailure>) {
    let mut eligible = Vec::with_capacity(calls.len());
    let mut rejected = Vec::new();
    for (index, call) in calls.iter().enumerate() {
        let input_index = u64::try_from(index).unwrap_or(u64::MAX);
        let mut invocation = async_dispatch_invocation(call);
        match guard.check_tool(frame, &mut invocation) {
            Ok(()) => eligible.push(input_index),
            Err(error) => rejected.push(ToolAdmissionFailure {
                input_index,
                call_id: Arc::clone(&call.id),
                name: Arc::clone(&call.name),
                reason: admission_reason(error),
            }),
        }
    }
    (eligible, rejected)
}

fn merge_start_receipt(
    mut receipt: ToolStartReceipt,
    input_calls: &[ToolCall],
    eligible_indices: &[u64],
    mut preflight_rejected: Vec<ToolAdmissionFailure>,
    expected_run: Option<&ToolRun>,
) -> Result<ToolStartReceipt, HostError> {
    if expected_run.is_some_and(|run| run != &receipt.run) {
        return Err(HostError::Invalid {
            message: "an asynchronous start changed its existing run".to_owned(),
        });
    }
    let validate_identity = |index: u64, call_id: &str, name: &str| {
        let position = usize::try_from(index).map_err(|_| HostError::Invalid {
            message: "an asynchronous admission returned an invalid input index".to_owned(),
        })?;
        let call = input_calls
            .get(position)
            .ok_or_else(|| HostError::Invalid {
                message: "an asynchronous admission returned an out-of-range input index"
                    .to_owned(),
            })?;
        if &*call.id != call_id || &*call.name != name {
            return Err(HostError::Invalid {
                message: "an asynchronous admission changed a call's identity".to_owned(),
            });
        }
        if !eligible_indices.contains(&index) {
            return Err(HostError::Invalid {
                message: "an asynchronous host returned an outcome for a guard-refused call"
                    .to_owned(),
            });
        }
        Ok(position)
    };
    let mut accounted = vec![false; input_calls.len()];
    for failure in &preflight_rejected {
        let position = usize::try_from(failure.input_index).map_err(|_| HostError::Invalid {
            message: "a guard preflight returned an invalid input index".to_owned(),
        })?;
        let call = input_calls
            .get(position)
            .ok_or_else(|| HostError::Invalid {
                message: "a guard preflight returned an out-of-range input index".to_owned(),
            })?;
        if call.id != failure.call_id || call.name != failure.name || accounted[position] {
            return Err(HostError::Invalid {
                message: "a guard preflight changed or duplicated a call identity".to_owned(),
            });
        }
        accounted[position] = true;
    }
    for ticket in &mut receipt.accepted {
        if ticket.run != receipt.run {
            return Err(HostError::Invalid {
                message: "an asynchronous start returned a ticket for another run".to_owned(),
            });
        }
        let position = validate_identity(ticket.input_index, &ticket.call_id, &ticket.name)?;
        let slot = accounted
            .get_mut(position)
            .ok_or_else(|| HostError::Invalid {
                message: "an asynchronous admission returned an out-of-range input index"
                    .to_owned(),
            })?;
        if *slot {
            return Err(HostError::Invalid {
                message: "an asynchronous admission returned a duplicate call outcome".to_owned(),
            });
        }
        *slot = true;
    }
    for failure in &mut receipt.rejected {
        let position = validate_identity(failure.input_index, &failure.call_id, &failure.name)?;
        let slot = accounted
            .get_mut(position)
            .ok_or_else(|| HostError::Invalid {
                message: "an asynchronous admission returned an out-of-range input index"
                    .to_owned(),
            })?;
        if *slot {
            return Err(HostError::Invalid {
                message: "an asynchronous admission returned a duplicate call outcome".to_owned(),
            });
        }
        *slot = true;
    }
    if accounted.iter().any(|was_reported| !was_reported) {
        return Err(HostError::Invalid {
            message: "an asynchronous admission omitted one or more call outcomes".to_owned(),
        });
    }
    preflight_rejected.append(&mut receipt.rejected);
    preflight_rejected.sort_by_key(|failure| failure.input_index);
    receipt.accepted.sort_by_key(|ticket| ticket.input_index);
    receipt.rejected = preflight_rejected;
    Ok(receipt)
}

fn oversized_async_batch() -> HostFuture<Result<ToolStartReceipt, HostError>> {
    refused(HostError::Invalid {
        message: format!(
            "an asynchronous tool start may contain at most {MAX_ASYNC_TOOL_CALLS} calls"
        ),
    })
}

/// A reply to a request that offered the engine tools `offered` and the Ratio tools `ratio`
/// (R-HL/S1), refused when it carries a call to any other tool: what a model was not offered is
/// never dispatched, whatever else the frame's scope holds.
fn only_tool_calls(
    fut: HostFuture<Result<ModelResponse, HostError>>,
    builtin: &str,
    offered: crate::frame::ToolSet,
    ratio: Vec<Arc<str>>,
) -> HostFuture<Result<ModelResponse, HostError>> {
    let builtin = builtin.to_owned();
    Box::pin(async move {
        match fut.await {
            Ok(r)
                if r.tool_calls
                    .iter()
                    .any(|c| !ratio.contains(&c.name) && !offered.allows(&c.name)) =>
            {
                let what = match (offered.is_empty(), ratio.is_empty()) {
                    (true, true) => "offers no tools",
                    (true, false) => "offers only Ratio tools",
                    (false, _) => "offers only some tools",
                };
                Err(HostError::ModelFailed {
                    message: Labelled::new(
                        format!(
                            "a reply to `{builtin}`, which {what}, carries a call to a tool it \
                             did not offer"
                        ),
                        r.text.labels,
                    ),
                })
            }
            other => other,
        }
    })
}

/// The refusal of an operation `host` does not offer: a task-scope or culling built-in, or an
/// append carrying a section policy.
pub(crate) fn unoffered(host: &dyn Host, op: &Operation) -> Option<HostError> {
    let scoped = matches!(
        &*op.builtin,
        "context.scope_open"
            | "context.scope_close"
            | "context.recall"
            | "context.cull_candidates"
            | "context.cull"
    );
    if scoped && !host.offers_scoped_context() {
        return Some(HostError::unsupported(format!(
            "this host keeps no task scopes, so it has no `{}`",
            op.builtin
        )));
    }
    (ContextPolicy::from_operation(op).is_some() && !host.offers_context_policy())
        .then(|| HostError::unsupported("this host assembles no section policy (`context { … }`)"))
}

impl Host for Guard {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        if let Err(e) = self.check_model(&frame, &mut req) {
            return refused(e);
        }
        // A single request offers no tools: a reply with tool calls is refused.
        let name = req.builtin.to_string();
        let inner = Arc::clone(&self.inner);
        let answer = if req.rendered.has_images() {
            inner.generate_images(frame, cx, req)
        } else {
            inner.generate(frame, cx, req)
        };
        no_tool_calls(answer, &name)
    }

    fn generate_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.generate(frame, cx, req)
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        if let Err(e) = self.check_model(&frame, &mut req) {
            return Box::new(Refused(Some(e)));
        }
        let inner = Arc::clone(&self.inner);
        if req.rendered.has_images() {
            inner.stream_images(frame, cx, req)
        } else {
            inner.stream(frame, cx, req)
        }
    }

    fn stream_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        self.stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        if texts.iter().any(Labelled::is_labelled) && !self.is_local(&frame, model.as_ref()) {
            return refused(refusal("a hosted embedding model"));
        }
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        // A count of a secret reaches no further than a model call of it could: a hosted
        // model's count is refused, whoever asks (a program, or admission, which counts an
        // embedding's texts before the embedding itself is checked).
        if !self.is_local(&frame, Some(&model)) {
            let labelled = match &what {
                Countable::Text(t) => t.is_labelled(),
                Countable::Rendered(r) => !r.labels().is_empty(),
            };
            if labelled {
                return refused(refusal(&format!(
                    "a count for the hosted model `{}`",
                    model.0
                )));
            }
        }
        if !matches!(&what, Countable::Rendered(rendered) if rendered.has_images()) {
            return Arc::clone(&self.inner).count_tokens(frame, cx, model, what);
        }
        if let Err(e) = self.check_image_model(&frame, Some(&model)) {
            return refused(e);
        }
        let count = Arc::clone(&self.inner).count_image_tokens(frame, cx, model, what);
        Box::pin(async move {
            let count = count.await?;
            if count.method != CountMethod::Exact {
                return Err(HostError::unsupported(
                    "the host must count image input exactly",
                ));
            }
            Ok(count)
        })
    }

    fn count_image_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        self.count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn supports_images(&self, frame: &FrameCtx, model: &ModelRef) -> bool {
        self.inner.supports_images(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        if let Err(e) = self.check_tool(&frame, &mut call) {
            return refused(e);
        }
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
    }

    fn offers_typed_agent_reports(&self) -> bool {
        self.inner.offers_typed_agent_reports()
    }

    fn offers_scoped_context(&self) -> bool {
        self.inner.offers_scoped_context()
    }

    fn offers_context_policy(&self) -> bool {
        self.inner.offers_context_policy()
    }

    fn offers_async_tools(&self) -> bool {
        self.inner.offers_async_tools()
    }

    fn start_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        if !self.inner.offers_async_tools() {
            return refused(HostError::unsupported(
                "this host does not offer asynchronous tools",
            ));
        }
        // Reject oversized batches before running any per-call checks or host hooks. The host
        // still owns the aggregate active-call limit across existing runs.
        if request.calls.len() > MAX_ASYNC_TOOL_CALLS {
            return oversized_async_batch();
        }
        let (eligible_indices, preflight_rejected) =
            preflight_async_calls(&self, &frame, &request.calls);
        let input_calls = request.calls.clone();
        let request = ToolStartRequest {
            calls: request.calls,
            eligible_indices: eligible_indices.clone(),
        };
        let host = Arc::clone(&self.inner);
        Box::pin(async move {
            let receipt = host.start_tools(frame, cx, conv, request).await?;
            merge_start_receipt(
                receipt,
                &input_calls,
                &eligible_indices,
                preflight_rejected,
                None,
            )
        })
    }

    fn start_more_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        if !self.inner.offers_async_tools() {
            return refused(HostError::unsupported(
                "this host does not offer asynchronous tools",
            ));
        }
        if request.calls.len() > MAX_ASYNC_TOOL_CALLS {
            return oversized_async_batch();
        }
        let (eligible_indices, preflight_rejected) =
            preflight_async_calls(&self, &frame, &request.calls);
        let input_calls = request.calls.clone();
        let request = ToolStartRequest {
            calls: request.calls,
            eligible_indices: eligible_indices.clone(),
        };
        let expected_run = run.clone();
        let host = Arc::clone(&self.inner);
        Box::pin(async move {
            let receipt = host.start_more_tools(frame, cx, run, request).await?;
            merge_start_receipt(
                receipt,
                &input_calls,
                &eligible_indices,
                preflight_rejected,
                Some(&expected_run),
            )
        })
    }

    fn take_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
        after: u64,
        limit: usize,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        if !self.inner.offers_async_tools() {
            return refused(HostError::unsupported(
                "this host does not offer asynchronous tools",
            ));
        }
        Arc::clone(&self.inner).take_tools(frame, cx, run, after, limit)
    }

    fn await_tools_next(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
        after: u64,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        if !self.inner.offers_async_tools() {
            return refused(HostError::unsupported(
                "this host does not offer asynchronous tools",
            ));
        }
        Arc::clone(&self.inner).await_tools_next(frame, cx, run, after)
    }

    fn cancel_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        run: ToolRun,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        if !self.inner.offers_async_tools() {
            return refused(HostError::unsupported(
                "this host does not offer asynchronous tools",
            ));
        }
        Arc::clone(&self.inner).cancel_tools(frame, cx, run)
    }

    fn deliver_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        run: ToolRun,
        completions: Vec<ToolCompletion>,
    ) -> HostFuture<Result<ToolDeliveryReceipt, HostError>> {
        if !self.inner.offers_async_tools() {
            return refused(HostError::unsupported(
                "this host does not offer asynchronous tools",
            ));
        }
        Arc::clone(&self.inner).deliver_tools(frame, cx, conv, run, completions)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        let c = self.inner.tool_class(frame, tool);
        // A class that breaks the contract is treated as the unlisted one.
        if c.is_bounded() {
            c
        } else {
            ToolClass::UNLISTED
        }
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.inner.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.inner.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.inner.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.inner.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        mut req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        // A call on a labelled conversation is a sink as if its whole content were secret; a
        // conversation whose labels cannot be read counts as labelled.
        if let Err(e) = Guard::check_chat(&mut req) {
            return refused(e);
        }
        // The conversation the guard checks is the one the host is told: a `conv` among the
        // request's options must name exactly it (no other conversation can be resolved from
        // them; a value that is no conversation id is refused too).
        let mismatched = req
            .options
            .iter()
            .find(|(n, _)| &**n == "conv")
            .is_some_and(|(_, v)| v.as_int().and_then(|c| u64::try_from(c).ok()) != Some(conv.0));
        if mismatched {
            return refused(HostError::Invalid {
                message: format!(
                    "`{}` on a conversation its `conv` does not name",
                    req.builtin
                ),
            });
        }
        let conv_labelled = self
            .inner
            .conversation_labels(&frame, conv)
            .map_or(true, |l| !l.is_empty());
        req.secret |= conv_labelled || !frame.settings.model_labels().is_empty();
        if req.secret && !self.is_bound_local(&frame, &req.options, req.model.as_ref()) {
            return refused(refusal("a hosted model"));
        }
        let has_images = req.instructions.as_ref().is_some_and(|r| r.has_images());
        if has_images && let Err(e) = self.check_image_model(&frame, req.model.as_ref()) {
            return refused(e);
        }
        // A request that names the tools it offers (`model.chat_as`'s none, or a `model.chat`'s
        // `tools`) takes no tool calls but to those and to the Ratio tools it offers (R-HL/S1);
        // only a request that passes no `tools` offers the frame's whole scope.
        let offered = req.tools.clone();
        let ratio: Vec<Arc<str>> = req
            .ratio_tools
            .iter()
            .map(|t| Arc::clone(&t.name))
            .collect();
        let name = req.builtin.to_string();
        let inner = Arc::clone(&self.inner);
        let fut = if has_images {
            inner.chat_images(frame, cx, conv, req)
        } else {
            inner.chat(frame, cx, conv, req)
        };
        match offered {
            Some(offered) => only_tool_calls(fut, &name, offered, ratio),
            None => fut,
        }
    }

    fn chat_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.chat(frame, cx, conv, req)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        if !child.origin.fits(child.kind) {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!(
                    "the frame `{}` has an origin that does not fit its kind",
                    child.path
                ),
            });
        }
        if let Err(d) = check_within(&parent.scope, &child.scope, child.kind) {
            return Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: format!(
                    "the frame `{}` is wider than its caller in `{}`",
                    child.path,
                    d.name()
                ),
            });
        }
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if &*op.builtin == "tools.async_available" {
            return Box::pin(std::future::ready(Ok(Value::bool(
                self.inner.offers_async_tools(),
            ))));
        }
        if matches!(&*op.builtin, BEGIN | COMMIT) {
            return refused(HostError::Invalid {
                message: "refinement requires the dedicated host operation".to_owned(),
            });
        }
        if let Some(e) = self.refuse_script(&op.builtin, &cx.key) {
            return refused(e);
        }
        if let Err(e) = self.check_conversation_count(&frame, &op) {
            return refused(e);
        }
        if let Err(e) = Guard::check_operation(&mut op) {
            return refused(e);
        }
        // Refused here, not before the host call, so the tape records it like any answer.
        if let Some(e) = unoffered(&*self.inner, &op) {
            return refused(e);
        }
        // What the person is shown (`session.ask`'s questions) shows no secret to the host.
        if bridge::from_user(&op.builtin) {
            op.args = op
                .args
                .iter()
                .map(|(n, v)| (Arc::clone(n), redact(v)))
                .collect();
        }
        Arc::clone(&self.inner).operate(frame, cx, op)
    }

    fn operate_refinement(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        mut op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if !matches!(&*op.builtin, BEGIN | COMMIT) {
            return refused(HostError::Invalid {
                message: "invalid refinement operation".to_owned(),
            });
        }
        if let Err(error) = Guard::check_refinement(&frame, &mut op) {
            return refused(error);
        }
        Arc::clone(&self.inner).operate_refinement(frame, cx, op)
    }

    fn refinement_snapshot(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<Arc<Snapshot>, HostError> {
        if &*op.builtin != BEGIN {
            return Err(HostError::Invalid {
                message: "snapshot evidence requires a refinement begin operation".to_owned(),
            });
        }
        let mut op = op.clone();
        Guard::check_refinement(frame, &mut op)?;
        refinement::receipt_token(receipt).map_err(|message| HostError::Invalid { message })?;
        self.inner.refinement_snapshot(frame, key, &op, receipt)
    }

    fn verify_refinement_commit(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<(), HostError> {
        if &*op.builtin != COMMIT {
            return Err(HostError::Invalid {
                message: "commit evidence requires a refinement commit operation".to_owned(),
            });
        }
        let mut op = op.clone();
        Guard::check_refinement(frame, &mut op)?;
        refinement::receipt_token(receipt).map_err(|message| HostError::Invalid { message })?;
        self.inner
            .verify_refinement_commit(frame, key, &op, receipt)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        if let Some(d) = &req.detail
            && let Err(e) = no_prompts("session.request_approval", [("detail", d)])
        {
            return refused(e);
        }
        Arc::clone(&self.inner).approve(frame, cx, Guard::redact_approval(req))
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> WallClock {
        self.inner.wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, mut event: RatioEvent) -> Result<(), HostError> {
        Guard::check_event(&mut event)?;
        self.inner.emit(frame, event)
    }
}
