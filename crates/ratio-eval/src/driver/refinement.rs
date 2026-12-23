//! Admission and completion checks for private refinement effects.

use super::call::usage_charge;
use super::{Answer, Scheduler, State, TaskId};
use crate::commitments::refinement::{self, BEGIN, COMMIT, VerifiedBegin};
use crate::error::RtError;
use crate::frame::{Amounts, FrameCtx};
use crate::host::bridge::{self, Call};
use crate::host::{
    DeniedBy, EffectCtx, Guard, Host, HostError, HostFuture, ModelRequest, Operation,
};
use crate::machine::EffectRequest;
use crate::value::Value;

pub(super) fn is_operation(builtin: &str) -> bool {
    matches!(builtin, BEGIN | COMMIT)
}

pub(super) fn locked(request: &ModelRequest) -> bool {
    request
        .options
        .iter()
        .any(|(name, _)| &**name == bridge::REFINEMENT_OPTION)
}

pub(super) fn check_capabilities(frame: &FrameCtx, op: &Operation) -> Result<(), HostError> {
    refinement::check_caps(op, &frame.scope.commitments).map_err(|message| HostError::Denied {
        by: DeniedBy::Attenuation,
        message,
    })
}

pub(super) fn locked_model_future(
    host: &Guard,
    frame: FrameCtx,
    cx: EffectCtx,
    request: ModelRequest,
) -> HostFuture<Answer> {
    let future = host.generate_locked(frame, cx, request);
    Box::pin(async move {
        let (result, usage) = future.await;
        Answer {
            result,
            actual: usage.map_or_else(Amounts::default, usage_charge),
        }
    })
}

impl Scheduler {
    /// Refuse new private work if its configured write-ahead tape can no longer record.
    pub(super) fn private_launch_refusal(&self, call: &Call) -> Option<Answer> {
        let tape = self.tape.as_ref()?;
        let private = match call {
            Call::Op(operation) => is_operation(&operation.builtin),
            Call::Model(request) => locked(request),
            _ => false,
        };
        (private && !tape.private_launch_available()).then(|| Answer {
            result: Err(HostError::unsupported(
                "private refinement cannot launch without its durable write-ahead record",
            )),
            actual: Amounts::default(),
        })
    }

    pub(super) fn locked_model_refusal(
        &self,
        id: TaskId,
        req: &EffectRequest,
        request: &ModelRequest,
    ) -> Option<RtError> {
        let error = self.check_locked_model(&req.frame, request).err()?;
        let key = req.key().to_string();
        let recorded = self
            .tape
            .as_ref()
            .filter(|tape| tape.replaying())
            .is_some_and(|tape| tape.admission_named(&key).is_some());
        Some(if recorded {
            self.diverged(
                id,
                &format!("the backend cannot reproduce the locked request at `{key}`"),
                req.loc,
            )
        } else {
            self.rt(id, error, req.loc)
        })
    }

    fn check_locked_model(
        &self,
        frame: &FrameCtx,
        request: &ModelRequest,
    ) -> Result<(), HostError> {
        if request.thinking_cap != Some(0) || !request.require_schema || request.schema.is_none() {
            return Err(HostError::Invalid {
                message: "locked generation requires a schema and a zero thinking cap".to_owned(),
            });
        }
        let resolved = self.host.resolve_model(frame, &request.model)?;
        if !resolved.card.thinking_cap {
            return Err(HostError::unsupported(format!(
                "model `{}` cannot enforce the zero thinking cap required for locked generation",
                resolved.name
            )));
        }
        Ok(())
    }

    /// Checks the private operation's success before it can reach the tape or a waiting job.
    /// A begin's snapshot is passed separately, by the machine's private typed resume.
    pub(super) fn verify_refinement(
        &self,
        req: &EffectRequest,
        receipt: &Value,
    ) -> Result<Option<VerifiedBegin>, HostError> {
        if !is_operation(&req.builtin) {
            return Ok(None);
        }
        let Call::Op(mut operation) = bridge::classify(req) else {
            return Err(HostError::Invalid {
                message: "private refinement request did not rebuild as an operation".to_owned(),
            });
        };
        if operation.builtin != req.builtin {
            return Err(HostError::Invalid {
                message: "private refinement operation does not match its pending request"
                    .to_owned(),
            });
        }
        Guard::check_operation(&mut operation)?;
        check_capabilities(&req.frame, &operation)?;
        let key = req.key();
        let invalid = |message| HostError::Invalid { message };
        let _ = refinement::receipt_token(receipt).map_err(invalid)?;
        if &*req.builtin == BEGIN {
            let snapshot = self
                .host
                .refinement_snapshot(&req.frame, &key, &operation, receipt)?;
            refinement::verified(&operation, receipt, snapshot)
                .map(Some)
                .map_err(invalid)
        } else {
            self.host
                .verify_refinement_commit(&req.frame, &key, &operation, receipt)?;
            Ok(None)
        }
    }

