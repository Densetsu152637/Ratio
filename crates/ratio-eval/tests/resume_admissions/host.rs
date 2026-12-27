use std::sync::{Arc, Mutex};
use std::time::Instant;

use ratio_eval::frame::{Card, FrameCtx, Location, Scope};
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolCall, ToolClass, ToolInvocation,
    ToolOutcome,
};
use ratio_eval::scripted::{Scripted, ScriptedHost};
use ratio_eval::{Labels, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Kind {
    Generate,
    Embed,
    Chat,
    Tool,
    Operation,
    Count,
    Approval,
}

pub(super) struct FixtureHost {
    pub(super) inner: Arc<ScriptedHost>,
    starts: Mutex<Vec<(Kind, EffectKey)>>,
}

impl FixtureHost {
    pub(super) fn new(tool_reply: bool) -> Arc<Self> {
        let inner = Arc::new(ScriptedHost::new("turn", Scope::session()));
        inner.card(ModelCard {
            name: Arc::from("default"),
            location: Location::Local,
            card: Card {
                max_output: Some(200),
                window: Some(8000),
                local: true,
                ..Card::default()
            },
        });
        inner.op("context.current", Ok(Value::int(3)));
        let reply = Scripted::text("fixture reply", Labels::NONE);
        let reply = if tool_reply {
            reply.with_tool_calls(vec![
                ToolCall::new(
                    "first",
                    "read_file",
                    Labelled::plain(r#"{"path":"a"}"#.to_owned()),
                ),
                ToolCall::new(
                    "second",
                    "read_file",
                    Labelled::plain(r#"{"path":"b"}"#.to_owned()),
                ),
            ])
        } else {
            reply
        };
        inner.script(reply);
        Arc::new(Self {
            inner,
            starts: Mutex::default(),
        })
    }

    fn start(&self, kind: Kind, cx: &EffectCtx) {
        self.starts
            .lock()
            .expect("starts lock")
            .push((kind, cx.key.clone()));
    }

    pub(super) fn starts(&self) -> Vec<(Kind, EffectKey)> {
        self.starts.lock().expect("starts lock").clone()
    }
}

impl Host for FixtureHost {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.start(Kind::Generate, &cx);
        Arc::clone(&self.inner).generate(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        self.start(Kind::Embed, &cx);
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.start(Kind::Chat, &cx);
        Arc::clone(&self.inner).chat(frame, cx, conv, req)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.start(Kind::Tool, &cx);
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        self.start(Kind::Operation, &cx);
        Arc::clone(&self.inner).operate(frame, cx, op)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        self.start(Kind::Approval, &cx);
        Arc::clone(&self.inner).approve(frame, cx, req)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        if let Some(cx) = &cx {
            self.start(Kind::Count, cx);
        }
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.inner.tool_class(frame, tool)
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

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn now(&self) -> Instant {
        self.inner.now()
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
}
