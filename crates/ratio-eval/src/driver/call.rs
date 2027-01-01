//! Starting a host call: the guard's screen, the checks made before admission, the count of a
//! model call's input, and the host future the call becomes.

use std::sync::Arc;
use std::task::{Context, Poll};

use ratio_ir::Loc;

use super::Blocked::{Refusal, Wait};
use super::admission::AdmittedReservations;
use super::refinement;
use super::{
    Answer, InFlight, Pending, Scheduler, State, TaskId, answer, embed_calls, embed_input,
    embeddings_value, is_compaction, model_ref, rated_value, requires_schema,
};
use crate::error::RtError;
use crate::frame::{Amounts, FrameCtx, Reservation};
use crate::host::bridge::{self, Call};
use crate::host::{
    CancelClass, ChatRequest, ConvId, Countable, EffectCtx, EffectKey, Guard, Host, HostError,
    HostFuture, MAX_DRAIN, MAX_TOOL_COMPLETION_PAGE, ModelRequest, ToolCall, ToolClass,
    ToolCompletion, ToolInvocation,
    ToolRun, ToolStartRequest, Usage,
};
use crate::machine::{CancelToken, EffectRequest};
use crate::tape::Event;
use crate::value::Value;

mod agents;

fn async_tool_builtin(name: &str) -> bool {
    matches!(
        name,
        "tools.start"
            | "tools.start_more"
            | "tools.take"
            | "tools.await_next"
            | "tools.cancel"
            | "tools.deliver"
    )
}

fn op_arg(op: &crate::host::Operation, name: &str) -> Result<Value, HostError> {
    op.args
        .iter()
        .find(|(key, _)| &**key == name)
        .map(|(_, value)| value.clone())
        .ok_or_else(|| HostError::Invalid {
            message: format!("`{}` has no `{name}`", op.builtin),
        })
}

fn op_calls(op: &crate::host::Operation, field: &str) -> Result<Vec<ToolCall>, HostError> {
    let value = op_arg(op, field)?;
    let elements = value.elements().ok_or_else(|| HostError::Invalid {
        message: format!("`{field}` is not a list"),
    })?;
    elements
        .iter()
        .map(|value| {
            let args = vec![(Arc::from("call"), value.clone())];
            ToolInvocation {
                tool: Arc::from(""),
                builtin: Arc::from("tools.dispatch"),
                args,
                secret: false,
                in_defer: false,
            }
            .tool_calls()
            .map(|mut calls| calls.remove(0))
        })
        .collect()
}

fn async_tool_conv(op: &crate::host::Operation) -> Result<ConvId, HostError> {
    let value = op_arg(op, "conv")?;
    let value = value.as_int().ok_or_else(|| HostError::Invalid {
        message: "`conv` is not an integer".to_owned(),
    })?;
    u64::try_from(value)
        .map(ConvId)
        .map_err(|_| HostError::Invalid {
            message: "`conv` is negative".to_owned(),
        })
}

fn async_tool_run(op: &crate::host::Operation) -> Result<ToolRun, HostError> {
    ToolRun::from_value(&op_arg(op, "run")?)
}

fn async_tool_after(op: &crate::host::Operation) -> Result<u64, HostError> {
    let value = op_arg(op, "after")?;
    let value = value.as_int().ok_or_else(|| HostError::Invalid {
        message: "`after` is not an integer".to_owned(),
    })?;
    u64::try_from(value).map_err(|_| HostError::Invalid {
        message: "`after` is negative".to_owned(),
    })
}

fn async_tool_limit(op: &crate::host::Operation) -> usize {
    op.args
        .iter()
        .find(|(key, _)| &**key == "limit")
        .and_then(|(_, value)| value.as_int())
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(MAX_TOOL_COMPLETION_PAGE)
}

fn async_tool_start(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    let conv = async_tool_conv(op)?;
    let calls = op_calls(op, "calls")?;
    let eligible_indices = (0..calls.len()).map(|index| index as u64).collect();
    let request = ToolStartRequest {
        calls,
        eligible_indices,
    };
    Ok(answer(
        host.start_tools(frame, cx, conv, request),
        |receipt| (receipt.into_value(), Amounts::default()),
    ))
}

fn async_tool_start_more(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    let run = async_tool_run(op)?;
    let calls = op_calls(op, "deferred")?;
    let eligible_indices = (0..calls.len()).map(|index| index as u64).collect();
    let request = ToolStartRequest {
        calls,
        eligible_indices,
    };
    Ok(answer(
        host.start_more_tools(frame, cx, run, request),
        |receipt| (receipt.into_value(), Amounts::default()),
    ))
}

fn async_tool_take(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    let run = async_tool_run(op)?;
    let after = async_tool_after(op)?;
    Ok(answer(
        host.take_tools(frame, cx, run, after, async_tool_limit(op)),
        |take| (take.into_value(), Amounts::default()),
    ))
}

