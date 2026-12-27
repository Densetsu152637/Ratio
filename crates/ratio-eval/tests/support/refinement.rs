//! In-memory scripted Host for live and recorded refinement through the real scheduler.

#[path = "refinement/authority.rs"]
mod authority;

use std::collections::BTreeMap;
use std::future::ready;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ratio_eval::commitments::refinement::{BEGIN, COMMIT, Snapshot};
use ratio_eval::commitments::store::Store;
use ratio_eval::commitments::{CommitmentCaps, KeySet};
use ratio_eval::frame::{Card, FrameCtx, FrameOrigin, Location, Scope, Structured};
use ratio_eval::host::{
    ApprovalRequest, CancelOutcome, ChatRequest, ConvId, ConvSelector, Countable, DeniedBy, Digest,
    EffectCtx, EffectKey, FrameOutcome, Guard, Host, HostError, HostFuture, Labelled, ModelCard,
    ModelRef, ModelRequest, ModelResponse, OpFamily, Operation, RatioEvent, TokenCount, ToolClass,
    ToolInvocation, ToolOutcome,
};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Evaluation, Finished, Labels, Limits, Prepared, Value};

use self::authority::{BoundEffect, COUNT, Journal, MODE, invalid};

pub const CITATION: &str = "tool:report";
const SESSION_ROOT: &str = "turn";

pub fn scope() -> Scope {
    let keys = KeySet::of([Arc::from(COUNT), Arc::from(MODE)]);
    Scope {
        commitments: CommitmentCaps {
            reads: keys.clone(),
            writes: keys,
        },
        ..Scope::session()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Seen {
    Free(EffectKey),
    Locked(EffectKey),
    Begin(EffectKey),
    VerifyBegin(EffectKey),
    Commit(EffectKey),
    VerifyCommit(EffectKey),
}

type OpenFrames = BTreeMap<Arc<str>, Vec<(FrameOrigin, CommitmentCaps)>>;

pub struct RefinementHost {
    pub scripted: Arc<ScriptedHost>,
    turn: u64,
    frames: Mutex<OpenFrames>,
    journal: Arc<Mutex<Journal>>,
    seen: Mutex<Vec<Seen>>,
    private_attempts: AtomicUsize,
}

impl RefinementHost {
    pub fn new(program: &Prepared, scope: Scope, citation: &str) -> Arc<Self> {
        Self::with_tool_revision(program, scope, citation, 1)
    }

    pub fn with_tool_revision(
        program: &Prepared,
        scope: Scope,
        citation: &str,
        revision: u64,
    ) -> Arc<Self> {
        Self::with_journal(
            program,
            scope,
            1,
            Arc::new(Mutex::new(Journal::new(citation, revision))),
        )
    }

    fn with_journal(
        program: &Prepared,
        scope: Scope,
        turn: u64,
        journal: Arc<Mutex<Journal>>,
    ) -> Arc<Self> {
        let frames = BTreeMap::from([(
            Arc::from(SESSION_ROOT),
            vec![(FrameOrigin::Session, scope.commitments.clone())],
        )]);
        let scripted = Arc::new(ScriptedHost::new(SESSION_ROOT, scope));
        scripted.load(program).card(ModelCard {
            name: Arc::from("default"),
            location: Location::Local,
            card: Card {
                max_output: Some(256),
                window: Some(8000),
                local: true,
                structured: Structured::Grammar,
                thinking_cap: true,
                ..Card::default()
            },
        });
        Arc::new(Self {
            scripted,
            turn,
            frames: Mutex::new(frames),
            journal,
            seen: Mutex::new(Vec::new()),
            private_attempts: AtomicUsize::new(0),
        })
    }

    /// Uses the same journal and visible frame path, but a different host-owned turn.
    pub fn another_turn(&self, program: &Prepared) -> Arc<Self> {
        Self::with_journal(
            program,
            self.scripted.session().scope,
            self.turn + 1,
            Arc::clone(&self.journal),
        )
    }

    pub fn store(&self) -> Store {
        self.journal.lock().expect("journal lock").store.clone()
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.seen.lock().expect("transcript lock").clone()
    }

    /// Counts private begin and commit invocations, including futures never polled.
    #[allow(
        dead_code,
        reason = "not every integration target asserts dispatch attempts"
    )]
    pub fn private_attempts(&self) -> usize {
        self.private_attempts.load(Ordering::Relaxed)
    }

    fn observe(&self, seen: Seen) {
        self.seen.lock().expect("transcript lock").push(seen);
    }

    fn authority(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
    ) -> Result<(BoundEffect, CommitmentCaps), HostError> {
        let frames = self.frames.lock().expect("frames lock");
        let Some((origin, caps)) = frames.get(&frame.path).and_then(|stack| stack.last()) else {
            return Err(invalid("no open frame for refinement"));
        };
        if frame.path != key.frame || *origin != frame.origin {
            return Err(invalid("refinement effect does not belong to this frame"));
        }
        Ok((
            BoundEffect {
                turn: self.turn,
                origin: origin.clone(),
                key: key.clone(),
            },
            caps.clone(),
        ))
    }

    fn run_operation(
        &self,
        frame: &FrameCtx,
        cx: &EffectCtx,
        mut op: Operation,
    ) -> Result<Value, HostError> {
        if cx.cancel.is_cancelled() {
            return Err(HostError::Cancelled(CancelOutcome::Aborted));
        }
        if cx.deadline.is_some_and(|deadline| self.now() >= deadline) {
            return Err(HostError::Timeout {
                message: "refinement deadline elapsed".to_owned(),
            });
        }
        Guard::check_operation(&mut op)?;
        let (effect, caps) = self.authority(frame, &cx.key)?;
        let mut journal = self.journal.lock().expect("journal lock");
        journal.ensure_new(&effect)?;
        match op.builtin.as_ref() {
            BEGIN => {
                self.observe(Seen::Begin(cx.key.clone()));
                journal.begin(effect, &caps, &op)
            }
            COMMIT => {
                self.observe(Seen::Commit(cx.key.clone()));
                journal.commit(effect, &caps, &op)
            }
            _ => Err(invalid("unknown private refinement operation")),
        }
    }
}

