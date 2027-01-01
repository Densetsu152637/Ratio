//! A deterministic asynchronous-tools host for the public evaluation tests.

use std::collections::{HashMap, HashSet, VecDeque};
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
    owner: Arc<str>,
    completions: Vec<(u64, ToolCompletion)>,
    next_completion_seq: u64,
    outstanding: HashMap<u64, ToolCallState>,
    next_ordinal: u64,
    cancelled: bool,
}

struct ToolCallState {
    ticket: ToolTicket,
    call: ToolCall,
    class: ToolClass,
    capacity_exempt: bool,
}

struct QueuedCall {
    owner: Arc<str>,
    run: ToolRun,
    call: ToolCallState,
}

#[derive(Default)]
struct AsyncState {
    next_run: u64,
    next_owner: u64,
    runs: HashMap<String, RunState>,
    starts: Vec<StartObservation>,
    held: HashSet<String>,
    rejected: HashMap<String, String>,
    classes: HashMap<String, ToolClass>,
    waiters: HashMap<String, Vec<Waker>>,
    await_wakes: usize,
    cancellations: Vec<CancellationObservation>,
    delivered: HashMap<(String, u64), ToolCompletion>,
    deliveries: Vec<ToolDeliveryReceipt>,
    queued: VecDeque<QueuedCall>,
}

const SESSION_ACTIVE_EFFECT_CAPACITY: usize = 256;

/// Scripted model replies plus an in-memory implementation of the asynchronous tool contract.
pub struct AsyncHost {
    inner: Arc<ScriptedHost>,
    state: Arc<Mutex<AsyncState>>,
    owner: Arc<str>,
}

impl std::fmt::Debug for AsyncHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AsyncHost")
    }
}

impl AsyncHost {
    #[must_use]
    pub fn new() -> Arc<Self> {
        let mut state = AsyncState::default();
        state.next_owner = 2;
        Arc::new(Self {
            inner: Arc::new(ScriptedHost::new("root", Scope::session())),
            state: Arc::new(Mutex::new(state)),
            owner: Arc::from("owner-1"),
        })
    }

