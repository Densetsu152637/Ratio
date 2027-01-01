//! A deterministic asynchronous-tools host for the public evaluation tests.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Instant;

use ratio_eval::frame::{FrameCtx, FrameOrigin, Scope};
use ratio_eval::host::{
    ApprovalRequest, CallOutcome, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx,
    Host, HostError, HostFuture, Labelled, MAX_ASYNC_TOOL_CALLS, ModelCard, ModelRef, ModelRequest,
    ModelResponse, ModelStream, Operation, RatioEvent, TokenCount, ToolAdmissionFailure, ToolCall,
    ToolClass, ToolCompletion, ToolDeliveryReceipt, ToolInvocation, ToolOutcome, ToolResult,
    ToolRun, ToolStartReceipt, ToolStartRequest, ToolTake, ToolTicket, WallClock,
};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::{Prepared, Value};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartObservation {
    pub run: ToolRun,
    pub call_ids: Vec<Arc<str>>,
    pub ordinals: Vec<u64>,
    pub accepted: Vec<ToolTicket>,
    pub rejected: Vec<ToolAdmissionFailure>,
    pub more: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancellationObservation {
    pub run: ToolRun,
    pub aborted: Vec<ToolTicket>,
    pub draining: Vec<ToolTicket>,
}

#[derive(Default)]
struct RunState {
    completions: Vec<ToolCompletion>,
    outstanding: HashMap<u64, ToolCallState>,
    next_ordinal: u64,
    cancelled: bool,
}

struct ToolCallState {
    ticket: ToolTicket,
    call: ToolCall,
    class: ToolClass,
}

#[derive(Default)]
struct AsyncState {
    next_run: u64,
    runs: HashMap<String, RunState>,
    starts: Vec<StartObservation>,
    held: HashSet<String>,
    rejected: HashMap<String, String>,
    classes: HashMap<String, ToolClass>,
    waiters: Vec<Waker>,
    await_wakes: usize,
    cancellations: Vec<CancellationObservation>,
    delivered: HashSet<(String, u64)>,
    deliveries: Vec<ToolDeliveryReceipt>,
}

/// Scripted model replies plus an in-memory implementation of the asynchronous tool contract.
pub struct AsyncHost {
    inner: Arc<ScriptedHost>,
    state: Arc<Mutex<AsyncState>>,
}

impl std::fmt::Debug for AsyncHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AsyncHost")
    }
}