fn async_tool_await_next(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    let run = async_tool_run(op)?;
    let after = async_tool_after(op)?;
    Ok(answer(
        host.await_tools_next(frame, cx, run, after),
        |take| (take.into_value(), Amounts::default()),
    ))
}

fn async_tool_cancel(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    let run = async_tool_run(op)?;
    Ok(answer(host.cancel_tools(frame, cx, run), |take| {
        (take.into_value(), Amounts::default())
    }))
}

fn async_tool_deliver(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: &crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    let conv = async_tool_conv(op)?;
    let run = async_tool_run(op)?;
    let completions = op_arg(op, "completions")?
        .elements()
        .ok_or_else(|| HostError::Invalid {
            message: "`completions` is not a list".to_owned(),
        })?
        .iter()
        .map(ToolCompletion::from_value)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(answer(
        host.deliver_tools(frame, cx, conv, run, completions),
        |receipt| (receipt.into_value(), Amounts::default()),
    ))
}

fn async_tool_future(
    host: Arc<Guard>,
    frame: FrameCtx,
    cx: EffectCtx,
    op: crate::host::Operation,
) -> Result<HostFuture<Answer>, HostError> {
    match &*op.builtin {
        "tools.start" => async_tool_start(host, frame, cx, &op),
        "tools.start_more" => async_tool_start_more(host, frame, cx, &op),
        "tools.take" => async_tool_take(host, frame, cx, &op),
        "tools.await_next" => async_tool_await_next(host, frame, cx, &op),
        "tools.cancel" => async_tool_cancel(host, frame, cx, &op),
        "tools.deliver" => async_tool_deliver(host, frame, cx, &op),
        _ => unreachable!(),
    }
}

/// A call after the guard's screen: it goes on, or is already settled without a host.
enum Screened {
    Go(Call),
    Done(Result<Value, HostError>),
}

/// A call that has been admitted, ready to go to the host.
struct Admitted {
    key: EffectKey,
    call: Call,
    reservations: Vec<Reservation>,
    /// The input tokens counted for it (0 when it was not counted).
    input: u64,
    input_bearing: bool,
}

/// A model call's input, counted for admission.
enum Counted {
    /// The input tokens (none for a call that is not counted, or counted by the recording).
    Known(Option<u64>),
    /// The tokenizer failed before the call could be admitted.
    Failed(HostError),
    /// The host has not counted yet.
    Pending(HostFuture<Result<crate::host::TokenCount, HostError>>),
}

/// What a model reply used: its tokens, cost and the one model call.
pub(super) fn usage_charge(usage: Usage) -> Amounts {
    Amounts {
        tokens: usage.input_tokens.saturating_add(usage.output_tokens),
        cost: usage.cost,
        model_calls: 1,
        ..Amounts::default()
    }
}

impl Scheduler {
    pub(super) fn effect(&mut self, id: TaskId, mut req: EffectRequest, cx: &mut Context<'_>) {
        self.tasks[id].state = State::Ready;
        if self.replay_agent_refusal(id, &req) {
            return;
        }
        let discarded_answer = if self.replay_due(id).is_some() {
            // Cancellation can skip the host future that would normally verify this answer.
            let locked = req
                .model
                .as_ref()
                .is_some_and(|model| model.refinement_digest.is_some());
            if (locked || refinement::is_operation(&req.builtin))
                && let Some(tape) = &self.tape
                && let Err(message) = tape.verify_cancelled_refinement(&req)
            {
                self.abort = Some(self.diverged(id, &message, req.loc));
                return;
            }
            let (open, discarded_answer) = self
                .tape
                .as_ref()
                .filter(|tape| tape.resuming())
                .map_or((false, false), |tape| {
                    let key = req.key().to_string();
                    (tape.prefix_is_open(&key), tape.prefix_has_entry(&key))
                });
            if !open && !discarded_answer {
                self.deliver_cancelled_call(id, &req);
                return;
            }
            discarded_answer
        } else {
            false
        };
        // A once-per-site warning is made once per evaluation; a repeat answers `()`.
        if req.model.as_ref().is_some_and(|m| m.once) && !self.warned.insert(req.site) {
            self.resume(id, Ok(Value::unit()));
            return;
        }
        if &*req.builtin == "meta.setting" && !self.setting_request(id, &mut req) {
            return;
        }
        // `@one_of(id, path, query)`, repeated for arguments that are given but `none`.
        if &*req.builtin == "context.recall"
            && req
                .args
                .iter()
                .take(3)
                .all(|a| a.as_ref().is_none_or(Value::is_none))
        {
            let e = HostError::Invalid {
                message: "`context.recall` needs one of `id`, `path` or `query`".to_owned(),
            };
            let e = self.rt(id, e, req.loc);
            self.resume(id, Err(e));
            return;
        }
        if req.builtin.starts_with("commitments.")
            && !refinement::is_operation(&req.builtin)
            && !self.commitments_request(id, &mut req)
        {
            return;
        }
        if crate::context_policy::applies(&req.builtin) && !self.policy_request(id, &mut req) {
            return;
        }
        if discarded_answer {
            // Validate the prepared request and account for any recorded agent start
            // before taking the recorded cancellation.
            self.deliver_cancelled_call(id, &req);
            return;
        }
        let call = bridge::classify(&req);
        if matches!(call, Call::StreamNext | Call::StreamCancel) {
            self.stream_control(id, &call, req.loc);
            return;
        }
        self.start_classified(id, req, call, cx);
    }