    /// Creates another owning agent over the same host runtime and active-call ledger.
    pub fn new_owner(self: &Arc<Self>) -> Arc<Self> {
        let owner = {
            let mut state = lock(&self.state);
            let owner = state.next_owner;
            state.next_owner += 1;
            Arc::from(format!("owner-{owner}"))
        };
        Arc::new(Self {
            inner: Arc::clone(&self.inner),
            state: Arc::clone(&self.state),
            owner,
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
        let Some(run) = state.runs.get_mut(&*ticket.run.id) else {
            return false;
        };
        if run.owner != self.owner
            || run
                .outstanding
                .get(&ticket.ordinal)
                .map_or(true, |call| call.ticket != *ticket)
        {
            return false;
        }
        let Some(call) = run.outstanding.remove(&ticket.ordinal) else {
            return false;
        };
        state.held.remove(&*ticket.call_id);
        let run_id = ticket.run.id.to_string();
        let run = state
            .runs
            .get_mut(&run_id)
            .expect("run remains in the ledger");
        append_completion(run, completion(&call.call, call.ticket));
        promote_queued(&mut state);
        let waiters = state.waiters.remove(&run_id).unwrap_or_default();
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
            .filter(|state| state.owner == self.owner)
            .map_or_else(Vec::new, |state| {
                state
                    .completions
                    .iter()
                    .map(|(_, completion)| completion.clone())
                    .collect()
            })
    }

    pub fn await_wake_count(&self) -> usize {
        lock(&self.state).await_wakes
    }

    /// Number of active, capacity-counted effects across all owners on this session.
    pub fn active_count(&self) -> usize {
        active_count(&lock(&self.state))
    }

    /// Number of accepted effects waiting for shared session capacity.
    pub fn queued_count(&self) -> usize {
        lock(&self.state).queued.len()
    }

    pub fn cancellations(&self) -> Vec<CancellationObservation> {
        lock(&self.state).cancellations.clone()
    }

    pub fn deliveries(&self) -> Vec<ToolDeliveryReceipt> {
        lock(&self.state).deliveries.clone()
    }

    fn start_batch(
        &self,
        run: Option<ToolRun>,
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
        if let Some(run) = &run {
            let Some(existing) = state.runs.get(&*run.id) else {
                return Err(unknown_run());
            };
            if existing.owner != self.owner {
                return Err(unknown_run());
            }
            if existing.cancelled {
                return Err(HostError::Invalid {
                    message: "async tool run is already closed".to_owned(),
                });
            }
        }
        let rejected_by_tool = state.rejected.clone();
        let configured_classes = state.classes.clone();
        let held_ids = state.held.clone();
        let run = match run {
            Some(run) => run,
            None => {
                state.next_run += 1;
                ToolRun {
                    id: Arc::from(format!("run-{}", state.next_run)),
                }
            }
        };
        let default_run = ToolRun {
            id: Arc::clone(&run.id),
        };
        state
            .runs
            .entry(run.id.to_string())
            .or_insert_with(|| RunState {
                owner: Arc::clone(&self.owner),
                ..RunState::default()
            });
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
            let ordinal = {
                let run_state = state.runs.get_mut(&*run.id).expect("run was inserted");
                run_state.next_ordinal += 1;
                run_state.next_ordinal
            };
            let ticket = ToolTicket {
                run: ToolRun {
                    id: Arc::clone(&run.id),
                },
                ordinal,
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
                capacity_exempt: capacity_exempt(&ticket.name),
            };
            if held
                && !call_state.capacity_exempt
                && active_count(&state) >= SESSION_ACTIVE_EFFECT_CAPACITY
            {
                state.queued.push_back(QueuedCall {
                    owner: Arc::clone(&self.owner),
                    run: default_run.clone(),
                    call: call_state,
                });
            } else if held {
                state
                    .runs
                    .get_mut(&*run.id)
                    .expect("run was inserted")
                    .outstanding
                    .insert(ticket.ordinal, call_state);
            } else {
                immediate.push(call_state);
            }
            accepted.push(ticket);
        }
        let had_immediate = !immediate.is_empty();
        let run_state = state.runs.get_mut(&*run.id).expect("run was inserted");
        for call in immediate {
            append_completion(run_state, completion(&call.call, call.ticket));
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
        let waiters = if had_immediate {
            state
                .waiters
                .remove(&run.id.to_string())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        state.await_wakes += waiters.len();
        let receipt = ToolStartReceipt {
            run: default_run,
            accepted,
            rejected,
        };
        drop(state);
        for waiter in waiters {
            waiter.wake();
        }
        Ok(receipt)
    }

    fn take(&self, run: &ToolRun, after: u64, limit: usize) -> Result<ToolTake, HostError> {
        let state = lock(&self.state);
        let run_state = owned_run(&state, &self.owner, run)?;
        Ok(take_page(run_state, after, limit))
    }

    fn cancel(&self, run: &ToolRun) -> Result<(ToolTake, Vec<Waker>), HostError> {
        let mut state = lock(&self.state);
        let run_state = owned_run_mut(&mut state, &self.owner, run)?;
        run_state.cancelled = true;
        let outstanding = std::mem::take(&mut run_state.outstanding);
        let mut aborted = Vec::new();
        let mut draining = Vec::new();
        for (ordinal, call) in outstanding {
            if call.class.class == ratio_eval::host::CancelClass::Abort {
                aborted.push(call.ticket.clone());
                append_completion(
                    run_state,
                    ToolCompletion {
                        ticket: call.ticket.clone(),
                        result: ToolResult {
                            call_id: Arc::clone(&call.ticket.call_id),
                            name: Arc::clone(&call.ticket.name),
                            outcome: CallOutcome::Failed,
                            text: Labelled::plain("cancelled before completion".to_owned()),
                        },
                    },
                );
            } else {
                draining.push(call.ticket.clone());
                run_state.outstanding.insert(ordinal, call);
            }
        }
        let mut kept = VecDeque::with_capacity(state.queued.len());
        while let Some(queued) = state.queued.pop_front() {
            if queued.owner == self.owner && queued.run == *run {
                aborted.push(queued.call.ticket.clone());
                let run_state = state
                    .runs
                    .get_mut(&*run.id)
                    .expect("owned run remains recorded");
                append_completion(run_state, cancelled_completion(queued.call.ticket));
            } else {
                kept.push_back(queued);
            }
        }
        state.queued = kept;
        state.cancellations.push(CancellationObservation {
            run: run.clone(),
            aborted: aborted.clone(),
            draining,
        });
        promote_queued(&mut state);
        let waiters = if !aborted.is_empty() {
            state
                .waiters
                .remove(&run.id.to_string())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        state.await_wakes += waiters.len();
        let run_state = state
            .runs
            .get(&*run.id)
            .expect("owned run remains recorded");
        let take = take_page(run_state, 0, MAX_ASYNC_TOOL_CALLS);
        drop(state);
        Ok((take, waiters))
    }

    fn deliver(
        &self,
        run: &ToolRun,
        completions: Vec<ToolCompletion>,
    ) -> Result<ToolDeliveryReceipt, HostError> {
        let mut state = lock(&self.state);
        owned_run(&state, &self.owner, run)?;
        let mut delivered = 0_u64;
        let mut duplicate = 0_u64;
        let mut rejected = Vec::new();
        for (index, completion) in completions.into_iter().enumerate() {
            let input_index = u64::try_from(index).unwrap_or(u64::MAX);
            let matches_recorded = completion.ticket.run == *run
                && owned_run(&state, &self.owner, run)?
                    .completions
                    .iter()
                    .any(|(_, recorded)| recorded == &completion);
            if !matches_recorded {
                rejected.push(delivery_rejection(
                    input_index,
                    &completion,
                    "completion does not match a recorded terminal result",
                ));
                continue;
            }
            let key = (run.id.to_string(), completion.ticket.ordinal);
            match state.delivered.get(&key) {
                Some(recorded) if recorded == &completion => duplicate += 1,
                Some(_) => rejected.push(delivery_rejection(
                    input_index,
                    &completion,
                    "completion changed after acknowledgement",
                )),
                None => {
                    state.delivered.insert(key, completion);
                    delivered += 1;
                }
            }
        }
        let receipt = ToolDeliveryReceipt {
            delivered,
            duplicate,
            rejected,
        };
        state.deliveries.push(receipt.clone());
        Ok(receipt)
    }
}

fn unknown_run() -> HostError {
    HostError::Invalid {
        message: "async tool run is unknown, stale, or belongs to another owner".to_owned(),
    }
}

fn owned_run<'a>(
    state: &'a AsyncState,
    owner: &str,
    run: &ToolRun,
) -> Result<&'a RunState, HostError> {
    state
        .runs
        .get(&*run.id)
        .filter(|recorded| &*recorded.owner == owner)
        .ok_or_else(unknown_run)
}

fn owned_run_mut<'a>(
    state: &'a mut AsyncState,
    owner: &str,
    run: &ToolRun,
) -> Result<&'a mut RunState, HostError> {
    state
        .runs
        .get_mut(&*run.id)
        .filter(|recorded| &*recorded.owner == owner)
        .ok_or_else(unknown_run)
}