impl AsyncHost {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(ScriptedHost::new("root", Scope::session())),
            state: Arc::new(Mutex::new(AsyncState::default())),
        })
    }

    /// Loads the prepared program and returns this host for the normal evaluation API.
    pub fn host_for(self: &Arc<Self>, program: &Prepared) -> Arc<Self> {
        self.inner.load(program);
        Arc::clone(self)
    }

    /// The inner scripted host, for model replies and ordinary host setup.
    pub fn scripted(&self) -> &ScriptedHost {
        &self.inner
    }

    pub fn start_entry(&self, entry: FrameOrigin) {
        self.inner.start_entry(entry);
    }

    /// Holds future accepted calls with this provider id until [`Self::release`].
    pub fn hold(&self, call_id: &str) {
        lock(&self.state).held.insert(call_id.to_owned());
    }

    /// Refuses calls to this tool during admission, without creating a terminal result.
    pub fn reject(&self, tool: &str, reason: &str) {
        lock(&self.state)
            .rejected
            .insert(tool.to_owned(), reason.to_owned());
    }

    /// Sets the cancellation class used for future accepted calls.
    pub fn set_class(&self, tool: &str, class: ToolClass) {
        lock(&self.state).classes.insert(tool.to_owned(), class);
    }

    /// Completes a held ticket and wakes each currently waiting `await_tools_next` caller.
    pub fn release(&self, ticket: &ToolTicket) -> bool {
        let mut state = lock(&self.state);
        let Some(call) = state
            .runs
            .get_mut(&*ticket.run.id)
            .and_then(|run| run.outstanding.remove(&ticket.ordinal))
        else {
            return false;
        };
        state.held.remove(&*ticket.call_id);
        if let Some(run) = state.runs.get_mut(&*ticket.run.id) {
            run.completions.push(completion(&call.call, call.ticket));
        }
        let waiters = std::mem::take(&mut state.waiters);
        state.await_wakes += waiters.len();
        drop(state);
        for waiter in waiters {
            waiter.wake();
        }
        true
    }

    pub fn starts(&self) -> Vec<StartObservation> {
        lock(&self.state).starts.clone()
    }

    pub fn ready(&self, run: &ToolRun) -> Vec<ToolCompletion> {
        lock(&self.state)
            .runs
            .get(&*run.id)
            .map_or_else(Vec::new, |state| state.completions.clone())
    }

    pub fn await_wake_count(&self) -> usize {
        lock(&self.state).await_wakes
    }

    pub fn cancellations(&self) -> Vec<CancellationObservation> {
        lock(&self.state).cancellations.clone()
    }

    pub fn deliveries(&self) -> Vec<ToolDeliveryReceipt> {
        lock(&self.state).deliveries.clone()
    }

    fn start_batch(
        &self,
        run: ToolRun,
        request: ToolStartRequest,
        more: bool,
        frame: &FrameCtx,
    ) -> Result<ToolStartReceipt, HostError> {
        let mut eligible = HashSet::with_capacity(request.eligible_indices.len());
        for &input_index in &request.eligible_indices {
            let position = usize::try_from(input_index).map_err(|_| HostError::Invalid {
                message: "async tool eligible index is out of range".to_owned(),
            })?;
            if position >= request.calls.len() {
                return Err(HostError::Invalid {
                    message: "async tool eligible index is out of range".to_owned(),
                });
            }
            if !eligible.insert(input_index) {
                return Err(HostError::Invalid {
                    message: "async tool eligible index is duplicated".to_owned(),
                });
            }
        }
        let mut state = lock(&self.state);
        let rejected_by_tool = state.rejected.clone();
        let configured_classes = state.classes.clone();
        let held_ids = state.held.clone();
        let active = state
            .runs
            .values()
            .map(|run| run.outstanding.len())
            .sum::<usize>();
        let requested = request
            .calls
            .iter()
            .enumerate()
            .filter(|(input_index, call)| {
                eligible.contains(&u64::try_from(*input_index).unwrap_or(u64::MAX))
                    && !rejected_by_tool.contains_key(&*call.name)
            })
            .count();
        if active + requested > MAX_ASYNC_TOOL_CALLS {
            return Err(HostError::RateLimited {
                message: format!(
                    "async tool capacity exceeded: {active} active and {requested} requested"
                ),
            });
        }
        let default_run = ToolRun {
            id: Arc::clone(&run.id),
        };
        let run_state = state.runs.entry(run.id.to_string()).or_default();
        let mut accepted = Vec::new();
        let mut rejected = Vec::new();
        let mut immediate = Vec::new();
        let mut ids = Vec::new();
        let mut ordinals = Vec::new();
        for (input_index, call) in request.calls.into_iter().enumerate() {
            let input_index = u64::try_from(input_index).unwrap_or(u64::MAX);
            if !eligible.contains(&input_index) {
                continue;
            }
            if let Some(reason) = rejected_by_tool.get(&*call.name) {
                rejected.push(ToolAdmissionFailure {
                    input_index,
                    call_id: Arc::clone(&call.id),
                    name: Arc::clone(&call.name),
                    reason: Arc::from(reason.as_str()),
                });
                continue;
            }
            run_state.next_ordinal += 1;
            let ticket = ToolTicket {
                run: ToolRun {
                    id: Arc::clone(&run.id),
                },
                ordinal: run_state.next_ordinal,
                input_index,
                call_id: Arc::clone(&call.id),
                name: Arc::clone(&call.name),
            };
            ids.push(Arc::clone(&call.id));
            ordinals.push(ticket.ordinal);
            let class = configured_classes
                .get(&*call.name)
                .copied()
                .unwrap_or_else(|| self.inner.tool_class(frame, &call.name));
            let held = held_ids.contains(&*call.id);
            let call_state = ToolCallState {
                ticket: ticket.clone(),
                call,
                class,
            };
            if held {
                run_state.outstanding.insert(ticket.ordinal, call_state);
            } else {
                immediate.push(call_state);
            }
            accepted.push(ticket);
        }
        for call in immediate {
            run_state
                .completions
                .push(completion(&call.call, call.ticket));
        }
        let observation = StartObservation {
            run: default_run.clone(),
            call_ids: ids,
            ordinals,
            accepted: accepted.clone(),
            rejected: rejected.clone(),
            more,
        };
        state.starts.push(observation);
        Ok(ToolStartReceipt {
            run: default_run,
            accepted,
            rejected,
        })
    }

    fn take(&self, run: &ToolRun, after: u64, limit: usize) -> ToolTake {
        let state = lock(&self.state);
        let Some(run_state) = state.runs.get(&*run.id) else {
            return ToolTake {
                completions: Vec::new(),
                cursor: after,
                closed: false,
            };
        };
        let mut completions = run_state
            .completions
            .iter()
            .filter(|completion| completion.ticket.ordinal > after)
            .take(limit)
            .cloned()
            .collect::<Vec<_>>();
        completions.sort_by_key(|item| item.ticket.ordinal);
        let cursor = completions.last().map_or(after, |item| item.ticket.ordinal);
        ToolTake {
            completions,
            cursor,
            closed: run_state.cancelled && run_state.outstanding.is_empty(),
        }
    }
}

fn completion(call: &ToolCall, ticket: ToolTicket) -> ToolCompletion {
    ToolCompletion {
        result: ToolResult {
            call_id: Arc::clone(&call.id),
            name: Arc::clone(&call.name),
            outcome: CallOutcome::Ok,
            text: Labelled::plain(format!("{} completed", call.name)),
        },
        ticket,
    }
}

