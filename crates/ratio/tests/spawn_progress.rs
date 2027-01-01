use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Wake, Waker};

use ratio::frame::{FrameCtx, Scope};
use ratio::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
};
use ratio::scripted::{Behaviour, ScriptedHost};
use ratio::{CancelToken, Host, Limits, Outcome, Prepared, Value};

const SOURCE: &str = r#"
import std:workflow

fn spawn_and_call_sibling() -> [Result<Int>] {
  workflow.run({limit: 2, max_agents: 1}, || workflow.parallel([
    || {
      let first = agents.spawn("first task")
      let second = agents.spawn("must hit the total agent cap")
      1
    },
    || {
      let result = tools.call_tool("sibling", {call_id: "sibling-call"})
      2
    },
  ]))
}
"#;

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("spawn_progress").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let loaded = ratio::Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&ratio::QualifiedName::parse("user:spawn_progress").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[derive(Default)]
struct GateState {
    released: bool,
    waiters: Vec<Waker>,
}

#[derive(Default)]
struct SpawnGate(Mutex<GateState>);

impl SpawnGate {
    fn wait(self: &Arc<Self>) -> impl Future<Output = ()> + Send + 'static {
        let gate = Arc::clone(self);
        std::future::poll_fn(move |cx| {
            let mut state = lock(&gate.0);
            if state.released {
                Poll::Ready(())
            } else {
                if !state
                    .waiters
                    .iter()
                    .any(|waiter| waiter.will_wake(cx.waker()))
                {
                    state.waiters.push(cx.waker().clone());
                }
                Poll::Pending
            }
        })
    }

    fn release(&self) {
        let waiters = {
            let mut state = lock(&self.0);
            state.released = true;
            std::mem::take(&mut state.waiters)
        };
        for waiter in waiters {
            waiter.wake();
        }
    }

    fn is_released(&self) -> bool {
        lock(&self.0).released
    }
}

struct SeenTool {
    key: EffectKey,
    builtin: String,
    name: String,
    arguments: Value,
    width: u32,
}

struct PendingSpawnHost {
    inner: Arc<ScriptedHost>,
    gate: Arc<SpawnGate>,
    spawn_attempts: Mutex<Vec<(EffectKey, Operation, u32)>>,
    spawn_answers: Mutex<Vec<Value>>,
    tools: Mutex<Vec<SeenTool>>,
}

macro_rules! forward_to_script {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&self $(, $arg: $ty)*) $(-> $ret)? { self.inner.$name($($arg),*) })*
    };
    ($(fn $name:ident(self: Arc<Self> $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(fn $name(self: Arc<Self> $(, $arg: $ty)*) -> $ret { self.inner.clone().$name($($arg),*) })*
    };
}

impl Host for PendingSpawnHost {
    forward_to_script! {
        fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError>;
        fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass;
        fn offers_typed_agent_reports(&self) -> bool;
        fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool;
        fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> ratio::Labels;
        fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError>;
        fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError>;
        fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<ratio::Labels, HostError>;
        fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError>;
        fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome);
        fn now(&self) -> std::time::Instant;
        fn seed(&self) -> [u8; 32];
        fn timer(&self, at: std::time::Instant) -> HostFuture<()>;
        fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError>;
    }

    forward_to_script! {
        fn generate(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, req: ModelRequest) -> HostFuture<Result<ModelResponse, HostError>>;
        fn embed(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, texts: Vec<Labelled<String>>, model: Option<ModelRef>) -> HostFuture<Result<Vec<Vec<f32>>, HostError>>;
        fn count_tokens(self: Arc<Self>, frame: FrameCtx, cx: Option<EffectCtx>, model: ModelRef, what: Countable) -> HostFuture<Result<TokenCount, HostError>>;
        fn chat(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, conv: ConvId, req: ChatRequest) -> HostFuture<Result<ModelResponse, HostError>>;
        fn approve(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, req: ApprovalRequest) -> HostFuture<Result<bool, HostError>>;
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if &*op.builtin != "agents.spawn" {
            return self.inner.clone().operate(frame, cx, op);
        }
        let key = cx.key.clone();
        lock(&self.spawn_attempts).push((key, op.clone(), frame.scope.width));
        let gate = Arc::clone(&self.gate);
        Box::pin(async move {
            gate.wait().await;
            let answer = self.inner.clone().operate(frame, cx, op).await?;
            lock(&self.spawn_answers).push(answer.clone());
            Ok(answer)
        })
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        let arguments = call.arg("arguments").cloned().unwrap_or_default();
        lock(&self.tools).push(SeenTool {
            key: cx.key.clone(),
            builtin: call.builtin.to_string(),
            name: call.tool.to_string(),
            arguments,
            width: frame.scope.width,
        });
        self.inner.clone().call_tool(frame, cx, call)
    }
}