    pub(super) fn refinement_done(
        &mut self,
        id: TaskId,
        req: &EffectRequest,
        result: Result<Value, HostError>,
    ) {
        let evidence = match &result {
            Ok(receipt) => self.verify_refinement(req, receipt),
            Err(_) => Ok(None),
        };
        let (result, begun) = match evidence {
            Ok(begun) => (result, begun),
            Err(_) if self.replaying() => {
                let key = req.key();
                let message = format!("the host cannot verify refinement success at `{key}`");
                self.abort = Some(self.diverged(id, &message, req.loc));
                return;
            }
            Err(error) => (Err(error), None),
        };
        if let Some(tape) = &self.tape
            && let Err(message) = tape.answered(req, &result)
        {
            self.abort = Some(self.diverged(id, &message, req.loc));
            return;
        }
        if let Some(begun) = begun {
            self.tasks[id].state = State::Ready;
            if let Some(machine) = &mut self.tasks[id].machine {
                machine.resume_refinement_begin(begun);
            }
        } else {
            let result = result.map_err(|error| self.rt(id, error, req.loc));
            self.resume(id, result);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::block_on;
    use crate::frame::{Session, stack::FrameStack};
    use crate::host::{EffectKey, Finish, Labelled, ModelRef, ToolCall, Usage};
    use crate::labels::Labels;
    use crate::machine::CancelToken;
    use crate::scripted::{Scripted, ScriptedHost};

    fn locked_request() -> (FrameCtx, EffectCtx, ModelRequest) {
        let frame = FrameStack::new(&Session::default(), 100).top().ctx.clone();
        let cx = EffectCtx {
            key: EffectKey {
                frame: Arc::clone(&frame.path),
                branch: Arc::from(""),
                site: ([0; 32], 1),
                occurrence: 0,
            },
            cancel: CancelToken::new(),
            deadline: None,
            compactor: crate::host::CompactorMeter::default(),
        };
        let request = ModelRequest {
            builtin: Arc::from("model.generate_refined"),
            model: ModelRef(Arc::from("default")),
            rendered: Arc::default(),
            max_tokens: Some(100),
            options: vec![(
                Arc::from(bridge::REFINEMENT_OPTION),
                Value::text(&"0".repeat(64)),
            )],
            schema: Some(Arc::from("{}")),
            require_schema: true,
            attempt: 0,
            temperature: None,
            logprobs: false,
            raw: false,
            secret: false,
            thinking_cap: Some(0),
            loop_watch: None,
        };
        (frame, cx, request)
    }

    fn scripted_host(frame: &FrameCtx) -> Arc<ScriptedHost> {
        let host = Arc::new(ScriptedHost::new(&frame.path, (*frame.scope).clone()));
        host.claim_grammar();
        host
    }

    fn run_locked(response: Scripted) -> Answer {
        let (frame, cx, request) = locked_request();
        let inner = scripted_host(&frame);
        inner.script(response);
        let guard = Guard::new(inner);
        block_on(locked_model_future(&guard, frame, cx, request))
    }

    #[test]
    fn locked_completion_records_stop_and_no_tool_calls() {
        let response = Scripted::text("{}", Labels::NONE);
        let record = run_locked(response)
            .result
            .expect("completed constrained reply");
        assert!(
            record
                .field("~finish")
                .is_some_and(|finish| finish.as_text() == Some("stop"))
        );
        assert_eq!(
            record.field("~tool_calls").and_then(|calls| calls.as_int()),
            Some(0)
        );
    }

    #[test]
    fn locked_completion_refuses_tool_calls_with_their_reported_cost() {
        let response = Scripted {
            usage: Some(Usage {
                input_tokens: 11,
                output_tokens: 5,
                cost: 23,
            }),
            tool_calls: vec![ToolCall::new(
                "tool-id",
                "forbidden-tool",
                Labelled::plain(r#"{"private":"arguments"}"#.to_owned()),
            )],
            ..Scripted::text("{}", Labels::NONE)
        };
        let (frame, cx, request) = locked_request();
        let inner = scripted_host(&frame);
        inner.script(response.clone()).script(response);
        let guard = Arc::new(Guard::new(inner));
        let answer = block_on(locked_model_future(
            &guard,
            frame.clone(),
            cx.clone(),
            request.clone(),
        ));
        assert!(matches!(
            answer.result,
            Err(HostError::ModelFailed { message })
                if message.value == "locked generation did not finish normally without tool calls"
        ));
        assert_eq!(answer.actual.tokens, 16);
        assert_eq!(answer.actual.cost, 23);
        assert_eq!(answer.actual.model_calls, 1);
        assert!(matches!(
            block_on(guard.generate(frame, cx, request)),
            Err(HostError::ModelFailed { .. })
        ));
    }

    #[test]
    fn locked_generation_preserves_the_guard_secrecy_check() {
        let (frame, cx, mut request) = locked_request();
        let inner = scripted_host(&frame);
        let guard = Guard::new(Arc::clone(&inner) as Arc<dyn Host>);
        request.options.push((
            Arc::from("opts"),
            Value::text("secret").with_labels(Labels::source(0)),
        ));
        let answer = block_on(locked_model_future(&guard, frame, cx, request));
        assert!(matches!(
            answer.result,
            Err(HostError::Denied {
                by: DeniedBy::Secrecy,
                ..
            })
        ));
        assert_eq!(answer.actual.model_calls, 0);
        assert!(inner.model_calls().is_empty());
    }

    #[test]
    fn locked_completion_charges_usage_when_finish_is_invalid() {
        for finish in [Finish::MaxTokens, Finish::Cancelled, Finish::ToolCalls] {
            let response = Scripted {
                finish,
                usage: Some(Usage {
                    input_tokens: 7,
                    output_tokens: 3,
                    cost: 2,
                }),
                ..Scripted::text("{}", Labels::NONE)
            };
            let answer = run_locked(response);
            assert!(answer.result.is_err(), "unexpected success for {finish:?}");
            assert_eq!(answer.actual.tokens, 10);
            assert_eq!(answer.actual.cost, 2);
            assert_eq!(answer.actual.model_calls, 1);
        }
    }
}
