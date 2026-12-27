//! R-27 T8 cuts at specific non-entry lines in actual journals.

mod support;

use std::collections::BTreeSet;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Waker};
use std::time::{Duration, Instant};

use ratio_eval::control::SessionStore;
use ratio_eval::frame::{Card, FrameCtx, Location, Scope};
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
    WallClock,
};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Evaluation, Labels, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [17; 32];
const SEEDS: [u64; 2] = [3, 17];

const SEQUENTIAL: &str = r#"
state: { count: Int } = { count: 7 }

fn remember() -> Int {
  cached("value", || par_map([23], |i: Int| cached("value", || i))[0])
}

fn main() -> Int {
  with { budget: { tool_calls: 5 } } {
    let _ = time.now()
    time.sleep(1ms)
    let a = remember()
    let b = remember()
    let _ = tools.read_file("before-output")
    session.emit("progress", json.parse("1"))
    let _ = tools.read_file("after-output")
    session.emit("progress", json.parse("2"))
    state.get().count + a + b + spent().tool_calls
  }
}
"#;

const MODEL_DECISIONS: &str = r#"
fn pass() -> Check<Example<Str>> { { name: "pass", run: |_: Example<Str>| true } }

fn main() -> Bool {
  let fitted = model.fit(prompt { instruct "Answer." }, 1000, model: "m")
  let e = model.verify_example({ input: "sample", output: "example", tags: ["tag"] }, [pass()])
  let pool = model.example_pool::<Str>([e], model: "m")
  let _ = model.examples(pool, "unused", k: 1, by: ExampleSelect.tagged, tags: ["tag"])
  fitted.tokens > 0
}
"#;

const DECISIONS: &str = include_str!("resume_width/cases.ratio");

const SKIP: &str = r#"
fn main() -> Str {
  with { limits: { width: 1 } } {
    race { "winner"; { tools.read_file("must-not-run"); "loser" } }
  }
}
"#;

const TIMEOUT: &str = r"
fn main() -> Int {
  with timeout 30s { time.sleep(120s); 1 } else { 2 }
}
";

// T8 admission cases (cap, refuse, wait) have dedicated joined/admission tests.
// cache_wait, cache_promote and cache_leave need producer/waiter fixtures.
const SEQUENTIAL_KINDS: &[&str] = &[
    "frame",
    "clock",
    "reading",
    "cache_miss",
    "cache_done",
    "cache_cycle",
    "cache_hit",
    "state",
    "sleep",
    "out",
];

struct ObservedReads(Vec<EffectKey>);

impl Resolver for ObservedReads {
    fn tool(
        &self,
        _: &FrameCtx,
        key: &EffectKey,
        call: &ToolInvocation,
    ) -> Resolution<ToolOutcome> {
        assert_eq!(&*call.tool, "read_file");
        if self.0.contains(key) {
            Resolution::Unknown
        } else {
            Resolution::Reissue
        }
    }
}

#[derive(Clone)]
struct Line {
    text: String,
    tools_started: Vec<EffectKey>,
}

struct Journal {
    host: Arc<AuditedHost>,
    lines: Mutex<Vec<Line>>,
    inherited_starts: Vec<EffectKey>,
}

impl Journal {
    fn new(host: &Arc<AuditedHost>, prefix: &[Line]) -> Self {
        Self {
            host: Arc::clone(host),
            lines: Mutex::new(prefix.to_vec()),
            inherited_starts: prefix
                .last()
                .map_or_else(Vec::new, |line| line.tools_started.clone()),
        }
    }

    fn lines(&self) -> Vec<Line> {
        self.lines.lock().expect("journal").clone()
    }
}

impl TapeSink for Journal {
    fn append(&self, text: &str) -> Result<(), TapeError> {
        let mut tools_started = self.inherited_starts.clone();
        tools_started.extend(self.host.starts());
        self.lines.lock().expect("journal").push(Line {
            text: text.to_owned(),
            tools_started,
        });
        Ok(())
    }
}

struct AuditedHost {
    inner: Arc<ScriptedHost>,
    starts: Mutex<Vec<EffectKey>>,
}