fn append_completion(run: &mut RunState, completion: ToolCompletion) {
    run.next_completion_seq += 1;
    run.completions.push((run.next_completion_seq, completion));
}

fn active_count(state: &AsyncState) -> usize {
    state
        .runs
        .values()
        .flat_map(|run| run.outstanding.values())
        .filter(|call| !call.capacity_exempt)
        .count()
}

fn capacity_exempt(name: &str) -> bool {
    matches!(name, "agents.spawn_as" | "agents.join_as")
}

fn promote_queued(state: &mut AsyncState) {
    while active_count(state) < SESSION_ACTIVE_EFFECT_CAPACITY {
        let Some(queued) = state.queued.pop_front() else {
            break;
        };
        let Some(run) = state.runs.get_mut(&*queued.run.id) else {
            continue;
        };
        if run.owner != queued.owner || run.cancelled {
            append_completion(run, cancelled_completion(queued.call.ticket));
            continue;
        }
        run.outstanding
            .insert(queued.call.ticket.ordinal, queued.call);
    }
}

fn cancelled_completion(ticket: ToolTicket) -> ToolCompletion {
    ToolCompletion {
        result: ToolResult {
            call_id: Arc::clone(&ticket.call_id),
            name: Arc::clone(&ticket.name),
            outcome: CallOutcome::Failed,
            text: Labelled::plain("cancelled before completion".to_owned()),
        },
        ticket,
    }
}

