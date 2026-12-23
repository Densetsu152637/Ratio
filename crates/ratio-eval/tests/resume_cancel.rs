//! S4 cancellation at the replay barrier, using actual version 10 recording prefixes.

mod support;

use std::future::{pending, poll_fn, ready};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ratio_eval::frame::{FrameCtx, Scope};
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [7; 32];

#[derive(Default)]
struct Appended(Mutex<Vec<String>>);

impl TapeSink for Appended {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct ReissueTool;
impl Resolver for ReissueTool {
    fn tool(&self, _: &FrameCtx, _: &EffectKey, _: &ToolInvocation) -> Resolution<ToolOutcome> {
        Resolution::Reissue
    }
}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.tool("read_file", ToolClass::abort(false), Behaviour::Never);
    host.approval(true);
    host
}

fn evaluate(program: &Arc<Prepared>, host: &Arc<ScriptedHost>, tape: &Arc<TapeHost>) {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("start evaluation")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    let finished = support::with_timeout(move || ratio_eval::block_on(evaluation));
    assert!(
        matches!(finished.outcome, Outcome::Returned(ref value) if value.as_text() == Some("winner")),
        "{finished:?}; divergence: {:?}",
        tape.divergence(),
    );
}

fn recorded(program: &Arc<Prepared>, host: &Arc<ScriptedHost>) -> String {
    recorded_with_host(program, host, Arc::clone(host) as Arc<dyn Host>)
}

fn recorded_with_host(
    program: &Arc<Prepared>,
    scripted: &Arc<ScriptedHost>,
    recording_host: Arc<dyn Host>,
) -> String {
    let tape = Arc::new(TapeHost::record(
        recording_host,
        RecordOptions::new(KEY).unwrap().mode(RecordMode::Full),
    ));
    evaluate(program, scripted, &tape);
    tape.tape()
}

fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_once(&format!("\"{name}\":\""))?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

fn through_winner_steps(recording: &str, winner: usize) -> String {
    let mut lines = Vec::new();
    for line in recording.lines() {
        assert_ne!(
            field(line, "ev"),
            Some("race_won"),
            "winner must have completed"
        );
        lines.push(line);
        if field(line, "ev") == Some("steps")
            && field(line, "branch").is_some_and(|branch| branch.ends_with(&format!(".b{winner}")))
        {
            return lines.join("\n");
        }
    }
    panic!("missing winner steps: {recording}");
}

fn resume_cut(
    program: &Arc<Prepared>,
    prefix: &str,
    seed: u64,
    open_count: usize,
) -> (Arc<ScriptedHost>, Vec<String>, Vec<String>) {
    let host = host();
    let sink = Arc::new(Appended::default());
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&host) as Arc<dyn Host>,
            prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Full,
                since_start: Duration::ZERO,
                limit: None,
                permute: Some(seed),
            },
            Arc::clone(&sink) as Arc<dyn TapeSink>,
            Arc::new(ReissueTool),
        )
        .expect("restart prefix stages"),
    );
    let open_keys = tape.open_calls();
    assert_eq!(open_keys.len(), open_count, "{prefix}");
    assert!(!tape.live());
    assert_eq!(sink.0.lock().unwrap().as_slice(), &[] as &[String]);
    evaluate(program, &host, &tape);
    assert!(tape.live());
    assert_eq!(tape.divergence(), None);
    let events = sink.0.lock().unwrap().clone();
    assert_eq!(
        events.first().and_then(|line| field(line, "ev")),
        Some("resume")
    );
    assert!(tape.tape().starts_with(prefix), "resume rewrote its prefix");
    (host, events, open_keys)
}

fn resume(
    program: &Arc<Prepared>,
    prefix: &str,
    seed: u64,
    open_count: usize,
) -> (Arc<ScriptedHost>, Vec<String>, Vec<String>) {
    let result = resume_cut(program, prefix, seed, open_count);
    assert_eq!(
        result
            .1
            .iter()
            .filter(|line| field(line, "ev") == Some("race_won"))
            .count(),
        1,
    );
    result
}

