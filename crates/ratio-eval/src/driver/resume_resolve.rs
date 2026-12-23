//! Settles calls left open by the cut once the replay barrier has switched to live.

use super::refinement;
use super::resume_reissue::complete_interrupted_holds;
use super::{DeferredSuspension, Scheduler, TaskId, is_safe_point, model_floor, rated_value};
use crate::frame::Reservation;
use crate::host::bridge::{self, Call};
use crate::host::{CancelClass, Host, HostError, Labelled, ToolInvocation};
use crate::machine::EffectRequest;
use crate::tape::{Event, Resolution, Resolver, Tape};
use crate::value::Value;

enum Recovery {
    Answer(Result<Value, HostError>),
    Reissue,
    Fail,
}

/// A recorded cancellation already delivered during prefix replay, with its holds still
/// outstanding until the continuation can write to the tape.
pub(super) struct CancelledOpen {
    order: Vec<u32>,
    request: EffectRequest,
    reservations: Vec<(String, Reservation)>,
    recorded_failure: Option<HostError>,
}

impl Scheduler {
    /// Detach an open attempt at a cancellation point that the scheduler matched against
    /// the prefix. The caller can then let the machine unwind and consume later events.
    /// The attempt's holds remain outstanding until the switch is committed.
    pub(super) fn detach_cancelled_resume_call(
        &mut self,
        id: TaskId,
        _scope: u32,
    ) -> Result<bool, String> {
        if !self.resuming() {
            return Ok(false);
        }
        let task = &mut self.tasks[id];
        let Some(DeferredSuspension::OpenCall { request, .. }) = task.resume_wait.as_ref() else {
            return Ok(false);
        };
        let tape = self.tape.as_ref().ok_or("resume has no tape")?;
        tape.check_ended(&request.key())?;
        let Some(DeferredSuspension::OpenCall {
            request,
            call,
            reservations,
            ..
        }) = task.resume_wait.take()
        else {
            return Err("the recorded cancellation lost its open call".to_owned());
        };
        let recorded_failure = tape
            .prefix_interruption_failed(&request.key().to_string())
            .then(|| interrupted_error(&request, &call));
        self.resume_cancelled_open.push(CancelledOpen {
            order: task.order.clone(),
            request,
            reservations,
            recorded_failure,
        });
        Ok(true)
    }

    /// Settle interrupted attempts before their continuations can acquire a slot.
    pub(super) fn resolve_parked_resume_calls(&mut self) -> Result<(), String> {
        let tape = self.tape.clone().ok_or("resume has no tape")?;
        let mut cancelled = std::mem::take(&mut self.resume_cancelled_open);
        cancelled.sort_by(|a, b| a.order.cmp(&b.order));
        for call in cancelled {
            if let Some(error) = call.recorded_failure {
                self.finish_interrupted_answer(
                    tape.as_ref(),
                    &call.request,
                    call.reservations,
                    &Err(error),
                )?;
            } else {
                self.finish_cancelled_open(&call.request, call.reservations)?;
            }
        }
        let mut pending: Vec<_> = self
            .tasks
            .iter()
            .enumerate()
            .filter_map(|(id, task)| {
                matches!(task.resume_wait, Some(DeferredSuspension::OpenCall { .. })).then_some(id)
            })
            .collect();
        pending.sort_by(|&a, &b| self.tasks[a].order.cmp(&self.tasks[b].order));
        for id in pending {
            self.resolve_parked_resume_call(id, tape.as_ref())?;
        }
        Ok(())
    }