    fn start_classified(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        call: Call,
        cx: &mut Context<'_>,
    ) {
        let class = bridge::class_of(&*self.host, &req.frame, &call);
        // A later drain-class call waits behind the fence before it starts (except in
        // `defer` blocks, and `tools.command_stop`).
        let exempt = req.in_defer || &*req.builtin == "tools.command_stop";
        if class.class == CancelClass::Drain
            && !exempt
            && matches!(call, Call::Tool(..) | Call::Op(_))
            && self.fence.total() > 0
        {
            self.tasks[id].state = State::Waiting(Box::new(Pending {
                req,
                call,
                class,
                epoch: None,
                input: None,
                count: None,
            }));
            return;
        }
        self.start_call(id, req, call, class, cx, None);
    }

    /// Prepares a `meta.setting` request (chapter 06, `meta`): the key is checked, the call
    /// site's package is added as the operation's `package` argument, and an authored package
    /// is answered `none` here, so the host is never asked and no trusted text from a setting
    /// reaches code a model wrote. Returns whether the request goes on to the host; when it
    /// does not, the branch has been resumed with the answer or the error.
    fn setting_request(&mut self, id: TaskId, req: &mut EffectRequest) -> bool {
        let loc = req.loc;
        let valid = req
            .args
            .first()
            .and_then(Option::as_ref)
            .and_then(Value::as_text)
            .is_some_and(ratio_check::is_setting_key);
        if !valid {
            let e = HostError::Invalid {
                message: format!(
                    "`meta.setting`'s key must be an identifier of ASCII letters, digits and `_`, 1 to {} characters",
                    ratio_check::SETTING_KEY_MAX
                ),
            };
            let e = self.rt(id, e, loc);
            self.resume(id, Err(e));
            return false;
        }
        // A call site in no module of the program, or in an authored one, reads nothing.
        let package = self.machine_of(0).prepared().call_site_package(loc);
        if let Some((package, false)) = package {
            req.args.truncate(1);
            req.args.push(Some(Value::text(&package)));
            true
        } else {
            self.resume(id, Ok(Value::none()));
            false
        }
    }

    /// Prepares a `commitments` request (chapter 06, `commitments`; R-HL/S8): its key targets
    /// are derived into keys and checked against the frame's `sees` and `commitments`, and the
    /// derived keys, writable keys, enum names and taint are added. Returns whether the request
    /// goes on to the host; when it does not, the branch has been resumed with the error.
    fn commitments_request(&mut self, id: TaskId, req: &mut EffectRequest) -> bool {
        let caps = req.frame.scope.commitments.clone();
        let prepared = self.machine_of(id).prepared();
        match crate::commitments::prepare(prepared, &caps, &req.builtin, &mut req.args) {
            Ok(()) => true,
            Err(refused) => {
                let loc = req.loc;
                let e = self.rt(id, refused.into_host_error(), loc);
                self.resume(id, Err(e));
                false
            }
        }
    }

    /// Adds an entry's section policy to an append (chapter 04, "Section policies"): a request
    /// without a policy goes on unchanged. The host guard refuses one for a host that assembles
    /// none, so a policy is not silently ignored. Returns whether the request goes on to the host.
    fn policy_request(&mut self, id: TaskId, req: &mut EffectRequest) -> bool {
        let Some(sections) = req.frame.settings.sections.clone() else {
            return true;
        };
        let loc = req.loc;
        let caps = req.frame.scope.commitments.clone();
        let prepared = self.machine_of(id).prepared();
        let Err(refused) =
            crate::context_policy::prepare(prepared, &caps, &sections, &mut req.args)
        else {
            return true;
        };
        let refused = refused.into_host_error();
        let e = self.rt(id, refused, loc);
        self.resume(id, Err(e));
        false
    }

    /// A host's answer as it is taped and used, live or from a tape: what the engine checks
    /// before either. `live`: the answer is not one read from a tape. `Err`: the evaluation may
    /// not continue past it.
    pub(super) fn checked_answer(
        &self,
        id: TaskId,
        req: &EffectRequest,
        answer: Result<Value, HostError>,
        live: bool,
    ) -> Result<Result<Value, HostError>, String> {
        match &*req.builtin {
            "meta.setting" => Ok(Self::bounded_setting(answer)),
            "meta.harness" => self.machine_of(id).prepared().harness_answer(
                req.loc.module,
                req.site.1,
                answer,
                live,
            ),
            _ => Ok(answer),
        }
    }