#[test]
fn deferred_winner_suppresses_unissued_calls_approvals_and_outputs() {
    for loser in [
        r#"let _ = tools.read_file("discarded")"#,
        r#"let _ = session.request_approval("discarded")"#,
        r#"session.emit("discarded", json.parse("null"))"#,
    ] {
        let program = support::prepared(&format!(
            r#"
fn main() -> Str {{
  let won = race {{ "winner"; {{ {loser}; "loser" }} }}
  session.emit("survived", json.parse("null"))
  won
}}
"#,
        ));
        let prefix = through_winner_steps(&recorded(&program, &host()), 0);
        assert!(!prefix.contains("discarded"), "{prefix}");
        for seed in 0..16 {
            let (host, events, _) = resume(&program, &prefix, seed, 0);
            assert!(host.seen().is_empty(), "{loser} escaped for seed {seed}");
            assert!(host.asked().is_empty(), "{loser} escaped for seed {seed}");
            let outputs = host.events();
            assert_eq!(outputs.len(), 1, "{loser}, seed {seed}");
            assert!(
                outputs[0]
                    .args
                    .iter()
                    .any(|(_, value)| value.as_text() == Some("survived"))
            );
            assert!(
                events.iter().all(|line| field(line, "ev") != Some("issue")),
                "{loser}, seed {seed}: {events:?}",
            );
        }
    }
}

#[test]
fn cancelled_open_call_is_ended_without_a_new_live_callback() {
    let program = support::prepared(
        r#"
fn main() -> Str {
  race { { tools.read_file("stale"); "loser" }; "winner" }
}
"#,
    );
    let original = host();
    original.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Approval(ratio_eval::Value::text("obsolete answer")),
    );
    let recording = recorded(&program, &original);
    let pending = original.pending_approvals();
    assert_eq!(pending.len(), 1, "fixture requires a live callback");
    let stale = &pending[0].1;
    assert_eq!(original.seen().len(), 1, "fixture requires an issued tool");
    let prefix = through_winner_steps(&recording, 1);

    for seed in 0..16 {
        let (host, events, keys) = resume(&program, &prefix, seed, 1);
        assert!(
            host.seen().is_empty(),
            "cancelled call reissued for seed {seed}"
        );
        let outcomes: Vec<_> = events
            .iter()
            .filter(|line| field(line, "ev") == Some("ended"))
            .map(|line| (field(line, "key"), field(line, "outcome")))
            .collect();
        assert_eq!(outcomes, [(Some(keys[0].as_str()), Some("interrupted"))]);
        assert!(events.iter().all(|line| field(line, "ev") != Some("issue")));
    }
    assert!(
        !stale.answer(true, false),
        "an old approval callback was accepted"
    );
}

fn child_skipped(line: &str, parent: &str) -> bool {
    field(line, "ev") == Some("skipped")
        && field(line, "construct")
            .and_then(|construct| construct.strip_prefix(parent))
            .is_some_and(|suffix| suffix.starts_with("|c"))
}

fn cut_before_child_skips(recording: &str, point: &str) -> (String, String) {
    let lines: Vec<_> = recording.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        if field(line, "ev") != Some(point) {
            continue;
        }
        let parent = field(line, "branch").expect("cancellation has a branch");
        if lines[index + 1..]
            .iter()
            .any(|line| child_skipped(line, parent))
        {
            assert!(
                !lines[..index]
                    .iter()
                    .any(|line| child_skipped(line, parent))
            );
            return (lines[..=index].join("\n"), parent.to_owned());
        }
    }
    panic!("no {point} before a child skip: {recording}");
}

// time.sleep also has a real-clock fallback. Keep it beyond the fixture watchdog.
const CHILD_GATE_DELAY: Duration = Duration::from_secs(60);