struct WakeCount(std::sync::atomic::AtomicUsize);

impl Wake for WakeCount {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn sibling_tool_completes_while_spawn_admission_is_pending() {
    let program = prepared();
    let inner = Arc::new(ScriptedHost::new("turn", Scope::session()));
    inner.load(&program);
    inner.op("agents.spawn", Ok(Value::text("task-one")));
    inner.tool(
        "sibling",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text("sibling-complete")),
    );
    let gate = Arc::new(SpawnGate::default());
    let host = Arc::new(PendingSpawnHost {
        inner: Arc::clone(&inner),
        gate: Arc::clone(&gate),
        spawn_attempts: Mutex::default(),
        spawn_answers: Mutex::default(),
        tools: Mutex::default(),
    });
    let evaluation = ratio::evaluate_with(
        Arc::clone(&program),
        program
            .find_root("main.ratio", "spawn_and_call_sibling")
            .unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &inner.session(),
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .expect("workflow starts");
    let mut evaluation = Box::pin(evaluation);
    let wake = Arc::new(WakeCount(std::sync::atomic::AtomicUsize::new(0)));
    let waker = Waker::from(Arc::clone(&wake));
    let mut context = Context::from_waker(&waker);

    assert!(matches!(
        evaluation.as_mut().poll(&mut context),
        Poll::Pending
    ));
    assert!(!gate.is_released(), "spawn admission remains parked");
    let spawn_attempts = lock(&host.spawn_attempts);
    assert_eq!(
        spawn_attempts.len(),
        1,
        "the first spawn reached the host once"
    );
    let (spawn_key, spawn_op, spawn_width) = &spawn_attempts[0];
    assert!(
        *spawn_width >= 2,
        "spawn runs in the configured width-two frame"
    );
    assert_eq!(&*spawn_op.builtin, "agents.spawn");
    assert_eq!(
        spawn_op
            .args
            .iter()
            .find(|(name, _)| &**name == "brief")
            .unwrap()
            .1
            .as_text(),
        Some("first task"),
    );
    drop(spawn_attempts);

    let sibling_tools = lock(&host.tools);
    assert_eq!(
        sibling_tools.len(),
        1,
        "the sibling tool completes before spawn is released"
    );
    let sibling = &sibling_tools[0];
    assert_eq!(sibling.builtin, "tools.call_tool");
    assert_eq!(sibling.name, "sibling");
    assert!(
        sibling.width >= 2,
        "the sibling runs in the same width-two frame"
    );
    assert_eq!(
        sibling.arguments.field("call_id").and_then(Value::as_text),
        Some("sibling-call"),
    );
    assert_ne!(
        &sibling.key, spawn_key,
        "sibling and spawn retain distinct effect identities"
    );
    drop(sibling_tools);
    let seen = inner.seen();
    assert_eq!(
        seen.len(),
        1,
        "the sibling tool reached its terminal host result"
    );
    assert!(
        seen[0].finished.is_some(),
        "sibling completed while spawn stayed pending"
    );

    gate.release();
    let finished = ratio::block_on(evaluation);
    assert!(matches!(finished.outcome, Outcome::Returned(_)));
    assert_eq!(
        lock(&host.spawn_answers).as_slice(),
        [Value::text("task-one")],
        "the pending spawn keeps its task identity",
    );
    assert_eq!(
        lock(&host.spawn_attempts).len(),
        1,
        "the pending effect is not duplicated"
    );
    assert_eq!(
        lock(&host.tools).len(),
        1,
        "the sibling tool is not duplicated"
    );
    assert_eq!(
        inner
            .operations()
            .iter()
            .filter(|operation| &*operation.builtin == "agents.spawn")
            .count(),
        1,
        "max_agents: 1 refuses the second spawn before host dispatch",
    );
    assert!(
        wake.0.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "release wakes the pending evaluation"
    );
}