    fn resolve_parked_resume_call(&mut self, id: TaskId, tape: &dyn Tape) -> Result<(), String> {
        let Some(DeferredSuspension::OpenCall {
            request,
            call,
            reservations,
            cancel_scope,
        }) = self.tasks[id].resume_wait.take()
        else {
            return Err("an interrupted call lost its parked request".to_owned());
        };
        let key = request.key().to_string();
        let cancelled = cancel_scope.or_else(|| tape.prefix_reparented(&key).then_some(0));
        if tape.prefix_interruption_failed(&key) {
            // A cut after the failure marker lost only its remaining charges and entry.
            // Keep the recorded decision even when the resolver could now supply an answer.
            let result = Err(interrupted_error(&request, &call));
            self.finish_interrupted_answer(tape, &request, reservations, &result)?;
            if let Some(scope) = cancelled {
                if let Some(machine) = &mut self.tasks[id].machine {
                    machine.cancel_branch(scope);
                }
            } else {
                self.tasks[id].resume_wait = Some(DeferredSuspension::Answer(request, result));
            }
            return Ok(());
        }
        if let Some(scope) = cancelled {
            self.finish_cancelled_open(&request, reservations)?;
            if let Some(machine) = &mut self.tasks[id].machine {
                machine.cancel_branch(scope);
            }
            return Ok(());
        }

        let recovery = self.recover_open_resume_call(tape, &key, &request, &call)?;
        let (how, result) = match recovery {
            Recovery::Reissue => {
                let request = self
                    .record_resume_reissue(id, request, reservations)
                    .map_err(|error| {
                        error
                            .message()
                            .unwrap_or_else(|| "cannot reissue the interrupted call".to_owned())
                    })?;
                if let Some(observe) = &self.observe_reissue {
                    observe(request.key(), &call);
                }
                self.tasks[id].resume_wait = Some(DeferredSuspension::Reissue(request));
                return Ok(());
            }
            Recovery::Answer(result) => ("answered", result),
            Recovery::Fail => ("failed", Err(interrupted_error(&request, &call))),
        };
        self.record(Event::Interrupted {
            key,
            how: how.to_owned(),
        });
        let result = if &*request.builtin == "meta.setting" {
            Self::bounded_setting(result)
        } else {
            result
        };
        self.finish_interrupted_answer(tape, &request, reservations, &result)?;
        self.tasks[id].resume_wait = Some(DeferredSuspension::Answer(request, result));
        Ok(())
    }

    fn recover_open_resume_call(
        &self,
        tape: &dyn Tape,
        key: &str,
        request: &EffectRequest,
        call: &Call,
    ) -> Result<Recovery, String> {
        if refinement::is_operation(&request.builtin)
            || matches!(call, Call::Model(model) if refinement::locked(model))
        {
            // An open private call required an Issue or its single model admission.
            // A reissue marker can hide that evidence for the current attempt, but
            // cannot prove that the earlier attempt did not run.
            return Ok(Recovery::Fail);
        }
        // A safe point recorded before it was admitted has no admission to count.
        let needed = match call {
            Call::Op(o) if is_safe_point(o) => (tape.prefix_admitted_count(key) as u64).min(1),
            _ => admission_count(call),
        };
        let issued = match needed {
            0 => tape.prefix_open_issued(key).is_some(),
            needed => tape.prefix_admitted_count(key) as u64 == needed,
        };
        if !issued {
            return Ok(Recovery::Reissue);
        }
        let resolver = tape.resume_resolver().ok_or("resume has no resolver")?;
        Ok(self.resolve_interrupted_call(resolver, request, call))
    }

    fn finish_interrupted_answer(
        &self,
        tape: &dyn Tape,
        request: &EffectRequest,
        reservations: Vec<(String, Reservation)>,
        result: &Result<Value, HostError>,
    ) -> Result<(), String> {
        complete_interrupted_holds(&request.frame.ledgers, reservations, |event| {
            self.record(event);
        })
        .map_err(|error| format!("cannot charge interrupted reservations: {error:?}"))?;
        tape.answered(request, result)
    }

    fn finish_cancelled_open(
        &self,
        request: &EffectRequest,
        reservations: Vec<(String, Reservation)>,
    ) -> Result<(), String> {
        self.record(Event::Ended {
            key: request.key().to_string(),
            outcome: "interrupted".to_owned(),
            digest: None,
        });
        complete_interrupted_holds(&request.frame.ledgers, reservations, |event| {
            self.record(event);
        })
        .map_err(|error| format!("cannot charge interrupted reservations: {error:?}"))
    }