fn has_open_child_path(args: &[(Arc<str>, Value)]) -> bool {
    args.iter()
        .any(|(name, value)| name.as_ref() == "path" && value.as_text() == Some("open child"))
}

struct ChildGatedHost {
    scripted: Arc<ScriptedHost>,
    start: Instant,
    child_pending: CancelToken,
    advanced: Arc<AtomicBool>,
}

impl ChildGatedHost {
    fn new(scripted: Arc<ScriptedHost>) -> Self {
        Self {
            scripted,
            start: Instant::now(),
            child_pending: CancelToken::new(),
            advanced: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl Host for ChildGatedHost {
    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        let open_child = call.tool.as_ref() == "read_file" && has_open_child_path(&call.args);
        let mut running = Arc::clone(&self.scripted).call_tool(frame, cx, call);
        if !open_child {
            return running;
        }
        let child_pending = self.child_pending.clone();
        Box::pin(poll_fn(move |cx| {
            // ScriptedHost records entry on its first poll, after the call is admitted.
            let result = running.as_mut().poll(cx);
            if !child_pending.is_cancelled() {
                assert!(
                    result.is_pending(),
                    "the open child returned on its first poll"
                );
                child_pending.cancel();
            }
            result
        }))
    }

    fn now(&self) -> Instant {
        if self.advanced.load(Ordering::Relaxed) {
            self.start + CHILD_GATE_DELAY
        } else {
            self.start
        }
    }

    fn timer(&self, at: Instant) -> HostFuture<()> {
        if at <= self.now() {
            return Box::pin(ready(()));
        }
        if at > self.start + CHILD_GATE_DELAY {
            return Box::pin(pending());
        }
        let child_pending = self.child_pending.clone();
        let advanced = Arc::clone(&self.advanced);
        Box::pin(async move {
            child_pending.cancelled().await;
            advanced.store(true, Ordering::Relaxed);
        })
    }

    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        request: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.scripted).generate(frame, cx, request)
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
        request: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        Arc::clone(&self.scripted).chat(frame, cx, conv, request)
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.scripted.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.scripted.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        Arc::clone(&self.scripted).operate(frame, cx, op)
    }

    fn approve(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        request: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        Arc::clone(&self.scripted).approve(frame, cx, request)
    }

    fn seed(&self) -> [u8; 32] {
        self.scripted.seed()
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.scripted.emit(frame, event)
    }
}

#[test]
fn parent_cancellation_is_replayed_before_its_pending_children_are_released() {
    let children = r#"
    let _ = par {
      { session.emit("prefix child", json.parse("null")); tools.read_file("open child") };
      tools.read_file("unstarted child")
    }
"#;
    let delay = CHILD_GATE_DELAY.as_secs();
    let cases = [
        (
            "cancel",
            format!(
                r#"
fn main() -> Str {{
  race {{
    {{ with {{ limits: {{ width: 1 }} }} {{ {children} "loser" }} }};
    {{ time.sleep({delay}s); "winner" }}
  }}
}}
"#,
            ),
        ),
        (
            "timeout",
            format!(
                r#"
fn main() -> Str {{
  with {{ limits: {{ width: 1 }} }} {{
    with timeout {delay}s {{
      {children}
      "loser"
    }} else {{ "winner" }}
  }}
}}
"#,
            ),
        ),
    ];

    for (point, source) in cases {
        let program = support::prepared(&source);
        let original = host();
        let gated = Arc::new(ChildGatedHost::new(Arc::clone(&original)));
        let recording_host = Arc::clone(&gated) as Arc<dyn Host>;
        let recording = recorded_with_host(&program, &original, recording_host);
        assert!(
            gated.advanced.load(Ordering::Relaxed),
            "{point}: cancellation clock never fired"
        );
        assert_eq!(
            original.events().len(),
            1,
            "{point}: missing recorded child emit"
        );
        let calls = original.seen();
        assert_eq!(
            calls.len(),
            1,
            "{point}: expected only the open child: {calls:?}"
        );
        assert!(
            has_open_child_path(&calls[0].args),
            "{point}: expected the open child, got {calls:?}"
        );
        let (prefix, parent) = cut_before_child_skips(&recording, point);

        for seed in 0..16 {
            let (host, joined, keys) = resume_cut(&program, &prefix, seed, 1);
            // Replay may park the queued child at its first suspension before switching.
            // A parked child is cancelled instead of recorded as skipped.
            assert!(joined.iter().any(|line| {
                field(line, "ev") == Some("ended")
                    && field(line, "key") == Some(keys[0].as_str())
                    && field(line, "outcome") == Some("interrupted")
            }));
            assert!(
                host.seen().is_empty(),
                "{point}, seed {seed}: child tool ran"
            );
            assert!(
                host.events().is_empty(),
                "{point}, seed {seed}: child emitted live"
            );
            assert!(
                !joined.iter().any(|line| {
                    field(line, "ev") == Some(point)
                        && field(line, "branch") == Some(parent.as_str())
                }),
                "{point}, seed {seed}: cancellation was recorded twice",
            );
        }
    }
}

