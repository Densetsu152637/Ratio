use crate::commitments::refinement::{BEGIN, COMMIT, check_caps, receipt_token, verified};
use crate::host::Guard;
use crate::host::bridge::{self, Call, REFINEMENT_OPTION};

use super::{
    EffectCtx, EffectKey, EffectRequest, FrameCtx, HostError, HostFuture, Labels, ModelRequest,
    ModelResponse, Operation, Res, TapeHost, Value, rated_response,
};

pub(super) fn private_operation(op: &Operation) -> bool {
    matches!(&*op.builtin, BEGIN | COMMIT)
}

pub(super) fn private_operation_error() -> HostError {
    HostError::Invalid {
        message: "invalid use of the private refinement operation channel".to_owned(),
    }
}

pub(super) fn locked_request(req: &ModelRequest) -> bool {
    req.options
        .iter()
        .any(|(name, _)| &**name == REFINEMENT_OPTION)
}

impl TapeHost {
    pub(super) fn replay_refinement(
        &self,
        frame: &FrameCtx,
        cx: &EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        let args = bridge::op_digest_args(&op);
        let Some(answer) = self.answer(cx, &op.builtin, &args, Labels::NONE) else {
            return self.replayed(Err(self.refinement_divergence(&cx.key, "no usable entry")));
        };
        let checked = answer.and_then(|receipt| {
            self.verify_refinement_answer(frame, &cx.key, op, &receipt)
                .map_err(|reason| self.refinement_divergence(&cx.key, reason))?;
            Ok(receipt)
        });
        self.replayed(checked)
    }

    fn verify_refinement_answer(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        mut op: Operation,
        receipt: &Value,
    ) -> Result<(), &'static str> {
        Guard::check_operation(&mut op).map_err(|_| "operation denied")?;
        check_caps(&op, &frame.scope.commitments).map_err(|_| "refinement capability denied")?;
        receipt_token(receipt).map_err(|_| "invalid receipt")?;
        match &*op.builtin {
            BEGIN => {
                let snapshot = self
                    .metadata_host()
                    .refinement_snapshot(frame, key, &op, receipt)
                    .map_err(|_| "unverified begin receipt")?;
                verified(&op, receipt, snapshot)
                    .map(drop)
                    .map_err(|_| "mismatched begin snapshot")
            }
            COMMIT => self
                .metadata_host()
                .verify_refinement_commit(frame, key, &op, receipt)
                .map_err(|_| "unverified commit receipt"),
            _ => Err("unknown private operation"),
        }
    }

    pub(super) fn check_cancelled_refinement(&self, req: &EffectRequest) -> Result<(), String> {
        let Some(loaded) = self.loaded() else {
            return Err("cannot verify a cancelled refinement outside tape replay".to_owned());
        };
        let key = req.key();
        let name = key.to_string();
        let Some(entry) = loaded.entries.get(&name) else {
            if loaded
                .ended
                .get(&name)
                .is_some_and(|(_, digest)| digest.is_some())
            {
                return Err(format!(
                    "the cancelled refinement at `{key}` has no success entry"
                ));
            }
            return Ok(());
        };
        if matches!(entry.res, Res::Error(_) | Res::ErrorBlob { .. }) {
            return Ok(());
        }
        let call = bridge::classify(req);
        let (builtin, args) = match &call {
            Call::Op(op) if private_operation(op) => (&op.builtin, bridge::op_digest_args(op)),
            Call::Model(model) if locked_request(model) => {
                (&model.builtin, bridge::model_digest_args(model))
            }
            _ => return Err(format!("the cancelled call at `{key}` is not a refinement")),
        };
        let digest = self.digest(
            &super::codec::request_text(builtin, &args),
            args.iter()
                .any(|(_, value)| crate::sink::check(value).is_err()),
        );
        if digest != entry.req {
            return Err(format!(
                "the cancelled refinement request at `{key}` differs from the tape's"
            ));
        }
        // The ordinary host future never starts at a recorded cancellation point.
        let Some(Ok(Ok(value))) = self.entry_body(loaded, entry, &name, false) else {
            return Err(format!(
                "the cancelled refinement at `{key}` has no usable success entry"
            ));
        };
        let verified = match call {
            Call::Op(op) => self.verify_refinement_answer(&req.frame, &key, op, &value),
            Call::Model(model) if model.schema.is_some() && locked_response_record(&value) => {
                Ok(())
            }
            _ => Err("invalid locked reply"),
        };
        verified.map_err(|reason| format!("the cancelled refinement effect at `{key}`: {reason}"))
    }

    pub(super) fn replay_locked_response(
        &self,
        cx: &EffectCtx,
        req: &ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        let args = bridge::model_digest_args(req);
        let Some(answer) = self.answer(cx, &req.builtin, &args, Labels::NONE) else {
            let error = self.refinement_divergence(&cx.key, "no usable locked reply");
            return self.replayed(Err(error));
        };
        self.replayed(answer.and_then(|value| {
            if req.schema.is_none() || !locked_response_record(&value) {
                return Err(self.refinement_divergence(&cx.key, "invalid locked reply"));
            }
            Ok(rated_response(&value))
        }))
    }

    fn refinement_divergence(&self, key: &EffectKey, reason: &str) -> HostError {
        let message = format!("the refinement effect at `{key}`: {reason}");
        self.diverge(message.clone());
        HostError::Invalid { message }
    }
}