impl Host for AsyncHost {
    fn generate_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.inner.clone().generate_images(frame, cx, req)
    }
    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        self.inner.clone().stream(frame, cx, req)
    }
    fn stream_images(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        self.inner.clone().stream_images(frame, cx, req)
    }
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.inner.clone().generate(frame, cx, req)
    }
    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        self.inner.clone().embed(frame, cx, texts, model)
    }
    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        self.inner.clone().count_tokens(frame, cx, model, what)
    }
    fn count_image_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        self.inner
            .clone()
            .count_image_tokens(frame, cx, model, what)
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
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.inner.clone().call_tool(frame, cx, call)
    }
    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.inner.tool_class(frame, tool)
    }
    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }
    fn source_labels(
        &self,
        frame: &FrameCtx,
        builtin: &str,
        args: &[(Arc<str>, Value)],
    ) -> ratio_eval::Labels {
        self.inner.source_labels(frame, builtin, args)
    }
    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.inner.conversation(frame, which)
    }
    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.inner.conversation_digest(frame, conv)
    }
    fn conversation_labels(
        &self,
        frame: &FrameCtx,
        conv: ConvId,
    ) -> Result<ratio_eval::Labels, HostError> {
        self.inner.conversation_labels(frame, conv)
    }
    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.inner.clone().chat(frame, cx, conv, req)
    }
    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.inner.open_frame(parent, child)
    }
    fn close_frame(&self, frame: &FrameCtx, outcome: ratio_eval::host::FrameOutcome) {
        self.inner.close_frame(frame, outcome)
    }
    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        self.inner.clone().operate(frame, cx, op)
    }
    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        self.inner.clone().approve(frame, cx, req)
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
    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.inner.emit(frame, event)
    }

    fn offers_async_tools(&self) -> bool {
        true
    }
    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
    }
    fn offers_typed_agent_reports(&self) -> bool {
        self.inner.offers_typed_agent_reports()
    }
    fn offers_context_policy(&self) -> bool {
        self.inner.offers_context_policy()
    }
    fn offers_scoped_context(&self) -> bool {
        self.inner.offers_scoped_context()
    }

    fn start_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        let mut state = lock(&self.state);
        state.next_run += 1;
        let run = ToolRun {
            id: Arc::from(format!("run-{}", state.next_run)),
        };
        drop(state);
        let receipt = self.start_batch(run, request, false, &frame);
        Box::pin(async move { receipt })
    }

    fn start_more_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        _: EffectCtx,
        run: ToolRun,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        let receipt = self.start_batch(run, request, true, &frame);
        Box::pin(async move { receipt })
    }

    fn take_tools(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        run: ToolRun,
        after: u64,
        limit: usize,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        let take = self.take(&run, after, limit);
        Box::pin(async move { Ok(take) })
    }

    fn await_tools_next(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        run: ToolRun,
        after: u64,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        Box::pin(std::future::poll_fn(move |cx: &mut Context<'_>| {
            let take = self.take(&run, after, 128);
            if !take.completions.is_empty() || take.closed {
                return Poll::Ready(Ok(take));
            }
            let mut state = lock(&self.state);
            if !state
                .waiters
                .iter()
                .any(|waiter| waiter.will_wake(cx.waker()))
            {
                state.waiters.push(cx.waker().clone());
            }
            Poll::Pending
        }))
    }

    fn cancel_tools(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        run: ToolRun,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        let mut state = lock(&self.state);
        let mut observation = CancellationObservation {
            run: run.clone(),
            aborted: Vec::new(),
            draining: Vec::new(),
        };
        if let Some(run_state) = state.runs.get_mut(&*run.id) {
            run_state.cancelled = true;
            let outstanding = std::mem::take(&mut run_state.outstanding);
            for (ordinal, call) in outstanding {
                if call.class.class == ratio_eval::host::CancelClass::Abort {
                    observation.aborted.push(call.ticket);
                } else {
                    observation.draining.push(call.ticket.clone());
                    run_state.outstanding.insert(ordinal, call);
                }
            }
        }
        state.cancellations.push(observation);
        drop(state);
        let take = self.take(&run, 0, 128);
        Box::pin(async move { Ok(take) })
    }

    fn deliver_tools(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        run: ToolRun,
        completions: Vec<ToolCompletion>,
    ) -> HostFuture<Result<ToolDeliveryReceipt, HostError>> {
        let mut state = lock(&self.state);
        let mut delivered = 0_u64;
        let mut duplicate = 0_u64;
        let mut rejected = Vec::new();
        for (input_index, completion) in completions.into_iter().enumerate() {
            if completion.ticket.run != run {
                rejected.push(ToolAdmissionFailure {
                    input_index: u64::try_from(input_index).unwrap_or(u64::MAX),
                    call_id: Arc::clone(&completion.ticket.call_id),
                    name: Arc::clone(&completion.ticket.name),
                    reason: Arc::from("completion ticket belongs to a different run"),
                });
                continue;
            }
            let key = (run.id.to_string(), completion.ticket.ordinal);
            if state.delivered.insert(key) {
                delivered += 1;
            } else {
                duplicate += 1;
            }
        }
        let receipt = ToolDeliveryReceipt {
            delivered,
            duplicate,
            rejected,
        };
        state.deliveries.push(receipt.clone());
        Box::pin(async move { Ok(receipt) })
    }
}