fn drain_host() -> Arc<ScriptedHost> {
    let host = host();
    host.tool(
        "write_file",
        ToolClass::drain(Duration::from_secs(60)),
        Behaviour::After(Duration::from_millis(300), Value::unit()),
    );
    host
}

#[test]
fn a_reparented_drain_keeps_its_charge_and_discarded_reply_across_ended() {
    let program = support::prepared(
        r#"
harness inner() -> Str {
  tools.write_file("/w/deep", "slow")
  "loser"
}
harness outer() -> Str { inner() }
fn main() -> Str { race { outer(); "winner" } }
"#,
    );
    let original = drain_host();
    let recording = recorded(&program, &original);
    assert_eq!(original.seen().len(), 1);
    let lines: Vec<_> = recording.lines().collect();
    let ended = lines
        .iter()
        .position(|line| {
            field(line, "ev") == Some("ended") && field(line, "outcome") == Some("drained")
        })
        .expect("recorded discarded reply");
    let key = field(lines[ended], "key").expect("drain key");
    let digest = field(lines[ended], "digest").expect("discarded reply digest");
    let entry = ended - 1;
    assert_eq!(field(lines[entry], "e"), Some(key));
    assert!(
        lines[..entry].iter().any(|line| {
            field(line, "ev") == Some("reparent") && field(line, "key") == Some(key)
        })
    );
    let complete = lines[..entry]
        .iter()
        .find(|line| field(line, "ev") == Some("complete") && field(line, "key") == Some(key))
        .expect("recorded drain charge");
    assert!(complete.contains("\"tool_calls\":1"), "{complete}");

    for cut in [entry, ended] {
        let prefix = lines[..=cut].join("\n");
        let host = drain_host();
        let sink = Arc::new(Appended::default());
        let tape = Arc::new(
            TapeHost::resume(
                Arc::clone(&host) as Arc<dyn Host>,
                &prefix,
                ResumeOptions {
                    redaction_key: KEY,
                    mode: RecordMode::Full,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: Some(1),
                },
                sink,
                Arc::new(ReissueTool),
            )
            .expect("discarded reply prefix stages"),
        );
        evaluate(&program, &host, &tape);
        assert!(tape.live(), "cut {cut}");
        assert!(host.seen().is_empty(), "drain ran again for cut {cut}");
        assert_eq!(tape.divergence(), None);
        let joined = tape.tape();
        assert!(joined.starts_with(&prefix));
        assert_eq!(joined.lines().last(), recording.lines().last());
        let events = |event| {
            joined
                .lines()
                .filter(|line| field(line, "ev") == Some(event) && field(line, "key") == Some(key))
                .collect::<Vec<_>>()
        };
        assert_eq!(events("complete"), [*complete], "cut {cut}");
        let endings = events("ended");
        assert_eq!(endings.len(), 1, "cut {cut}");
        assert_eq!(field(endings[0], "outcome"), Some("drained"));
        assert_eq!(field(endings[0], "digest"), Some(digest));
        assert_eq!(
            joined
                .lines()
                .filter(|line| field(line, "e") == Some(key))
                .count(),
            1,
            "cut {cut}"
        );

        let replay_host = drain_host();
        let replay = Arc::new(
            TapeHost::replay(
                Arc::clone(&replay_host) as Arc<dyn Host>,
                &joined,
                ReplayOptions {
                    redaction_key: Some(KEY),
                    ..ReplayOptions::default()
                },
            )
            .expect("joined drain tape verifies"),
        );
        evaluate(&program, &replay_host, &replay);
        assert_eq!(replay.divergence(), None);
        assert!(replay_host.seen().is_empty());
    }
}