    /// A host's answer to `meta.setting`, bounded (chapter 06): `none` or text of at most
    /// [`ratio_check::SETTING_VALUE_MAX`] bytes. Applied to a live answer and to one taken from
    /// a tape, before either is recorded or used, so no host and no crafted tape can hand the
    /// program anything else, or more.
    pub(super) fn bounded_setting(r: Result<Value, HostError>) -> Result<Value, HostError> {
        let v = r?;
        if v.is_none() {
            return Ok(v);
        }
        match v.as_text() {
            Some(t) if t.len() <= ratio_check::SETTING_VALUE_MAX => Ok(v),
            Some(t) => Err(HostError::Invalid {
                message: format!(
                    "a setting of {} bytes is longer than the {} the engine accepts",
                    t.len(),
                    ratio_check::SETTING_VALUE_MAX
                ),
            }),
            None => Err(HostError::Invalid {
                message: "a host answered `meta.setting` with something other than text or none"
                    .to_owned(),
            }),
        }
    }

    /// Admits and starts a host call. Every call goes through the guard's `Host`
    /// implementation (the guard checks it here first too, so a refused secret never reaches
    /// admission).
    pub(super) fn start_call(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        call: Call,
        class: ToolClass,
        cx: &mut Context<'_>,
        input: Option<u64>,
    ) {
        self.tasks[id].state = State::Ready;
        let key = req.key();
        let frame = req.frame.clone();
        let loc = req.loc;
        let input_bearing = call.input_bearing();
        let mut call = match self.screen(id, &frame, call) {
            Screened::Go(call) => call,
            Screened::Done(r) => {
                self.withdraw_resume_reissue(&req);
                return self.answer_now(id, loc, r);
            }
        };
        let locked = match &call {
            Call::Model(m) if refinement::locked(m) => {
                if let Some(error) = self.locked_model_refusal(id, &req, m) {
                    self.withdraw_resume_reissue(&req);
                    return self.resume(id, Err(error));
                }
                true
            }
            _ => false,
        };
        if input.is_none() {
            if let Some(e) = self.decoding_refusal(id, &key, &frame, &call, loc) {
                self.withdraw_resume_reissue(&req);
                return self.resume(id, Err(e));
            }
            if let Some(e) = self.watch_refusal(id, &key, &frame, &call, loc) {
                self.withdraw_resume_reissue(&req);
                return self.resume(id, Err(e));
            }
            if !locked && !self.replaying() {
                self.warn_thinking_cap(&frame, &call, &key);
            }
        }
        let input = match self.count_input(cx, &frame, &call, input) {
            Counted::Known(input) => input,
            Counted::Failed(error) => {
                self.withdraw_resume_reissue(&req);
                return self.answer_now(id, loc, Err(error));
            }
            Counted::Pending(count) => {
                self.tasks[id].state = State::Waiting(Box::new(Pending {
                    req,
                    call,
                    class,
                    epoch: None,
                    input: None,
                    count: Some(count),
                }));
                return;
            }
        };
        if let Err(error) = self.agent_admission(id, &key, &frame, &call, loc) {
            self.withdraw_resume_reissue(&req);
            return self.resume(id, Err(error));
        }
        let cap = req.model.as_ref().and_then(|m| m.cap.clone());
        let admitted = self.admission(
            id,
            &key,
            &frame,
            &mut call,
            input.unwrap_or(0),
            cap.as_deref(),
        );
        let reservations = match admitted {
            Ok(AdmittedReservations::Ready(reservations)) => reservations,
            Ok(AdmittedReservations::Interrupted(reservations)) => {
                return self.park_replayed_open(id, req, call, reservations);
            }
            Err(Wait(epoch)) => {
                return self.wait_for_admission(id, req, call, class, cx, (epoch, input));
            }
            Err(Refusal(e)) => {
                self.finish_refused_reissue(&req, &e, id);
                return self.resume(id, Err(e));
            }
        };
        let admitted = Admitted {
            key,
            call,
            reservations,
            input: input.unwrap_or(0),
            input_bearing,
        };
        if self.resuming() {
            self.route_resumed_call(id, req, class, admitted, cx);
        } else {
            self.launch(id, req, class, admitted, cx);
        }
    }

    fn route_resumed_call(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        class: ToolClass,
        admitted: Admitted,
        cx: &mut Context<'_>,
    ) {
        let tape = self.tape.as_ref().expect("resume has a tape");
        let key = admitted.key.to_string();
        let answered = tape.prefix_has_entry(&key);
        if answered
            && admitted.reservations.is_empty()
            && let Some(event) = crate::tape::issue_event(&admitted.key, &admitted.call)
            && !tape.consume_prefix_event(&event)
        {
            for reservation in &admitted.reservations {
                let _ = req.frame.ledgers.cancel(reservation);
            }
            let error = self.diverged(id, &format!("the tape's issue of `{key}` differs"), req.loc);
            self.resume(id, Err(error));
            return;
        }
        if answered {
            self.launch(id, req, class, admitted, cx);
        } else {
            self.park_call_for_resume(id, req);
        }
    }