impl Host for RefinementHost {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        let key = cx.key.clone();
        self.observe(if digest_option(&req).is_some() {
            Seen::Locked(key)
        } else {
            Seen::Free(key)
        });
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

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        Arc::clone(&self.scripted).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.scripted.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        Arc::clone(&self.scripted).call_tool(frame, cx, call)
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
        self.scripted.open_frame(parent, child)?;
        self.frames
            .lock()
            .expect("frames lock")
            .entry(Arc::clone(&child.path))
            .or_default()
            .push((child.origin.clone(), child.scope.commitments.clone()));
        Ok(())
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.scripted.close_frame(frame, outcome);
        let mut frames = self.frames.lock().expect("frames lock");
        if let Some(stack) = frames.get_mut(&frame.path)
            && stack
                .last()
                .is_some_and(|(origin, _)| *origin == frame.origin)
            && frame.origin != FrameOrigin::Session
        {
            stack.pop();
            if stack.is_empty() {
                frames.remove(&frame.path);
            }
        }
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if op.family == OpFamily::Commitments {
            return Box::pin(ready(Err(HostError::Denied {
                by: DeniedBy::Attenuation,
                message: "this fixture gives authority only to private refinement operations"
                    .to_owned(),
            })));
        }
        Arc::clone(&self.scripted).operate(frame, cx, op)
    }

    fn operate_refinement(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        if matches!(op.builtin.as_ref(), BEGIN | COMMIT) {
            self.private_attempts.fetch_add(1, Ordering::Relaxed);
        }
        Box::pin(async move { self.run_operation(&frame, &cx, op) })
    }

    fn refinement_snapshot(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<Arc<Snapshot>, HostError> {
        let (effect, caps) = self.authority(frame, key)?;
        self.observe(Seen::VerifyBegin(key.clone()));
        self.journal
            .lock()
            .expect("journal lock")
            .snapshot(&effect, &caps, op, receipt)
    }

    fn verify_refinement_commit(
        &self,
        frame: &FrameCtx,
        key: &EffectKey,
        op: &Operation,
        receipt: &Value,
    ) -> Result<(), HostError> {
        let (effect, caps) = self.authority(frame, key)?;
        self.observe(Seen::VerifyCommit(key.clone()));
        self.journal
            .lock()
            .expect("journal lock")
            .verify_commit(&effect, &caps, op, receipt)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        Arc::clone(&self.scripted).approve(frame, cx, req)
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

pub fn digest_option(request: &ModelRequest) -> Option<&str> {
    request
        .options
        .iter()
        .find(|(name, _)| name.as_ref() == "~refinement")
        .and_then(|(_, value)| value.as_text())
}

pub fn start(
    program: &Arc<Prepared>,
    name: &str,
    host: &RefinementHost,
    tape: &Arc<TapeHost>,
    cancel: CancelToken,
) -> Evaluation {
    let entry = program.find("main.ratio", name).expect("an entry");
    ratio_eval::evaluate_with(
        Arc::clone(program),
        entry,
        Vec::new(),
        Limits::default(),
        cancel,
        &host.scripted.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("the real evaluator starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>)
}

pub fn record(
    program: &Arc<Prepared>,
    name: &str,
    host: &Arc<RefinementHost>,
) -> (Finished, String) {
    let tape = Arc::new(TapeHost::record(
        Arc::clone(host) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let eval = start(program, name, host, &tape, CancelToken::new());
    (ratio_eval::block_on(eval), tape.tape())
}

pub fn replay(
    program: &Arc<Prepared>,
    name: &str,
    host: &Arc<RefinementHost>,
    text: &str,
    options: ReplayOptions,
) -> (Finished, Arc<TapeHost>) {
    let tape = Arc::new(
        TapeHost::replay(Arc::clone(host) as Arc<dyn Host>, text, options).expect("the tape loads"),
    );
    let eval = start(program, name, host, &tape, CancelToken::new());
    (ratio_eval::block_on(eval), tape)
}
