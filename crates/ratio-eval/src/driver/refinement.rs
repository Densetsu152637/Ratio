//! Admission and completion checks for private refinement effects.

use super::call::usage_charge;
use super::{Answer, Scheduler, State, TaskId};
use crate::commitments::refinement::{self, BEGIN, COMMIT, VerifiedBegin};
use crate::error::RtError;
use crate::frame::{Amounts, FrameCtx};
use crate::host::bridge::{self, Call};
use crate::host::{
    DeniedBy, Guard, Host, HostError, HostFuture, ModelRequest, ModelResponse, Operation,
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
    future: HostFuture<Result<ModelResponse, HostError>>,
) -> HostFuture<Answer> {
    Box::pin(async move {
        match future.await {
            Ok(response) => locked_model_answer(&response),
            Err(error) => Answer {
                result: Err(error),
                actual: Amounts::default(),
            },
        }
    })
}

fn locked_model_answer(response: &ModelResponse) -> Answer {
    Answer {
        result: bridge::locked_response_value(response),
        actual: usage_charge(response),
    }
}

impl Scheduler {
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
    use super::locked_model_answer;
    use crate::host::{Finish, Labelled, Mechanism, ModelResponse, Usage};
    use crate::labels::Labels;

    #[test]
    fn locked_completion_records_stop_and_no_tool_calls() {
        let response = ModelResponse {
            text: Labelled::new("{}".to_owned(), Labels::NONE),
            constrained: Some(Mechanism::Grammar),
            ..ModelResponse::default()
        };
        let record = locked_model_answer(&response)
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
    fn locked_completion_charges_usage_when_finish_is_invalid() {
        for finish in [Finish::MaxTokens, Finish::Cancelled, Finish::ToolCalls] {
            let response = ModelResponse {
                finish,
                constrained: Some(Mechanism::Grammar),
                usage: Usage {
                    input_tokens: 7,
                    output_tokens: 3,
                    cost: 2,
                },
                ..ModelResponse::default()
            };
            let answer = locked_model_answer(&response);
            assert!(answer.result.is_err(), "unexpected success for {finish:?}");
            assert_eq!(answer.actual.tokens, 10);
            assert_eq!(answer.actual.cost, 2);
            assert_eq!(answer.actual.model_calls, 1);
        }
    }
}