impl AuditedHost {
    fn starts(&self) -> Vec<EffectKey> {
        self.starts.lock().expect("tool audit").clone()
    }
}

impl Host for AuditedHost {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.inner).generate(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<TokenCount, HostError>> {
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model)
    }

    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        // The scheduler can drop the returned future before polling it.
        self.starts.lock().expect("tool audit").push(cx.key.clone());
        Arc::clone(&self.inner).call_tool(frame, cx, call)
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.inner.tool_class(frame, tool)
    }

    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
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
        Arc::clone(&self.inner).chat(frame, cx, conv, req)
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
        Arc::clone(&self.inner).operate(frame, cx, op)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        Arc::clone(&self.inner).approve(frame, cx, req)
    }

    fn now(&self) -> Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> WallClock {
        self.inner.wall_clock()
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

fn host() -> Arc<AuditedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.instant_timer().tool(
        "read_file",
        ToolClass::abort(true),
        Behaviour::Reply(Value::text("synthetic file")),
    );
    host.card(ModelCard {
        name: Arc::from("m"),
        location: Location::Local,
        card: Card {
            window: Some(8000),
            max_output: Some(100),
            ..Card::default()
        },
    });
    Arc::new(AuditedHost {
        inner: host,
        starts: Mutex::new(Vec::new()),
    })
}

