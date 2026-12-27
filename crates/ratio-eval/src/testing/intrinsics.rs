use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::ledger::Kind;
use super::{DIFF_LINES, MAX_FIXTURE_TOTAL, TestingHost, arg, files, invalid, lock};
use crate::frame::{Card, FrameCtx, Location};
use crate::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, ModelStream, Operation, RatioEvent, ToolClass, ToolInvocation, ToolOutcome,
};
use crate::labels::Labels;
use crate::value::Value;

impl TestingHost {
    /// `eval.fixture(name)` in a test.
    fn fixture(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let name = arg(args, "name")
            .and_then(Value::as_text)
            .unwrap_or_default();
        let text = files::fixture(&self.files, name)?;
        let total = self
            .fixture_bytes
            .fetch_add(text.len() as u64, Ordering::SeqCst)
            .saturating_add(text.len() as u64);
        if total > MAX_FIXTURE_TOTAL {
            return Err(invalid(format!(
                "a test may read at most {MAX_FIXTURE_TOTAL} bytes of fixtures in all"
            )));
        }
        crate::json::parse(&crate::Heap::unmetered(), &text, Labels::NONE).map_err(|f| {
            invalid(format!(
                "fixture `{name}` is not JSON within the limits: {}",
                match f {
                    crate::value::Fault::Invalid(m) => m,
                    crate::value::Fault::Depth => "nested too deeply".to_owned(),
                    crate::value::Fault::TooLarge(what) => format!("too large ({what})"),
                    crate::value::Fault::Heap => "too large".to_owned(),
                }
            ))
        })
    }

    /// `eval.golden(name, value)` in a test.
    fn golden(&self, key: &EffectKey, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let name = arg(args, "name")
            .and_then(Value::as_text)
            .unwrap_or_default();
        let value = arg(args, "value")
            .and_then(Value::as_text)
            .unwrap_or_default();
        let write = || files::write_golden(&self.files, name, &files::normalise(value));
        if let Some(updates) = &self.golden_updates {
            lock(updates).apply(key, name, value, write)?;
            return Ok(Value::bool(true));
        }
        if self.update_golden {
            write()?;
            return Ok(Value::bool(true));
        }
        let value = files::normalise(value);
        let matched = match files::golden(&self.files, name)? {
            Some(expected) if expected == value => true,
            Some(expected) => {
                let diff = files::line_diff(&expected, &value, DIFF_LINES);
                lock(&self.rec).mismatches.push((name.to_owned(), diff));
                false
            }
            None => {
                lock(&self.rec).mismatches.push((
                    name.to_owned(),
                    format!("no golden file `{name}` (run with --update-golden to write it)"),
                ));
                false
            }
        };
        Ok(Value::bool(matched))
    }

    /// The headless task's answers; `None` for what a test answers.
    fn headless_operation(&self, op: &Operation) -> Option<Result<Value, HostError>> {
        let task = self.headless.as_ref()?;
        let args = &op.args;
        let json = |text: &str| {
            crate::json::parse(&crate::Heap::unmetered(), text, Labels::NONE)
                .map_err(|_| invalid("a task's JSON could not be read"))
        };
        Some(match &*op.builtin {
            "eval.is_headless" => Ok(Value::bool(true)),
            "eval.task" => json(&task.raw).and_then(|raw| {
                Value::record(vec![
                    ("id", Value::text(&task.id)),
                    ("raw", raw),
                    ("text", Value::text(&task.text)),
                ])
                .map_err(|_| invalid("the task could not be built"))
            }),
            "eval.fixture" => {
                let name = arg(args, "name")
                    .and_then(Value::as_text)
                    .unwrap_or_default();
                match task.fixtures.iter().find(|(n, _)| n == name) {
                    Some((_, text)) => json(text),
                    None => Err(HostError::NotFound {
                        message: format!("no fixture `{name}` in the task"),
                    }),
                }
            }
            "eval.golden" => Ok(Value::bool(true)),
            "eval.script_model" | "eval.script_tool" | "eval.script_agent" | "eval.agent_calls" => {
                Err(invalid(format!(
                    "`{}` is available only in `test` blocks",
                    op.builtin
                )))
            }
            _ => return None,
        })
    }

    /// The engine operations a test answers itself; `None` for the rest.
    fn own_operation(&self, key: &EffectKey, op: &Operation) -> Option<Result<Value, HostError>> {
        if let Some(r) = self.headless_operation(op) {
            return Some(r);
        }
        let args = &op.args;
        Some(match &*op.builtin {
            "eval.script_model" => self.script_model(args),
            "eval.script_tool" => self.script_tool(args),
            "eval.script_agent" => self.script_agent(args),
            "eval.agent_calls" => self.agent_calls(args),
            // Typed subagents answer from the test's script. A secret brief is left to the
            // scripted host underneath, which refuses it.
            "agents.spawn_as" if self.headless.is_none() && !op.secret => self.agent_spawn(key, op),
            "agents.join_as" if self.headless.is_none() && !op.secret => self.agent_join(args),
            "eval.fixture" => self.fixture(args),
            "eval.golden" => self.golden(key, args),
            // The testing host's tool set is the tools the test has scripted: a tool is there
            // once `eval.script_tool` names it (an empty list of results suffices), and no
            // other is. Deterministic, and set by the test alone.
            "tools.has" if self.headless.is_none() => {
                let name = arg(args, "name")
                    .and_then(Value::as_text)
                    .unwrap_or_default();
                Ok(Value::bool(lock(&self.rec).declared.contains(name)))
            }
            "eval.expect" => {
                let cond = arg(args, "cond").and_then(Value::as_bool).unwrap_or(false);
                let name = arg(args, "name")
                    .and_then(Value::as_text)
                    .unwrap_or_default()
                    .to_owned();
                lock(&self.rec).expectations.push((name, cond));
                Ok(Value::bool(cond))
            }
            "eval.metric" => match arg(args, "value").and_then(Value::as_float) {
                Some(v) if v.is_nan() => Err(invalid("`eval.metric` of NaN")),
                _ => Ok(Value::unit()),
            },
            "eval.score" => match arg(args, "value").and_then(Value::as_float) {
                Some(v) if (0.0..=1.0).contains(&v) => {
                    let name = arg(args, "name")
                        .and_then(Value::as_text)
                        .unwrap_or_default()
                        .to_owned();
                    lock(&self.rec).scores.push((name, v));
                    Ok(Value::unit())
                }
                _ => Err(invalid("`eval.score` takes a value in 0..1")),
            },
            "eval.label" => {
                let text = |n: &str| {
                    arg(args, n)
                        .and_then(Value::as_text)
                        .unwrap_or_default()
                        .to_owned()
                };
                lock(&self.rec).labels.push((text("key"), text("value")));
                Ok(Value::unit())
            }
            // The audited conversions: a test's own trust sites, recorded on its tape as any
            // engine records them, and answered with the value itself (its labels kept).
            "trust" | "as_task" => Ok(arg(args, "x").cloned().unwrap_or_else(Value::unit)),
            "eval.task" | "eval.tape" => Ok(Value::none()),
            "eval.is_headless" => Ok(Value::bool(false)),
            _ => return None,
        })
    }
}

