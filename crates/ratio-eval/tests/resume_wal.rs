//! R-27 T12: the sink accepts a call's write-ahead line before the host can act on it.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{
    ApprovalKind, ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{RecordOptions, TapeError, TapeHost, TapeSink};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Value};

#[derive(Default)]
struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct CheckingHost {
    scripted: Arc<ScriptedHost>,
    journal: Arc<Journal>,
    entered: Mutex<Vec<String>>,
}

impl CheckingHost {
    fn check_entry(&self, cx: &EffectCtx, builtin: &str, event: &str) {
        let key = format!("\"key\":\"{}\"", cx.key);
        let event_field = format!("\"ev\":\"{event}\"");
        let builtin_field = format!("\"b\":\"{builtin}\"");
        let lines = self.journal.0.lock().unwrap();
        assert!(
            lines.iter().rev().any(|line| {
                line.contains(&event_field)
                    && line.contains(&key)
                    && (event == "admit" || line.contains(&builtin_field))
            }),
            "host entered {builtin} at {} before its {event} was accepted: {lines:#?}",
            cx.key,
        );
        self.entered.lock().unwrap().push(builtin.to_owned());
    }
}

impl Host for CheckingHost {
    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.check_entry(&cx, &call.builtin, "admit");
        Arc::clone(&self.scripted).call_tool(frame, cx, call)
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        self.check_entry(&cx, &op.builtin, "issue");
        Arc::clone(&self.scripted).operate(frame, cx, op)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        let builtin = match req.kind {
            ApprovalKind::Declassify => "declassify",
            ApprovalKind::Request => "session.request_approval",
        };
        self.check_entry(&cx, builtin, "issue");
        Arc::clone(&self.scripted).approve(frame, cx, req)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        self.check_entry(
            cx.as_ref().expect("the program's count has an effect key"),
            "model.count_tokens",
            "issue",
        );
        Arc::clone(&self.scripted).count_tokens(frame, cx, model, what)
    }

    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.scripted).generate(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        Arc::clone(&self.scripted).embed(frame, cx, texts, model)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.scripted.resolve_model(frame, model)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.scripted.tool_class(frame, tool)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.scripted.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.scripted.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.scripted.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.scripted.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.scripted.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.scripted).chat(frame, cx, conv, req)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.scripted.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.scripted.close_frame(frame, outcome);
    }

    fn now(&self) -> Instant {
        self.scripted.now()
    }

    fn seed(&self) -> [u8; 32] {
        self.scripted.seed()
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        self.scripted.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.scripted.emit(frame, event)
    }
}

const PROGRAM: &str = r#"
fn main(x: Secret<Str>) -> Int {
  let ok = session.request_approval("Go on?")
  let plain = declassify(x, because: "the user agreed")
  let answers = session.ask([{ question: "Which branch?", options: ["main", "dev"], recommended: "main" }])
  let n = model.count_tokens("four words of text", model: "m")
  let env = memory.environment()
  let file = tools.read_file("a")
  if ok { 1 } else { 0 }
}
"#;

#[test]
fn t12_write_ahead_is_accepted_at_host_entry() {
    let program = support::prepared(PROGRAM);
    let scripted = Arc::new(ScriptedHost::new("turn", Scope::session()));
    scripted
        .load(&program)
        .tool(
            "read_file",
            ToolClass::abort(false),
            Behaviour::Reply(Value::text("text")),
        )
        .approval(true)
        .approval(true)
        .op(
            "session.ask",
            Ok(Value::list(vec![Value::text("main")]).expect("a list")),
        )
        .op("memory.environment", Ok(Value::text("env")));
    let session = scripted.session();
    let journal = Arc::new(Journal::default());
    let host = Arc::new(CheckingHost {
        scripted,
        journal: journal.clone(),
        entered: Mutex::default(),
    });
    let options = RecordOptions::new([7; 32]).expect("a key");
    let recorder = Arc::new(TapeHost::record_to(host.clone(), options, journal));

    let entry = program.find("main.ratio", "main").expect("an entry");
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(&program),
        entry,
        vec![support::secret("s")],
        Limits::default(),
        CancelToken::new(),
        &session,
        recorder.clone(),
    )
    .expect("starts")
    .with_tape(recorder.clone());
    let finished = ratio_eval::block_on(evaluation);
    let Outcome::Returned(value) = finished.outcome else {
        panic!("the program did not return:\n{}", recorder.tape());
    };
    assert_eq!(ratio_eval::to_json_text(&program, &value), "1");
    assert_eq!(
        &*host.entered.lock().unwrap(),
        &[
            "session.request_approval",
            "declassify",
            "session.ask",
            "model.count_tokens",
            "memory.environment",
            "tools.read_file",
        ],
    );
}