    fn resolve_interrupted_call(
        &self,
        resolver: &dyn Resolver,
        request: &EffectRequest,
        call: &Call,
    ) -> Recovery {
        let frame = &request.frame;
        let key = request.key();
        match call {
            Call::Tool(tool, _) => {
                let requested = resolver.tool(frame, &key, tool);
                let default = self.unresolved_tool(frame, tool);
                let labels = self.host.source_labels(frame, &tool.builtin, &tool.args);
                decided(requested, default, |result| result.value, labels)
            }
            Call::Model(model) => {
                let rated = request.model.as_ref().is_some_and(|m| m.rated);
                decided(
                    resolver.generate(frame, &key, model),
                    Recovery::Reissue,
                    |mut reply| {
                        if model.loop_watch.is_none() {
                            reply.loop_signal = None;
                        }
                        let value = bridge::response_value(&reply);
                        if rated {
                            let name = self
                                .host
                                .resolve_model(frame, &model.model)
                                .map_or_else(|_| model.model.0.clone(), |card| card.name);
                            rated_value(value, &reply, &name)
                        } else {
                            value
                        }
                    },
                    crate::labels::Labels::NONE,
                )
            }
            Call::Chat(conv, chat) => decided(
                resolver.chat(frame, &key, *conv, chat),
                Recovery::Fail,
                |reply| {
                    if &*chat.builtin == "model.chat" {
                        let name = chat.model.as_ref().map_or("", |model| &*model.0);
                        bridge::chat_tape_value(&reply, name)
                    } else if reply.constrained.is_some() {
                        bridge::response_value(&reply)
                    } else {
                        Value::text(&reply.text.value).with_labels(reply.text.labels)
                    }
                },
                crate::labels::Labels::NONE,
            ),
            Call::Op(op) if &*op.builtin != "session.ask" => {
                let resolution = resolver.operation(frame, &key, op);
                // An issued evaluation might already have consumed the pinned suite. Only
                // an unissued call may start it, or a matched journal answer may finish it.
                if &*op.builtin == "meta.evaluate" && matches!(resolution, Resolution::Reissue) {
                    return Recovery::Fail;
                }
                let labels = self.host.source_labels(frame, &op.builtin, &op.args);
                decided(resolution, Recovery::Fail, |value| value, labels)
            }
            Call::Stream(_)
            | Call::Embed(..)
            | Call::Count(..)
            | Call::Approve(_)
            | Call::Op(_) => Recovery::Reissue,
            Call::Event(_) | Call::StreamNext | Call::StreamCancel | Call::Unknown(_) => {
                Recovery::Fail
            }
        }
    }

    fn unresolved_tool(&self, frame: &crate::frame::FrameCtx, tool: &ToolInvocation) -> Recovery {
        let safe = |name: &str| {
            let class = self.host.tool_class(frame, name);
            class.class == CancelClass::Abort && !class.remote
        };
        let reissue = match &*tool.builtin {
            "tools.refuse" => true,
            "tools.dispatch" | "tools.dispatch_all" => tool
                .tool_calls()
                .is_ok_and(|calls| calls.iter().all(|call| safe(&call.name))),
            _ => safe(&tool.tool),
        };
        if reissue {
            Recovery::Reissue
        } else {
            Recovery::Fail
        }
    }
}

fn admission_count(call: &Call) -> u64 {
    match call {
        Call::Tool(_, count) => *count,
        Call::Model(_) | Call::Stream(_) | Call::Chat(..) => 1,
        _ => model_floor(call).map_or(0, |(_, count)| count),
    }
}

fn decided<T>(
    resolution: Resolution<T>,
    default: Recovery,
    convert: impl FnOnce(T) -> Value,
    labels: crate::labels::Labels,
) -> Recovery {
    match resolution {
        Resolution::Answer(answer) => Recovery::Answer(
            answer
                .map(|answer| {
                    let value = convert(answer);
                    let own = value.labels();
                    value.with_labels(own | labels)
                })
                .map_err(|error| error.with_labels(labels)),
        ),
        Resolution::Reissue => Recovery::Reissue,
        Resolution::Unknown => default,
    }
}

fn interrupted_error(request: &EffectRequest, call: &Call) -> HostError {
    let mut fields = vec![
        ("interrupted", Value::bool(true)),
        ("builtin", Value::text(&request.builtin)),
    ];
    if let Call::Tool(tool, _) = call {
        fields.push(("tool", Value::text(&tool.tool)));
    }
    HostError::ToolFailed {
        message: Labelled::plain(
            "a restart interrupted this call before its outcome was known; it may have run"
                .to_owned(),
        ),
        data: Value::record(fields).expect("fixed interrupted error fields"),
    }
}