    fn park_replayed_open(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        call: Call,
        reservations: Vec<(String, Reservation)>,
    ) {
        let tape = self.tape.as_ref().expect("an open prefix call has a tape");
        let key = req.key();
        // An earlier attempt may have an Issue even when the current one never reached
        // the host (the cut fell between recording Reissue and the fresh Issue).
        let matched_issue = crate::tape::issue_event(&key, &call)
            .is_some_and(|event| tape.consume_prefix_event(&event));
        if !matched_issue && tape.prefix_open_issued(&key.to_string()).is_some() {
            for (_, reservation) in reservations {
                let _ = req.frame.ledgers.cancel(&reservation);
            }
            let error = self.diverged(id, &format!("the tape's issue of `{key}` differs"), req.loc);
            self.resume(id, Err(error));
            return;
        }
        let cancellation = self.replay_due(id);
        self.park_open_for_resume(id, req, call, reservations);
        if let Some(scope) = cancellation {
            self.recover_reached_resume_cancellation(id, scope);
        }
    }

    /// Resume a parked admission. The request has already passed effect preparation.
    pub(super) fn restart_parked_call(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        cx: &mut Context<'_>,
    ) {
        let call = bridge::classify(&req);
        self.start_classified(id, req, call, cx);
    }

    /// Sends an admitted call to the host: a stream opens its own way, any other call becomes
    /// a future the scheduler polls.
    fn launch(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        class: ToolClass,
        a: Admitted,
        cx: &mut Context<'_>,
    ) {
        // For a call with no admission, attempt its write-ahead entry before dispatch.
        // Private refinement checks whether the recorder could retain that entry.
        // An admitted operation (a compaction, a safe point) has its `admit` line instead: a
        // tape refuses a call that is both admitted and issued.
        if !self.resuming()
            && a.reservations.is_empty()
            && let Some(ev) = crate::tape::issue_event(&a.key, &a.call)
        {
            self.record(ev);
        }
        if !self.reissuing.is_empty() {
            self.reissuing.remove(&a.key.to_string());
        }
        let token = CancelToken::new();
        let ecx = EffectCtx {
            key: a.key,
            cancel: token.clone(),
            deadline: self.deadline(id),
            compactor: crate::host::CompactorMeter::default(),
        };
        let compactor = ecx.compactor.clone();
        let call = match a.call {
            Call::Stream(m) => {
                return self.start_stream(id, req, m, a.reservations, ecx, a.input);
            }
            call => call,
        };
        let frame = req.frame.clone();
        let Some(fut) = self.host_future(&req, call, frame, ecx, a.input) else {
            return;
        };
        // A drain call is bound by the scheduler too: failed at its declared bound.
        let bound = (class.class == CancelClass::Drain).then(|| {
            let max = class.max_running.unwrap_or(MAX_DRAIN).min(MAX_DRAIN);
            self.bound_timer(max)
        });
        let ledgers = req.frame.ledgers.clone();
        let flight = Box::new(InFlight {
            fut,
            req,
            class,
            token,
            ledgers,
            reservations: a.reservations,
            bound,
            cancelling: None,
            input_bearing: a.input_bearing,
            compactor,
        });
        self.first_poll(id, flight, cx);
    }

    /// Answers the branch with the result of a call settled without a host, mapping a failure
    /// to the branch's error.
    fn answer_now(&mut self, id: TaskId, loc: Loc, r: Result<Value, HostError>) {
        let r = r.map_err(|e| self.rt(id, e, loc));
        self.resume(id, r);
    }

    /// Output-only effects are checked by the guard and emitted (suppressed in replay), and
    /// a built-in the table does not know reaches no host; any other call goes on, as the
    /// guard passed it.
    fn screen(&mut self, id: TaskId, frame: &FrameCtx, call: Call) -> Screened {
        match call {
            Call::Event(mut ev) if self.resuming() => {
                let result = Guard::check_event(&mut ev)
                    .and_then(|()| self.hold_resume_output(id, frame, ev));
                Screened::Done(result.map(|()| Value::unit()))
            }
            Call::Event(ev) => Screened::Done(self.emit_event(frame, ev).map(|()| Value::unit())),
            Call::Unknown(b) => Screened::Done(Err(HostError::unsupported(format!(
                "`{b}` reaches no host: the guard has no rule for it"
            )))),
            call => match self.guard(frame, call) {
                Ok(call) => Screened::Go(call),
                Err(e) => Screened::Done(Err(e)),
            },
        }
    }

