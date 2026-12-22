use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio::frame::{FrameCtx, Scope};
use ratio::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
};
use ratio::tape::{RecordMode, RecordOptions, Tape, TapeError};
use ratio::{
    CancelToken, Host, Labels, Limits, Outcome, Prepared, Resolution, Resolver, ResumeOptions,
    ScriptedHost, TapeHost, TapeSink, Value,
};

const KEY: [u8; 32] = [19; 32];
const SPAWN: &str = "agents.spawn_as";
const JOIN: &str = "agents.join_as";
const TASK: &str = "review-42";
const TITLE: &str = "original report";
const SOURCE: &str = r#"
import std:workflow

type Review = { title: Str }
fn review() -> Untrusted<Review> {
  workflow.agent({
    run: "run", phase: "inspect", label: "runtime", profile: "critic",
    tier: strong, access: write, budget: { tokens: 2000 },
  }, |opts| agents.delegate_as::<Review>("review the source", opts: opts))
}
"#;

#[derive(Default)]
struct IssueLog(Mutex<Vec<String>>);

impl TapeSink for IssueLog {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

fn issue_matches(line: &str, key: &EffectKey, builtin: &str) -> bool {
    line.contains(r#""ev":"issue""#)
        && line.contains(&format!(r#""key":"{key}""#))
        && line.contains(&format!(r#""b":"{builtin}""#))
}

#[derive(Clone)]
struct Attempt {
    key: EffectKey,
    issue: u64,
    op: Operation,
    task: String,
    answer: Value,
}

fn join_task(op: &Operation) -> Option<&str> {
    op.args
        .iter()
        .find(|(name, _)| &**name == "task")
        .and_then(|(_, task)| task.as_text())
}

struct JournalHost {
    inner: Arc<ScriptedHost>,
    issues: Arc<IssueLog>,
    attempts: Mutex<Vec<Attempt>>,
}

// Forward the ordinary host behavior and capture the complete operation identity at dispatch.
macro_rules! forward_to_script {
    ($(fn $name:ident(&self $(, $arg:ident: $ty:ty)*) $(-> $ret:ty)?;)*) => {
        $(fn $name(&self $(, $arg: $ty)*) $(-> $ret)? {
            self.inner.$name($($arg),*)
        })*
    };
    ($(fn $name:ident(self: Arc<Self> $(, $arg:ident: $ty:ty)*) -> $ret:ty;)*) => {
        $(fn $name(self: Arc<Self> $(, $arg: $ty)*) -> $ret {
            self.inner.clone().$name($($arg),*)
        })*
    };
}

impl Host for JournalHost {
    forward_to_script! {
        fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError>;
        fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass;
        fn offers_typed_agent_reports(&self) -> bool;
        fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool;
        fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels;
        fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError>;
        fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError>;
        fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError>;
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
        fn call_tool(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, call: ToolInvocation) -> HostFuture<Result<ToolOutcome, HostError>>;
        fn chat(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, conv: ConvId, req: ChatRequest) -> HostFuture<Result<ModelResponse, HostError>>;
        fn approve(self: Arc<Self>, frame: FrameCtx, cx: EffectCtx, req: ApprovalRequest) -> HostFuture<Result<bool, HostError>>;
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        Box::pin(async move {
            let key = cx.key.clone();
            let answer = self.inner.clone().operate(frame, cx, op.clone()).await?;
            if matches!(&*op.builtin, SPAWN | JOIN) {
                let task = if &*op.builtin == SPAWN {
                    answer.as_text()
                } else {
                    join_task(&op)
                }
                .expect("typed operation has a task ID")
                .to_owned();
                let log = self.issues.0.lock().unwrap();
                let line = log
                    .iter()
                    .rev()
                    .find(|line| issue_matches(line, &key, &op.builtin))
                    .expect("operation reached the host after the issue was written");
                let issue = line
                    .split_once(r#""seq":"#)
                    .unwrap()
                    .1
                    .split([',', '}'])
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                self.attempts.lock().unwrap().push(Attempt {
                    key,
                    issue,
                    op,
                    task,
                    answer: answer.clone(),
                });
            }
            Ok(answer)
        })
    }
}

type RecoveryLookup = (EffectKey, Arc<str>, Option<String>);

struct RecoveryJournal {
    program: Arc<Prepared>,
    answer: Option<Attempt>,
    issued_at: u64,
    lookups: Mutex<Vec<RecoveryLookup>>,
}

impl Resolver for RecoveryJournal {
    fn operation(&self, _: &FrameCtx, key: &EffectKey, op: &Operation) -> Resolution<Value> {
        let task = join_task(op);
        self.lookups.lock().unwrap().push((
            key.clone(),
            op.builtin.clone(),
            task.map(str::to_owned),
        ));
        let matched = self.answer.as_ref().filter(|attempt| {
            &attempt.key == key
                && attempt.issue == self.issued_at
                && attempt.op.builtin == op.builtin
                && attempt.op.family == op.family
                && attempt.op.secret == op.secret
                && attempt.op.rendered.is_empty()
                && op.rendered.is_empty()
                && match &*op.builtin {
                    SPAWN => attempt.answer.as_text() == Some(attempt.task.as_str()),
                    JOIN => task == Some(attempt.task.as_str()),
                    _ => false,
                }
                && self.same_arguments(&attempt.op, op)
        });
        match matched {
            Some(attempt) => Resolution::Answer(Ok(attempt.answer.clone())),
            None => Resolution::Unknown,
        }
    }
}

impl RecoveryJournal {
    fn same_arguments(&self, original: &Operation, rebuilt: &Operation) -> bool {
        original.args.len() == rebuilt.args.len()
            && original.args.iter().zip(&rebuilt.args).all(
                |((original_name, original_value), (rebuilt_name, rebuilt_value))| {
                    original_name == rebuilt_name
                        && original_value.labels() == rebuilt_value.labels()
                        && ratio::interp::to_json_text(&self.program, original_value)
                            == ratio::interp::to_json_text(&self.program, rebuilt_value)
                },
            )
    }
}

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let builtin = ratio::StdRegistry::embedded();
    let loaded = ratio::Loader::new(&registry, &builtin)
        .load(&ratio::QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn host(program: &Prepared, issues: Arc<IssueLog>) -> Arc<JournalHost> {
    let inner = Arc::new(ScriptedHost::new("turn", Scope::session()));
    inner.load(program);
    inner.op(SPAWN, Ok(Value::text(TASK)));
    inner.op(
        JOIN,
        Ok(Value::json_from_str(r#"{"title":"original report"}"#, Labels::NONE).unwrap()),
    );
    Arc::new(JournalHost {
        inner,
        issues,
        attempts: Mutex::default(),
    })
}

fn run(program: &Arc<Prepared>, host: &JournalHost, tape: Arc<TapeHost>) -> Outcome {
    let eval = ratio::evaluate_with(
        program.clone(),
        program.find_root("main.ratio", "review").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.inner.session(),
        tape.clone(),
    )
    .unwrap()
    .with_tape(tape);
    ratio::block_on(eval).outcome
}

fn assert_report(program: &Prepared, outcome: Outcome) {
    match outcome {
        Outcome::Returned(report) => {
            assert_eq!(report.field("title").unwrap().as_text(), Some(TITLE));
        }
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

fn assert_interrupted(program: &Prepared, outcome: Outcome) {
    let Outcome::Raised(error) = outcome else {
        panic!("missing evidence unexpectedly returned a report");
    };
    assert_eq!(error.kind(program), "ToolFailed");
    assert!(
        error
            .message()
            .unwrap()
            .contains("before its outcome was known"),
        "{:?}",
        error.message()
    );
}

#[derive(Clone, Copy, Debug)]
enum Evidence {
    Committed,
    Missing,
    WrongTask,
    WrongIssue,
}

impl Evidence {
    fn journal_record(self, mut attempt: Attempt) -> Option<Attempt> {
        match self {
            Self::Committed => {}
            Self::Missing => return None,
            Self::WrongTask => "different-review".clone_into(&mut attempt.task),
            Self::WrongIssue => attempt.issue += 1,
        }
        Some(attempt)
    }
}

fn resume_issued(builtin: &str, evidence: Evidence) {
    let committed = matches!(evidence, Evidence::Committed);
    let program = prepared();
    let source_log = Arc::new(IssueLog::default());
    let original = host(&program, source_log.clone());
    let recording = Arc::new(TapeHost::record_to(
        original.clone(),
        RecordOptions::new(KEY).unwrap(),
        source_log,
    ));
    assert_report(&program, run(&program, &original, recording.clone()));

    let source_attempt = {
        let attempts = original.attempts.lock().unwrap();
        assert_eq!(attempts.len(), 2);
        assert_eq!(
            (&*attempts[0].op.builtin, attempts[0].task.as_str()),
            (SPAWN, TASK),
        );
        assert_eq!(
            (&*attempts[1].op.builtin, attempts[1].task.as_str()),
            (JOIN, TASK),
        );
        attempts
            .iter()
            .find(|attempt| &*attempt.op.builtin == builtin)
            .unwrap()
            .clone()
    };
    let key = source_attempt.key.clone();
    let source_issue = source_attempt.issue;
    let recorded = recording.tape();
    let lines: Vec<_> = recorded.lines().collect();
    let cut = lines
        .iter()
        .position(|line| issue_matches(line, &key, builtin))
        .unwrap();
    let prefix = lines[..=cut].join("\n");

    let continuation = Arc::new(IssueLog::default());
    let resumed_host = host(&program, continuation.clone());
    let resolver = Arc::new(RecoveryJournal {
        program: program.clone(),
        answer: evidence.journal_record(source_attempt),
        issued_at: source_issue,
        lookups: Mutex::default(),
    });
    let resumed = Arc::new(
        TapeHost::resume(
            resumed_host.clone(),
            &prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            continuation,
            resolver.clone(),
        )
        .unwrap(),
    );
    assert_eq!(resumed.open_calls(), [key.to_string()]);
    assert_eq!(
        resumed.prefix_open_issued(&key.to_string()),
        Some(source_issue),
    );

    let outcome = run(&program, &resumed_host, resumed.clone());
    assert!(resumed.live());
    assert!(resumed.divergence().is_none());
    assert_eq!(
        *resolver.lookups.lock().unwrap(),
        [(
            key,
            Arc::from(builtin),
            (builtin == JOIN).then(|| TASK.to_owned()),
        )],
    );
    if committed {
        assert_report(&program, outcome);
    } else {
        assert_interrupted(&program, outcome);
    }

    let live_ops = resumed_host.inner.operations();
    if builtin == SPAWN && committed {
        assert_eq!(live_ops.len(), 1);
        assert_eq!(&*live_ops[0].builtin, JOIN);
        assert_eq!(join_task(&live_ops[0]), Some(TASK));
    } else {
        assert_eq!(
            live_ops.len(),
            0,
            "unexpected live operations after {builtin} with {evidence:?}: {live_ops:?}",
        );
    }
}

#[test]
fn issued_spawn_with_a_committed_answer_joins_the_original_task_once() {
    resume_issued(SPAWN, Evidence::Committed);
}

#[test]
fn issued_spawn_without_a_committed_answer_stays_unknown() {
    resume_issued(SPAWN, Evidence::Missing);
}

#[test]
fn issued_join_with_a_committed_answer_returns_the_original_report() {
    resume_issued(JOIN, Evidence::Committed);
}

#[test]
fn issued_join_without_a_committed_answer_stays_unknown() {
    resume_issued(JOIN, Evidence::Missing);
}

#[test]
fn same_key_journal_records_with_mismatched_identity_stay_unknown() {
    for (builtin, evidence) in [
        (SPAWN, Evidence::WrongIssue),
        (JOIN, Evidence::WrongIssue),
        (JOIN, Evidence::WrongTask),
    ] {
        resume_issued(builtin, evidence);
    }
}