fn debit<'a>(line: &'a str, name: &str) -> &'a str {
    line.split_once(&format!("\"{name}\":{{"))
        .and_then(|(_, after)| after.split_once('}'))
        .map(|(contents, _)| contents)
        .expect("debit object")
}

#[test]
fn second_resume_completes_a_cancelled_hold_after_its_ended_cut() {
    let program = support::prepared(
        r#"
fn main() -> Str {
  race { { tools.read_file("cancelled"); "loser" }; "winner" }
}
"#,
    );
    let original = recorded(&program, &host());
    let first_prefix = through_winner_steps(&original, 1);
    let (first_host, first_append, keys) = resume(&program, &first_prefix, 0, 1);
    assert!(first_host.seen().is_empty());

    let key = keys[0].as_str();
    let ended = first_append
        .iter()
        .position(|line| {
            field(line, "ev") == Some("ended")
                && field(line, "key") == Some(key)
                && field(line, "outcome") == Some("interrupted")
        })
        .expect("interrupted cancellation marker");
    let owed = &first_append[ended + 1];
    assert_eq!(field(owed, "ev"), Some("complete"));
    assert_eq!(field(owed, "key"), Some(key));
    let held = first_prefix
        .lines()
        .find(|line| field(line, "ev") == Some("admit") && field(line, "key") == Some(key))
        .expect("original admission");
    let expected = debit(held, "held");
    assert!(expected.contains("\"tool_calls\":1"), "{held}");
    assert_eq!(debit(owed, "actual"), expected);

    let second_prefix = format!("{first_prefix}\n{}", first_append[..=ended].join("\n"));
    let (second_host, second_append, _) = resume_cut(&program, &second_prefix, 0, 0);
    assert!(second_host.seen().is_empty());
    assert!(second_host.asked().is_empty());
    assert!(second_host.operations().is_empty());
    assert!(second_host.model_calls().is_empty());
    assert!(second_host.events().is_empty());
    assert!(
        second_append
            .iter()
            .all(|line| { !matches!(field(line, "ev"), Some("admit" | "issue" | "ended")) })
    );

    let joined = format!("{second_prefix}\n{}", second_append.join("\n"));
    let completions: Vec<_> = joined
        .lines()
        .filter(|line| field(line, "ev") == Some("complete"))
        .collect();
    assert_eq!(completions.len(), 1, "{joined}");
    assert_eq!(field(completions[0], "key"), Some(key));
    assert_eq!(debit(completions[0], "actual"), expected);
    let replay_host = host();
    let replay = TapeHost::replay(
        Arc::clone(&replay_host) as Arc<dyn Host>,
        &joined,
        ReplayOptions {
            redaction_key: Some(KEY),
            ..ReplayOptions::default()
        },
    )
    .expect("joined tape loads for complete verification");
    assert_eq!(replay.divergence(), None, "{joined}");
}