    /// Refuse an image request before counting input or reserving budget if its model has no
    /// image binding. The guard also checks at dispatch, including calls made outside this path.
    fn check_image_binding(&self, frame: &FrameCtx, call: &Call) -> Result<(), HostError> {
        let model = match call {
            Call::Model(m) | Call::Stream(m) if m.rendered.has_images() => m.model.clone(),
            Call::Count(model, Countable::Rendered(r)) if r.has_images() => model.clone(),
            Call::Chat(_, c) if c.instructions.as_ref().is_some_and(|r| r.has_images()) => {
                model_ref(call)
            }
            _ => return Ok(()),
        };
        if !self.host.supports_images(frame, &model) {
            return Err(HostError::unsupported(format!(
                "the model `{}` has no image binding",
                model.0
            )));
        }
        Ok(())
    }

    pub(super) fn emit_event(
        &self,
        frame: &FrameCtx,
        mut ev: crate::host::RatioEvent,
    ) -> Result<(), HostError> {
        Guard::check_event(&mut ev)?;
        if let Some(t) = &self.tape {
            t.output(&ev);
        }
        self.host.emit(frame, ev)
    }

    /// `decoding: constrained` on a card that cannot enforce a schema is refused before
    /// anything is counted, admitted or sent, live and in replay alike. A replay of a
    /// call the tape admitted checks the recorded card against the live one at admission
    /// (a difference is `Replay`), and the recorded card here: a tape that admits a
    /// constrained call on a card enforcing no schema is a divergence, never accepted.
    fn decoding_refusal(
        &self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        call: &Call,
        loc: Loc,
    ) -> Option<RtError> {
        let recorded = self
            .tape
            .as_ref()
            .filter(|t| t.replaying())
            .and_then(|t| t.admitted_card(&key.to_string()));
        match recorded {
            Some(card) => (requires_schema(call).is_some()
                && card.structured == crate::frame::Structured::None)
                .then(|| {
                    self.diverged(
                        id,
                        &format!(
                            "the tape admits a constrained call on a card that enforces no \
                             schema at `{key}`"
                        ),
                        loc,
                    )
                }),
            None => self
                .decoding_check(frame, call)
                .err()
                .map(|e| self.rt(id, e, loc)),
        }
    }

    /// A live model call's input is counted first (the host's tokenizer may be async); a
    /// replay takes the recorded admission instead. Admission's own count has no effect
    /// context: it is the call's, never recorded (slice D).
    fn count_input(
        &self,
        cx: &mut Context<'_>,
        frame: &FrameCtx,
        call: &Call,
        input: Option<u64>,
    ) -> Counted {
        let what = match (call, input) {
            (Call::Model(m) | Call::Stream(m), None) => {
                Countable::Rendered(Arc::clone(&m.rendered))
            }
            // An embedding's input is its texts.
            (Call::Embed(texts, _), None) => Countable::Text(embed_input(texts)),
            _ => return Counted::Known(input),
        };
        if self.replaying() {
            return Counted::Known(input);
        }
        let mut count =
            Arc::clone(&self.host).count_tokens(frame.clone(), None, model_ref(call), what);
        match count.as_mut().poll(cx) {
            Poll::Ready(Ok(n)) => Counted::Known(Some(n.tokens)),
            Poll::Ready(Err(e)) => Counted::Failed(e),
            Poll::Pending => Counted::Pending(count),
        }
    }

    /// A call below the reply floor while reservations are held waits for a release; one
    /// released meanwhile tries again at once.
    fn wait_for_admission(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        call: Call,
        class: ToolClass,
        cx: &mut Context<'_>,
        (epoch, input): (u64, Option<u64>),
    ) {
        let frame = req.frame.clone();
        self.record(Event::Wait {
            key: req.key().to_string(),
        });
        if frame.ledgers.register_waker(epoch, cx.waker()) {
            self.tasks[id].state = State::Waiting(Box::new(Pending {
                req,
                call,
                class,
                epoch: Some((frame.ledgers.clone(), epoch)),
                input,
                count: None,
            }));
        } else {
            // Released meanwhile: try again at once.
            self.start_call(id, req, call, class, cx, input);
        }
    }