impl Host for TestingHost {
    // Keep the default refinement denial. The test journal cannot attest to commitment writes.

    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.start(&cx.key, Kind::Model);
        let key = self.audit.as_ref().map(|_| cx.key.clone());
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        let fut = Arc::clone(&self.inner).generate(frame, cx, req);
        Box::pin(async move {
            let r = fut.await;
            if let Some((audit, key)) = self.audit.as_ref().zip(key) {
                audit.model(&key, &r);
            }
            if let Ok(resp) = &r {
                self.count(resp.usage);
            }
            r
        })
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        self.start(&cx.key, Kind::Stream);
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        Arc::clone(&self.inner).stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        self.start(&cx.key, Kind::Embed);
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<crate::host::TokenCount, HostError>> {
        if let Some(cx) = &cx {
            self.start(&cx.key, Kind::Count);
        }
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    /// The test's models: a card the script set; else a model named `local` or `local:<name>`
    /// is a local scripted model (a secret may reach it), and any other a hosted one (a secret
    /// never reaches it); all priced at zero (so a cost budget admits them; a scripted
    /// `usage.cost` is what a call is charged).
    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model).or_else(|_| {
            let local = &*model.0 == "local" || model.0.starts_with("local:");
            let card = ModelCard {
                name: Arc::clone(&model.0),
                location: if local {
                    Location::Local
                } else {
                    Location::Cloud
                },
                card: Card {
                    max_output: None,
                    window: None,
                    prices: Some(crate::frame::Prices {
                        input: 0,
                        output: 0,
                    }),
                    local,
                    ..Card::default()
                },
            };
            // The scripted host underneath answers the call and enforces the engine's sink
            // from its own cards: it is given the card it would not otherwise know.
            self.inner.card(card.clone());
            Ok(card)
        })
    }

    fn call_tool(
        self: Arc<Self>,
        _: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.start(&cx.key, Kind::Tool);
        self.tool_calls.fetch_add(1, Ordering::SeqCst);
        let answer = self
            .take_tool(&call, &cx.key)
            .map(|value| ToolOutcome { value });
        if let Some(audit) = &self.audit {
            audit.tool(&cx.key, &answer);
        }
        Box::pin(std::future::ready(answer))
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

    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
    }

    /// Every tool is `abort`: none runs, so none has work to drain.
    fn tool_class(&self, _: &FrameCtx, _: &str) -> ToolClass {
        ToolClass::abort(false)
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
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.start(&cx.key, Kind::Chat);
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        let Some(audit) = self.audit.clone() else {
            return Arc::clone(&self.inner).chat(frame, cx, conv, req);
        };
        let key = cx.key.clone();
        let future = Arc::clone(&self.inner).chat(frame, cx, conv, req);
        Box::pin(async move {
            let answer = future.await;
            audit.chat(&key, &answer);
            answer
        })
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        let question = crate::host::bridge::from_user(&op.builtin);
        if question && let Some(history) = self.prefix_prompts() {
            let answer = history
                .prompt_question(&cx.key)
                .unwrap_or_else(|| self.unchecked_prompt());
            return Box::pin(std::future::ready(answer));
        }
        let kind = if question {
            Kind::Question
        } else {
            Kind::Operation
        };
        self.start(&cx.key, kind);
        let answer = self
            .own_operation(&cx.key, &op)
            .unwrap_or_else(|| self.inner.operation_answer(&frame, &op));
        if let Some(audit) = &self.audit {
            if question {
                audit.question(&cx.key, &answer);
            } else {
                audit.operation(&cx.key, &answer);
            }
        }
        Box::pin(std::future::ready(answer))
    }

    fn approve(
        self: Arc<Self>,
        _: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        if let Some(history) = self.prefix_prompts() {
            let answer = history
                .prompt_approval(&cx.key)
                .unwrap_or_else(|| self.unchecked_prompt());
            return Box::pin(std::future::ready(answer));
        }
        self.start(&cx.key, Kind::Approval);
        let answer = self.inner.approval_answer(req);
        if let Some(audit) = &self.audit {
            audit.approval(&cx.key, &answer);
        }
        Box::pin(std::future::ready(answer))
    }

    fn now(&self) -> std::time::Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> crate::host::WallClock {
        self.fixture_wall_clock()
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: std::time::Instant) -> HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.inner.emit(frame, event)
    }
}