fn evaluation(
    program: &Arc<Prepared>,
    entry: &str,
    host: &AuditedHost,
    tape: &Arc<TapeHost>,
) -> Evaluation {
    host.inner.load(program);
    ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", entry).expect("fixture entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.inner.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("evaluation starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>)
    .with_store(Arc::new(SessionStore::new(KEY).expect("session store")))
}

fn returned(program: &Arc<Prepared>, entry: &str, evaluation: Evaluation, expected: &str) {
    match support::with_timeout(move || ratio_eval::block_on(evaluation)).outcome {
        Outcome::Returned(value) => assert_eq!(ratio_eval::to_json_text(program, &value), expected),
        Outcome::Raised(error) => panic!(
            "{entry} raised {}: {}",
            error.kind(program),
            error.message().unwrap_or_default()
        ),
    }
}

fn event(line: &str) -> Option<&str> {
    if line.starts_with(r#"{"out":"#) {
        return Some("out");
    }
    let (_, tail) = line.strip_prefix(r#"{"seq":"#)?.split_once(r#","ev":""#)?;
    tail.split_once('"').map(|(kind, _)| kind)
}

fn text(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn checkpoints(lines: &[Line], kind: &str) -> Vec<usize> {
    let cuts: Vec<_> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| (event(&line.text) == Some(kind)).then_some(index + 1))
        .collect();
    assert!(!cuts.is_empty(), "fixture must record {kind}");
    cuts
}

fn assert_started_once(before: &[EffectKey], after: &AuditedHost) {
    let mut starts: BTreeSet<_> = before.iter().cloned().collect();
    assert_eq!(starts.len(), before.len(), "duplicate in recording");
    for key in after.starts() {
        assert!(starts.insert(key), "duplicate tool start after cut");
    }
}

struct Fixture {
    program: Arc<Prepared>,
    entry: &'static str,
    expected: &'static str,
}

impl Fixture {
    fn new(source: &str, entry: &'static str, expected: &'static str) -> Self {
        Self {
            program: support::prepared(source),
            entry,
            expected,
        }
    }

    fn run(&self, host: &AuditedHost, tape: &Arc<TapeHost>) {
        assert_eq!(tape.divergence(), None, "before {}", self.entry);
        returned(
            &self.program,
            self.entry,
            evaluation(&self.program, self.entry, host, tape),
            self.expected,
        );
        assert_eq!(tape.divergence(), None, "after {}", self.entry);
    }

    fn start_recording(host: &Arc<AuditedHost>, journal: &Arc<Journal>) -> Arc<TapeHost> {
        Arc::new(TapeHost::record_to(
            Arc::clone(host) as Arc<dyn Host>,
            RecordOptions::new(KEY)
                .expect("recording key")
                .mode(RecordMode::Full),
            Arc::clone(journal) as Arc<dyn TapeSink>,
        ))
    }

    fn record(&self, host: &Arc<AuditedHost>) -> Vec<Line> {
        let journal = Arc::new(Journal::new(host, &[]));
        self.run(host, &Self::start_recording(host, &journal));
        journal.lines()
    }

    fn resume(&self, prefix: &[Line], seed: u64) -> (Vec<Line>, Arc<AuditedHost>) {
        self.resume_after(prefix, seed, Duration::ZERO)
    }

    fn resume_after(
        &self,
        prefix: &[Line],
        seed: u64,
        since_start: Duration,
    ) -> (Vec<Line>, Arc<AuditedHost>) {
        let host = host();
        let journal = Arc::new(Journal::new(&host, prefix));
        let recorded_starts = &prefix.last().expect("nonempty prefix").tools_started;
        let tape = Arc::new(
            TapeHost::resume(
                Arc::clone(&host) as Arc<dyn Host>,
                &text(prefix),
                ResumeOptions {
                    redaction_key: KEY,
                    mode: RecordMode::Full,
                    since_start,
                    limit: None,
                    permute: Some(seed),
                },
                Arc::clone(&journal) as Arc<dyn TapeSink>,
                Arc::new(ObservedReads(recorded_starts.clone())),
            )
            .expect("valid unfinished prefix"),
        );
        assert!(!tape.live(), "before evaluation");
        self.run(&host, &tape);
        assert!(tape.live(), "evaluation reached the barrier");

        let joined = journal.lines();
        let cut = prefix.len();
        assert_eq!(
            text(&joined[..cut]),
            text(prefix),
            "preserved journal prefix"
        );
        assert_eq!(event(&joined[cut].text), Some("resume"));
        assert!(tape.resumable(), "sink accepted the continuation");
        assert_started_once(recorded_starts, &host);
        (joined, host)
    }

    fn assert_replays(&self, joined: &[Line], seed: u64) {
        let host = host();
        let replay = Arc::new(
            TapeHost::replay(
                Arc::clone(&host) as Arc<dyn Host>,
                &text(joined),
                ReplayOptions {
                    redaction_key: Some(KEY),
                    permute: Some(seed),
                    ..ReplayOptions::default()
                },
            )
            .expect("joined journal parses"),
        );
        // The divergence checks in run also check the Complete-mode verification.
        self.run(&host, &replay);
        assert_eq!(host.starts().len(), 0, "replay started a live tool");
        assert_eq!(host.inner.events().len(), 0, "replay emitted live output");
        assert_eq!(
            host.inner.count_calls(),
            0,
            "replay consulted the tokenizer"
        );
    }
}

fn check_kinds(fixture: &Fixture, recorded: &[Line], kinds: &[&str]) {
    let terminal = recorded.last().expect("terminal line");
    let end = &terminal.text;
    assert!(end.starts_with(r#"{"end":"#));
    for &kind in kinds {
        let matching_cuts = checkpoints(recorded, kind);
        for &cut in &matching_cuts {
            let (joined, live) = fixture.resume(&recorded[..cut], SEEDS[0]);
            if terminal.tools_started.is_empty() {
                assert_eq!(
                    live.starts().len(),
                    0,
                    "{} started a tool after {kind} cut {cut}",
                    fixture.entry
                );
            }
            assert_eq!(
                &joined.last().expect("terminal line").text,
                end,
                "terminal digest after {kind} cut {cut}"
            );
            assert_eq!(
                checkpoints(&joined, kind).len(),
                matching_cuts.len(),
                "lost or duplicated {kind} after cut {cut}"
            );
            let prefix_outputs = recorded[..cut]
                .iter()
                .filter(|line| event(&line.text) == Some("out"))
                .count();
            let original_outputs = recorded
                .iter()
                .filter(|line| event(&line.text) == Some("out"))
                .count();
            assert_eq!(
                live.inner.events().len(),
                original_outputs - prefix_outputs,
                "{kind}"
            );
            fixture.assert_replays(&joined, SEEDS[1]);
        }
    }
}

#[test]
fn sequential_non_entry_lines_bridge_to_live_execution() {
    let fixture = Fixture::new(SEQUENTIAL, "main", "55");
    let recording_host = host();
    let recorded = fixture.record(&recording_host);
    assert_eq!(recording_host.starts().len(), 2);
    assert_eq!(recording_host.inner.events().len(), 2);
    check_kinds(&fixture, &recorded, SEQUENTIAL_KINDS);

    // Restart again after an output that was appended by the first continuation.
    let cut = checkpoints(&recorded, "out")[0];
    let (joined, live) = fixture.resume(&recorded[..cut], SEEDS[0]);
    let further_cut = checkpoints(&joined, "out")[1];
    assert!(further_cut > cut + 1);
    let (resumed_again, live_again) = fixture.resume(&joined[..further_cut], SEEDS[1]);
    assert_eq!(live.starts().len(), 1, "the suffix starts its read");
    assert_eq!(
        live_again.starts().len(),
        0,
        "second resume reissued a read"
    );
    assert_eq!(
        live_again.inner.events().len(),
        0,
        "second resume repeated output"
    );
    assert_eq!(checkpoints(&resumed_again, "resume").len(), 2);
    assert_eq!(
        resumed_again.last().unwrap().text,
        recorded.last().unwrap().text
    );
    fixture.assert_replays(&resumed_again, SEEDS[0]);
}

#[test]
fn fit_and_select_decisions_are_consumed_at_the_cut() {
    let fixture = Fixture::new(MODEL_DECISIONS, "main", "true");
    let recorded = fixture.record(&host());
    check_kinds(&fixture, &recorded, &["fit", "select"]);
}

#[test]
fn parallel_decision_lines_survive_the_join() {
    let cases: &[(&str, &[&str], &str)] = &[
        ("race_case", &["race_won", "cancel"], r#""winner""#),
        ("fail_case", &["par_failed"], "true"),
        ("fold_case", &["fold"], "1"),
    ];
    for &(entry, kinds, expected) in cases {
        let fixture = Fixture::new(DECISIONS, entry, expected);
        let recording_host = host();
        recording_host.inner.jitter(42);
        let recorded = fixture.record(&recording_host);
        check_kinds(&fixture, &recorded, kinds);
    }
}

#[test]
fn skipped_race_branch_never_starts_after_its_cut() {
    let fixture = Fixture::new(SKIP, "main", r#""winner""#);
    let recording_host = host();
    let recorded = fixture.record(&recording_host);
    assert_eq!(recording_host.starts().len(), 0);
    check_kinds(&fixture, &recorded, &["skipped", "steps"]);
}

#[test]
fn timeout_produced_by_downtime_is_consumed_on_second_resume() {
    let fixture = Fixture::new(TIMEOUT, "main", "2");
    let original_host = host();
    original_host.inner.frozen_timer();
    let journal = Arc::new(Journal::new(&original_host, &[]));
    let tape = Fixture::start_recording(&original_host, &journal);
    let mut evaluation = evaluation(&fixture.program, fixture.entry, &original_host, &tape);
    assert!(
        Pin::new(&mut evaluation)
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
    );
    let interrupted = journal.lines();
    drop(evaluation);
    assert_eq!(checkpoints(&interrupted, "sleep"), [interrupted.len()]);

    let downtime = Duration::from_secs(45);
    let timer_cut = checkpoints(&interrupted, "timer")[0];
    let (from_timer, _) = fixture.resume_after(&interrupted[..timer_cut], SEEDS[1], downtime);
    assert_eq!(checkpoints(&from_timer, "timer").len(), 1);
    assert_eq!(checkpoints(&from_timer, "timeout").len(), 1);
    fixture.assert_replays(&from_timer, SEEDS[0]);

    let (joined, _) = fixture.resume_after(&interrupted, SEEDS[0], downtime);
    let timeout_cut = checkpoints(&joined, "timeout")[0];
    assert!(timeout_cut > interrupted.len() + 1);
    let (again, _) = fixture.resume_after(&joined[..timeout_cut], SEEDS[1], downtime);
    assert_eq!(checkpoints(&again, "resume").len(), 2);
    assert_eq!(checkpoints(&again, "timeout").len(), 1);
    assert_eq!(again.last().unwrap().text, joined.last().unwrap().text);
    fixture.assert_replays(&again, SEEDS[0]);
}