    /// The host's future for a call, its answer converted for the machine. A call that makes
    /// none (a stream, which has its own start, and the calls that never reach a host) has none.
    fn host_future(
        &self,
        req: &EffectRequest,
        call: Call,
        frame: FrameCtx,
        ecx: EffectCtx,
        input: u64,
    ) -> Option<HostFuture<Answer>> {
        if let Some(refusal) = self.private_launch_refusal(&call) {
            return Some(Box::pin(std::future::ready(refusal)));
        }
        let host = Arc::clone(&self.host);
        Some(match call {
            Call::Tool(t, n) => answer(host.call_tool(frame, ecx, t), move |o| {
                (
                    o.value,
                    Amounts {
                        tool_calls: n,
                        ..Amounts::default()
                    },
                )
            }),
            Call::Model(m) => self.model_future(req, host, frame, ecx, m),
            Call::Embed(texts, model) => {
                // An embedding of a secret is secret.
                let labels = texts
                    .iter()
                    .fold(crate::labels::Labels::NONE, |l, t| l | t.labels);
                // Each of its calls is charged its share of the counted input.
                let share = input.div_ceil(embed_calls(texts.len()));
                answer(host.embed(frame, ecx, texts, model), move |vs| {
                    let v = embeddings_value(&vs).with_labels(labels);
                    let actual = Amounts {
                        tokens: share,
                        model_calls: 1,
                        ..Amounts::default()
                    };
                    (v, actual)
                })
            }
            // A program's count (slice D): an input-bearing effect, admitted as nothing.
            Call::Count(model, what) => {
                answer(host.count_tokens(frame, Some(ecx), model, what), |c| {
                    (bridge::count_value(c), Amounts::default())
                })
            }
            Call::Chat(conv, c) => Self::chat_future(host, frame, ecx, conv, c),
            Call::Approve(a) => self.resume_approval(req).unwrap_or_else(|| {
                answer(host.approve(frame, ecx, a), |b| {
                    (Value::bool(b), Amounts::default())
                })
            }),
            Call::Op(o) if &*o.builtin == "agents.reports_available" && !self.replaying() => {
                let supported = host.offers_typed_agent_reports();
                Box::pin(async move {
                    Answer {
                        result: Ok(Value::bool(supported)),
                        actual: Amounts::default(),
                    }
                })
            }
            Call::Op(o) if async_tool_builtin(&o.builtin) => {
                match async_tool_future(host, frame, ecx, o) {
                    Ok(future) => future,
                    Err(error) => Box::pin(async move {
                        Answer {
                            result: Err(error),
                            actual: Amounts::default(),
                        }
                    }),
                }
            }
            Call::Op(o) if refinement::is_operation(&o.builtin) => {
                answer(host.operate_refinement(frame, ecx, o), |v| {
                    (v, Amounts::default())
                })
            }
            Call::Op(o) => {
                // A compaction is charged at least the model call it was admitted for. What the
                // compactor really used is reported through `EffectCtx::compactor` and
                // counted when the call completes, as for any call that compacts.
                let charge = Amounts {
                    model_calls: u64::from(is_compaction(&o)),
                    ..Amounts::default()
                };
                answer(host.operate(frame, ecx, o), move |v| (v, charge))
            }
            Call::Stream(_)
            | Call::Event(_)
            | Call::Unknown(_)
            | Call::StreamNext
            | Call::StreamCancel => return None,
        })
    }

    /// A `model.generate` call: a rated call's answer carries its usage and resolved model.
    fn model_future(
        &self,
        req: &EffectRequest,
        host: Arc<Guard>,
        frame: FrameCtx,
        ecx: EffectCtx,
        m: ModelRequest,
    ) -> HostFuture<Answer> {
        if refinement::locked(&m) {
            return refinement::locked_model_future(&host, frame, ecx, m);
        }
        let rated = req.model.as_ref().is_some_and(|s| s.rated).then(|| {
            match self.host.resolve_model(&frame, &m.model) {
                Ok(card) => card.name,
                Err(_) => Arc::clone(&m.model.0),
            }
        });
        // In replay, the resolved model must be the one the tape recorded.
        let check = rated.as_ref().and_then(|_| {
            self.tape
                .clone()
                .filter(|t| t.replaying())
                .map(|t| (t, ecx.key.to_string()))
        });
        let watched = m.loop_watch.is_some();
        answer(host.generate(frame, ecx, m), move |mut r| {
            // A loop signal no request asked for is not the program's to see.
            if !watched {
                r.loop_signal = None;
            }
            let mut v = bridge::response_value(&r);
            if let Some(model) = &rated {
                if let Some((t, k)) = &check {
                    let _ = t.check_rated_model(k, model);
                }
                v = rated_value(v, &r, model);
            }
            (v, usage_charge(r.usage))
        })
    }

    /// A `model.chat` or `model.chat_as` call on a conversation.
    fn chat_future(
        host: Arc<Guard>,
        frame: FrameCtx,
        ecx: EffectCtx,
        conv: ConvId,
        c: ChatRequest,
    ) -> HostFuture<Answer> {
        let plain_chat = &*c.builtin == "model.chat";
        let model = c
            .model
            .as_ref()
            .map_or_else(String::new, |m| m.0.to_string());
        answer(host.chat(frame, ecx, conv, c), move |r| {
            // `model.chat_as`'s reply carries the mechanism that enforced its schema;
            // `model.chat` records the host's reply facts (the program's `ModelReply`
            // is built from them in `effect_done`, live and in replay alike).
            let v = if plain_chat {
                bridge::chat_tape_value(&r, &model)
            } else if r.constrained.is_some() {
                bridge::response_value(&r)
            } else {
                Value::text(&r.text.value).with_labels(r.text.labels)
            };
            (v, usage_charge(r.usage))
        })
    }