fn take_page(run: &RunState, after: u64, limit: usize) -> ToolTake {
    let sequenced = run
        .completions
        .iter()
        .filter(|(sequence, _)| *sequence > after)
        .take(limit)
        .collect::<Vec<_>>();
    let completions = sequenced
        .iter()
        .map(|(_, completion)| (*completion).clone())
        .collect();
    let cursor = sequenced.last().map_or(after, |(sequence, _)| **sequence);
    ToolTake {
        completions,
        cursor,
        closed: run.cancelled && run.outstanding.is_empty(),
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

fn delivery_rejection(
    input_index: u64,
    completion: &ToolCompletion,
    reason: &str,
) -> ToolAdmissionFailure {
    ToolAdmissionFailure {
        input_index,
        call_id: Arc::clone(&completion.ticket.call_id),
        name: Arc::clone(&completion.ticket.name),
        reason: Arc::from(reason),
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
        let receipt = self.start_batch(None, request, false, &frame);
        Box::pin(async move { receipt })
    }

    fn start_more_tools(
        self: Arc<Self>,
        frame: FrameCtx,
        _: EffectCtx,
        run: ToolRun,
        request: ToolStartRequest,
    ) -> HostFuture<Result<ToolStartReceipt, HostError>> {
        let receipt = self.start_batch(Some(run), request, true, &frame);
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
        Box::pin(async move { take })
    }

    fn await_tools_next(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        run: ToolRun,
        after: u64,
    ) -> HostFuture<Result<ToolTake, HostError>> {
        Box::pin(std::future::poll_fn(move |cx: &mut Context<'_>| {
            let mut state = lock(&self.state);
            let run_state = match owned_run(&state, &self.owner, &run) {
                Ok(run_state) => run_state,
                Err(error) => return Poll::Ready(Err(error)),
            };
            let take = take_page(run_state, after, MAX_ASYNC_TOOL_CALLS);
            if !take.completions.is_empty() || take.closed {
                return Poll::Ready(Ok(take));
            }
            let waiters = state.waiters.entry(run.id.to_string()).or_default();
            if !waiters.iter().any(|waiter| waiter.will_wake(cx.waker())) {
                waiters.push(cx.waker().clone());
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
        let result = self.cancel(&run);
        let result = result.map(|(take, waiters)| {
            for waiter in waiters {
                waiter.wake();
            }
            take
        });
        Box::pin(async move { result })
    }

    fn deliver_tools(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        run: ToolRun,
        completions: Vec<ToolCompletion>,
    ) -> HostFuture<Result<ToolDeliveryReceipt, HostError>> {
        let receipt = self.deliver(&run, completions);
        Box::pin(async move { receipt })
    }
}