fn locked_response_record(value: &Value) -> bool {
    matches!(bridge::answer_mechanism(value), Ok(Some(_)))
        && value.field("~finish").as_ref().and_then(Value::as_text) == Some("stop")
        && value.field("~tool_calls").as_ref().and_then(Value::as_int) == Some(0)
        && value
            .field("text")
            .as_ref()
            .and_then(Value::as_text)
            .is_some()
        && value.field("finish").is_none()
        && value.field("tool_calls").is_none()
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use crate::commitments::refinement::{Atom, Locked, Untrusted, commit_args};
    use crate::frame::{FrameKind, FrameOrigin, Ledgers, Scope, Settings};
    use crate::host::{Host, NoHost};
    use crate::model::{CallKind, ModelSpec};
    use crate::tape::{Entry, Loaded, Mode, ReplayOptions, Tape, blake3, codec};

    use super::{COMMIT, EffectCtx, EffectRequest, FrameCtx, HostError, Res, TapeHost, Value};
    use super::{Call, bridge, locked_response_record};

    fn commit_request() -> EffectRequest {
        let answer = [(
            "mode".to_owned(),
            Locked::Superseded {
                value: Untrusted(Atom::Integer(2)),
                basis: Untrusted(vec!["evidence".to_owned()]),
            },
        )]
        .into();
        effect_request(COMMIT, commit_args("begin-1", &answer))
    }

    fn effect_request(builtin: &str, args: Vec<Option<Value>>) -> EffectRequest {
        let scope = Scope::session();
        let (ledgers, node) = Ledgers::new(scope.budget, scope.width.max(1));
        EffectRequest {
            builtin: Arc::from(builtin),
            args,
            site: ([0; 32], 1),
            loc: ratio_ir::Loc::default(),
            frame: FrameCtx {
                origin: FrameOrigin::Session,
                path: Arc::from("turn"),
                parent: None,
                kind: FrameKind::Entry,
                harness: Arc::from("turn"),
                scope: Arc::new(scope),
                ledgers,
                node,
                settings: Arc::new(Settings::default()),
                main_system: None,
            },
            branch: String::new(),
            occurrence: 0,
            in_defer: false,
            model: None,
            ratio_tools: Vec::new(),
        }
    }

    fn replay(loaded: Loaded, lenient: bool) -> Arc<TapeHost> {
        Arc::new(TapeHost {
            inner: Arc::new(NoHost),
            mode: Mode::Replay(
                Box::new(loaded),
                ReplayOptions {
                    lenient,
                    ..ReplayOptions::default()
                },
            ),
            rec: Mutex::default(),
            rep: Mutex::default(),
            program: Mutex::default(),
        })
    }

    #[test]
    fn lenient_private_miss_is_a_divergence() {
        let tape = replay(Loaded::default(), true);
        let req = commit_request();
        let Call::Op(op) = bridge::classify(&req) else {
            panic!("expected an operation");
        };
        let cx = EffectCtx {
            key: req.key(),
            cancel: Default::default(),
            deadline: None,
        };
        let mut future = Arc::clone(&tape).operate_refinement(req.frame, cx, op);
        let mut cx = Context::from_waker(Waker::noop());
        assert!(matches!(
            future.as_mut().poll(&mut cx),
            Poll::Ready(Err(HostError::Invalid { .. }))
        ));
        assert!(tape.divergence().is_some());
    }

    #[test]
    fn cancelled_commit_success_still_needs_journal_evidence() {
        let req = commit_request();
        let Call::Op(op) = bridge::classify(&req) else {
            panic!("expected an operation");
        };
        let args = bridge::op_digest_args(&op);
        let mut loaded = Loaded::default();
        loaded.entries.insert(
            req.key().to_string(),
            Entry {
                req: blake3(codec::request_text(COMMIT, &args).as_bytes()).hex(),
                res: Res::Value(codec::encode(&Value::text("commit-1"), true).unwrap()),
                stream: false,
            },
        );
        let tape = replay(loaded, true);
        let reason = tape.verify_cancelled_refinement(&req).unwrap_err();
        assert!(reason.contains("unverified commit receipt"), "{reason}");
    }

    #[test]
    fn cancelled_locked_success_needs_the_exact_request_and_valid_completion() {
        let mut req = effect_request("model.generate_refined", vec![]);
        let mut spec = ModelSpec::control(CallKind::Generate);
        spec.schema = Some(Arc::from("{}"));
        spec.refinement_digest = Some([7; 32]);
        req.model = Some(Arc::new(spec));
        let Call::Model(model) = bridge::classify(&req) else {
            panic!("expected a locked model request");
        };
        let args = bridge::model_digest_args(&model);
        let digest = blake3(codec::request_text(&model.builtin, &args).as_bytes()).hex();
        let replay_with = |lenient: bool, req_digest: &str, finish: &str| {
            let value = Value::record(vec![
                ("text", Value::text("{}")),
                ("mechanism", Value::text("grammar")),
                ("~finish", Value::text(finish)),
                ("~tool_calls", Value::int(0)),
            ])
            .unwrap();
            let mut loaded = Loaded::default();
            loaded.entries.insert(
                req.key().to_string(),
                Entry {
                    req: req_digest.to_owned(),
                    res: Res::Value(codec::encode(&value, true).unwrap()),
                    stream: false,
                },
            );
            replay(loaded, lenient)
        };
        for lenient in [false, true] {
            assert!(
                replay(Loaded::default(), lenient)
                    .verify_cancelled_refinement(&req)
                    .is_ok()
            );
            assert!(
                replay_with(lenient, &digest, "stop")
                    .verify_cancelled_refinement(&req)
                    .is_ok()
            );
            let error = replay_with(lenient, &digest, "length")
                .verify_cancelled_refinement(&req)
                .unwrap_err();
            assert!(error.contains("invalid locked reply"), "{error}");
            let error = replay_with(lenient, "wrong digest", "stop")
                .verify_cancelled_refinement(&req)
                .unwrap_err();
            assert!(error.contains("differs from the tape"), "{error}");
        }
    }

    #[test]
    fn locked_reply_requires_constrained_finish_and_no_tool_calls() {
        let reply = |finish: Value, calls: Value, mechanism: Value| {
            Value::record(vec![
                ("text", Value::text("{}")),
                ("~finish", finish),
                ("~tool_calls", calls),
                ("mechanism", mechanism),
            ])
            .unwrap()
        };
        let stop = Value::text("stop");
        let zero = Value::int(0);
        let grammar = Value::text("grammar");
        assert!(locked_response_record(&reply(
            stop.clone(),
            zero.clone(),
            grammar.clone()
        )));
        let legacy = Value::record(vec![
            ("text", Value::text("{}")),
            ("mechanism", grammar.clone()),
        ])
        .unwrap();
        assert!(!locked_response_record(&legacy));
        assert!(!locked_response_record(&reply(
            Value::text("length"),
            zero.clone(),
            grammar.clone()
        )));
        assert!(!locked_response_record(&reply(
            stop.clone(),
            Value::int(1),
            grammar
        )));
        assert!(!locked_response_record(&reply(stop, zero, Value::none())));
    }
}