    /// A first poll: an answer already there resumes the branch at once.
    fn first_poll(&mut self, id: TaskId, mut f: Box<InFlight>, cx: &mut Context<'_>) {
        match f.fut.as_mut().poll(cx) {
            Poll::Ready(a) => self.effect_done(id, &f, a),
            Poll::Pending => self.tasks[id].state = State::Effect(f),
        }
    }

    /// A request with a hard thinking cap (`thinking.budget_tokens`, host API 6) to a model whose
    /// card says its backend cannot enforce one: the cap is advisory there, and a `log.warn`
    /// event names the model once per call site. The call is sent as it was.
    fn warn_thinking_cap(&mut self, frame: &FrameCtx, call: &Call, key: &EffectKey) {
        let cap = match call {
            Call::Model(m) | Call::Stream(m) => m.thinking_cap,
            Call::Chat(_, c) => c.thinking_cap,
            _ => None,
        };
        let Some(cap) = cap else {
            return;
        };
        let model = model_ref(call);
        let Ok(card) = self.host.resolve_model(frame, &model) else {
            return;
        };
        if card.card.thinking_cap || !self.cap_warned.insert(key.site) {
            return;
        }
        let message = format!(
            "`thinking.budget_tokens` ({cap}) is advisory: the backend of the model `{}` cannot enforce a thinking cap",
            model.0
        );
        let ev = crate::host::RatioEvent {
            builtin: Arc::from("log.warn"),
            key: key.clone(),
            args: vec![(Arc::from("message"), Value::text(&message))],
            secret: false,
        };
        if let Some(t) = &self.tape {
            t.output(&ev);
        }
        let _ = self.host.emit(frame, ev);
    }

    /// A watched request (`model.generate_watched`, host API 12) to a model whose card says its
    /// backend does not stream reasoning is `Unsupported`, before anything is admitted or sent,
    /// and a `log.warn` event names the model once per call site. A replay of an admitted call
    /// takes the recorded answer.
    fn watch_refusal(
        &mut self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        call: &Call,
        loc: Loc,
    ) -> Option<RtError> {
        let Call::Model(m) = call else {
            return None;
        };
        m.loop_watch?;
        let admitted = self
            .tape
            .as_ref()
            .filter(|t| t.replaying())
            .is_some_and(|t| t.admitted_card(&key.to_string()).is_some());
        if admitted {
            return None;
        }
        // Admission resolves the model again and reports the error.
        let card = self.host.resolve_model(frame, &m.model).ok()?;
        if card.card.reasoning_stream {
            return None;
        }
        let message = format!(
            "`model.generate_watched` needs a backend that streams reasoning, and that of the \
             model `{}` does not",
            m.model.0
        );
        if self.watch_warned.insert(key.site) && !self.replaying() {
            let ev = crate::host::RatioEvent {
                builtin: Arc::from("log.warn"),
                key: key.clone(),
                args: vec![(Arc::from("message"), Value::text(&message))],
                secret: false,
            };
            if let Some(t) = &self.tape {
                t.output(&ev);
            }
            let _ = self.host.emit(frame, ev);
        }
        Some(self.rt(id, HostError::unsupported(message), loc))
    }

    /// A request that requires its schema enforced (`decoding: constrained`) on a model
    /// whose card says the backend can enforce none is `Unsupported`, before anything is
    /// admitted or sent.
    fn decoding_check(&self, frame: &FrameCtx, call: &Call) -> Result<(), HostError> {
        let Some(model) = requires_schema(call) else {
            return Ok(());
        };
        let card = self.host.resolve_model(frame, model)?;
        if card.card.structured == crate::frame::Structured::None {
            return Err(HostError::unsupported(format!(
                "`decoding: constrained` needs a backend that enforces a schema, and the model \
                 `{}` enforces none (its card's `structured` is `none`)",
                model.0
            )));
        }
        Ok(())
    }

    fn guard(&self, frame: &FrameCtx, call: Call) -> Result<Call, HostError> {
        let call = match call {
            Call::Tool(mut t, n) => {
                self.host.check_tool(frame, &mut t)?;
                Call::Tool(t, n)
            }
            Call::Model(mut m) => {
                self.host.check_model(frame, &mut m)?;
                Call::Model(m)
            }
            Call::Stream(mut m) => {
                self.host.check_model(frame, &mut m)?;
                Call::Stream(m)
            }
            Call::Op(mut o) => {
                Guard::check_operation(&mut o)?;
                if refinement::is_operation(&o.builtin) {
                    refinement::check_capabilities(frame, &o)?;
                }
                Call::Op(o)
            }
            c => c,
        };
        self.check_image_binding(frame, &call)?;
        Ok(call)
    }
}
