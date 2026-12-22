//! R-27 T1 and T8 over the existing replay fixtures.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use ratio_eval::frame::FrameCtx;
use ratio_eval::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, Digest, EffectCtx, EffectKey,
    FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef, ModelRequest,
    ModelResponse, Operation, RatioEvent, TokenCount, ToolClass, ToolInvocation, ToolOutcome,
};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{
    RecordMode, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{Finished, Labels, Prepared, Value};

use super::{Setup, fixture, host, kind, opts, shown, start, support};

const KEY: [u8; 32] = [7; 32];
const EXPECTATIONS: &str = include_str!("../../../../conformance/replay/resume-expectations.txt");

type Answer<T> = Result<T, HostError>;

#[derive(Clone)]
enum Attempt<T> {
    Started,
    Committed(Answer<T>),
}

#[derive(Clone, Default)]
struct History {
    tools: BTreeMap<EffectKey, Attempt<ToolOutcome>>,
    operations: BTreeMap<EffectKey, Attempt<Value>>,
    started_b: bool,
}

fn resolve<T: Clone>(answer: Option<&Attempt<T>>) -> Resolution<T> {
    match answer {
        None => Resolution::Reissue,
        Some(Attempt::Committed(answer)) => Resolution::Answer(answer.clone()),
        Some(Attempt::Started) => panic!("started fixture call has no committed answer"),
    }
}

impl Resolver for History {
    fn tool(&self, _: &FrameCtx, key: &EffectKey, _: &ToolInvocation) -> Resolution<ToolOutcome> {
        resolve(self.tools.get(key))
    }

    fn operation(&self, _: &FrameCtx, key: &EffectKey, _: &Operation) -> Resolution<Value> {
        resolve(self.operations.get(key))
    }
}

struct Probe {
    scripted: Arc<ScriptedHost>,
    history: Arc<Mutex<History>>,
}

impl Probe {
    fn fresh(setup: Setup, history: History) -> Arc<Self> {
        let scripted = host(setup, 0);
        if history.started_b {
            // The retry fixture consumed the transient answer before the cut.
            scripted.tool(
                "read_file",
                ToolClass::abort(false),
                Behaviour::PerArg(vec![
                    ("a".into(), vec![Ok(Value::text("A"))]),
                    ("b".into(), vec![Ok(Value::text("B"))]),
                    ("c".into(), vec![Ok(Value::text("C"))]),
                ]),
            );
        }
        Arc::new(Self {
            scripted,
            history: Arc::new(Mutex::new(history)),
        })
    }
}

impl Host for Probe {
    fn call_tool(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Answer<ToolOutcome>> {
        Box::pin(async move {
            let key = cx.key.clone();
            {
                let mut past = self.history.lock().unwrap();
                assert!(
                    past.tools.insert(key.clone(), Attempt::Started).is_none(),
                    "a tool actually started more than once"
                );
                past.started_b |=
                    call.args.first().and_then(|(_, value)| value.as_text()) == Some("b");
            }
            let answer = Arc::clone(&self.scripted).call_tool(frame, cx, call).await;
            self.history
                .lock()
                .unwrap()
                .tools
                .insert(key, Attempt::Committed(answer.clone()));
            answer
        })
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Answer<Value>> {
        assert_eq!(&*op.builtin, "meta.setting");
        let key = cx.key.clone();
        assert!(
            self.history
                .lock()
                .unwrap()
                .operations
                .insert(key.clone(), Attempt::Started)
                .is_none(),
            "an operation actually started more than once"
        );
        // This fixture's setting lookup commits synchronously. Capture its answer before
        // returning a future, even if the caller never gets to poll that future.
        let mut future = Arc::clone(&self.scripted).operate(frame, cx, op);
        let mut context = Context::from_waker(Waker::noop());
        let Poll::Ready(answer) = future.as_mut().poll(&mut context) else {
            panic!("the fixture's setting answer must already be committed");
        };
        self.history
            .lock()
            .unwrap()
            .operations
            .insert(key, Attempt::Committed(answer.clone()));
        Box::pin(std::future::ready(answer))
    }

    fn tool_class(&self, frame: &FrameCtx, tool: &str) -> ToolClass {
        self.scripted.tool_class(frame, tool)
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

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.scripted.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.scripted.source_labels(frame, builtin, args)
    }

    fn generate(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ModelRequest,
    ) -> HostFuture<Answer<ModelResponse>> {
        panic!("no model effects in the replay corpus");
    }

    fn count_tokens(
        self: Arc<Self>,
        _: FrameCtx,
        _: Option<EffectCtx>,
        _: ModelRef,
        _: Countable,
    ) -> HostFuture<Answer<TokenCount>> {
        panic!("no tokenizer effects in the replay corpus");
    }

    fn embed(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: Vec<Labelled<String>>,
        _: Option<ModelRef>,
    ) -> HostFuture<Answer<Vec<Vec<f32>>>> {
        panic!("no embedding effects in the replay corpus");
    }

    fn resolve_model(&self, _: &FrameCtx, _: &ModelRef) -> Answer<ModelCard> {
        panic!("no model resolution in the replay corpus");
    }

    fn chat(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ConvId,
        _: ChatRequest,
    ) -> HostFuture<Answer<ModelResponse>> {
        panic!("no chat in the replay corpus");
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Answer<ConvId> {
        self.scripted.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Answer<Digest> {
        self.scripted.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Answer<Labels> {
        self.scripted.conversation_labels(frame, conv)
    }

    fn approve(
        self: Arc<Self>,
        _: FrameCtx,
        _: EffectCtx,
        _: ApprovalRequest,
    ) -> HostFuture<Answer<bool>> {
        panic!("no approval effects in the replay corpus");
    }

    fn emit(&self, _: &FrameCtx, _: RatioEvent) -> Answer<()> {
        panic!("no output effects in the replay corpus");
    }
}

#[derive(Clone)]
struct Line {
    text: String,
    history: History,
}

struct Journal {
    history: Arc<Mutex<History>>,
    lines: Mutex<Vec<Line>>,
}

impl Journal {
    fn new(probe: &Probe) -> Arc<Self> {
        Arc::new(Self {
            history: Arc::clone(&probe.history),
            lines: Mutex::default(),
        })
    }

    fn take(&self) -> Vec<Line> {
        std::mem::take(&mut *self.lines.lock().unwrap())
    }
}

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        let history = self.history.lock().unwrap().clone();
        self.lines.lock().unwrap().push(Line {
            text: line.to_owned(),
            history,
        });
        Ok(())
    }
}

fn text(lines: &[Line]) -> String {
    lines
        .iter()
        .map(|line| line.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn evaluate(program: &Arc<Prepared>, probe: &Probe, tape: &Arc<TapeHost>) -> Finished {
    probe.scripted.load(program);
    let evaluation = start(
        program,
        Arc::clone(tape) as Arc<dyn Host>,
        &probe.scripted.session(),
    )
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(evaluation))
}

struct Case<'a> {
    name: &'a str,
    setup: Setup,
    expected: &'a str,
    cuts: &'a str,
    expected_starts: Option<(usize, usize)>,
}

impl Case<'_> {
    fn check(&self, program: &Prepared, run: &Finished) {
        if let Some(error) = self.expected.strip_prefix("error ") {
            let detail = match &run.outcome {
                ratio_eval::Outcome::Raised(error) => error.message().unwrap_or_default(),
                ratio_eval::Outcome::Returned(_) => String::new(),
            };
            assert_eq!(kind(program, run), error, "{}: {detail}", self.name);
        } else {
            assert_eq!(shown(program, run), self.expected, "{}", self.name);
        }
    }

    fn record(&self, program: &Arc<Prepared>) -> Vec<Line> {
        let probe = Probe::fresh(self.setup, History::default());
        let journal = Journal::new(&probe);
        let tape = Arc::new(TapeHost::record_to(
            Arc::clone(&probe) as Arc<dyn Host>,
            opts(),
            Arc::clone(&journal) as Arc<dyn TapeSink>,
        ));
        self.check(program, &evaluate(program, &probe, &tape));
        assert!(tape.resumable(), "{}", self.name);
        let lines = journal.take();
        let end = lines.last().expect("the recording ends");
        assert!(end.text.starts_with(r#"{"end":"#), "{}", self.name);
        lines
    }

    fn resume(&self, program: &Arc<Prepared>, prefix: &[Line], end: &str, seed: u64) -> Vec<Line> {
        let history = &prefix.last().expect("an unfinished prefix").history;
        let probe = Probe::fresh(self.setup, history.clone());
        let journal = Journal::new(&probe);
        let prefix_text = text(prefix);
        let tape = Arc::new(
            TapeHost::resume(
                Arc::clone(&probe) as Arc<dyn Host>,
                &prefix_text,
                ResumeOptions {
                    redaction_key: KEY,
                    mode: RecordMode::Default,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: Some(seed),
                },
                Arc::clone(&journal) as Arc<dyn TapeSink>,
                Arc::new(history.clone()),
            )
            .unwrap_or_else(|error| panic!("{} cut {}: {error}", self.name, prefix.len())),
        );
        assert!(!tape.live(), "{}", self.name);
        assert!(tape.divergence().is_none(), "{}", self.name);
        self.check(program, &evaluate(program, &probe, &tape));
        assert!(tape.live() && tape.resumable(), "{}", self.name);
        assert!(tape.divergence().is_none(), "{}", self.name);

        let appended = journal.take();
        let marker = appended.first().expect("the continuation starts");
        assert!(marker.text.contains(r#""ev":"resume""#), "{}", self.name);
        assert!(marker.history.tools.keys().eq(history.tools.keys()));
        assert!(
            marker
                .history
                .operations
                .keys()
                .eq(history.operations.keys())
        );
        assert_eq!(
            appended.last().expect("joined end").text,
            end,
            "{}",
            self.name
        );
        let mut joined = prefix.to_vec();
        joined.extend(appended);
        assert!(
            tape.tape()
                .lines()
                .eq(joined.iter().map(|line| line.text.as_str())),
            "{} cut {}: sink and tape differ",
            self.name,
            prefix.len()
        );
        self.replay(program, &text(&joined), seed + 101);
        joined
    }

    fn replay(&self, program: &Arc<Prepared>, joined: &str, seed: u64) {
        let probe = Probe::fresh(self.setup, History::default());
        let tape = Arc::new(
            TapeHost::replay(
                Arc::clone(&probe) as Arc<dyn Host>,
                joined,
                ReplayOptions {
                    redaction_key: Some(KEY),
                    permute: Some(seed),
                    ..ReplayOptions::default()
                },
            )
            .unwrap_or_else(|error| panic!("{} joined replay: {error}", self.name)),
        );
        // Replay construction verifies the complete tape. Evaluating also checks
        // consumption, including the final digest, under a different answer order.
        assert!(tape.divergence().is_none(), "{}", self.name);
        self.check(program, &evaluate(program, &probe, &tape));
        assert!(tape.divergence().is_none(), "{}", self.name);
        let history = probe.history.lock().unwrap();
        assert!(history.tools.is_empty() && history.operations.is_empty());
    }
}

#[test]
fn conformance_resume_files() {
    let dir = super::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/replay");
    let mut corpus: Vec<_> = std::fs::read_dir(&dir)
        .expect("the replay corpus")
        .map(|entry| entry.expect("a corpus entry").path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "ratio")
        })
        .map(|path| path.file_name().unwrap().to_str().unwrap().to_owned())
        .collect();
    corpus.sort();
    let mut covered = Vec::new();

    for row in EXPECTATIONS
        .lines()
        .filter(|row| !row.starts_with('#') && !row.is_empty())
    {
        let mut fields = row.split('|');
        let name = fields.next().expect("fixture name");
        let cuts = fields.next().expect("cut selection");
        let expected = fields.next().expect("terminal expectation");
        let expected_starts = fields.next().map(|field| {
            let (tools, operations) = field.split_once(',').expect("tool and operation counts");
            (
                tools.parse().expect("tool starts"),
                operations.parse().expect("operation starts"),
            )
        });
        assert!(fields.next().is_none());
        let source = std::fs::read_to_string(dir.join(name))
            .expect("the fixture source")
            .replace("\r\n", "\n");
        let setup = source
            .lines()
            .find_map(|line| line.strip_prefix("// fixture: "))
            .map(fixture)
            .expect("the fixture host");
        let case = Case {
            name,
            setup,
            expected,
            cuts,
            expected_starts,
        };
        check_cuts(&case, &support::prepared(&source));
        covered.push(name);
    }
    covered.sort_unstable();
    let expected_coverage: Vec<_> = corpus.iter().map(String::as_str).collect();
    assert_eq!(covered, expected_coverage);
}

fn check_cuts(case: &Case<'_>, program: &Arc<Prepared>) {
    let original = case.record(program);
    let (end, unfinished) = original.split_last().expect("recorded lines");
    let cuts = match case.cuts {
        "all" => (1..=unfinished.len()).collect::<Vec<_>>(),
        "boundary" => vec![1, unfinished.len()],
        other => panic!("unknown cut selection {other}"),
    };
    assert!(unfinished.len() > 1);
    if case.cuts == "all" {
        let history = &end.history;
        let starts = (history.tools.len(), history.operations.len());
        assert_eq!(
            starts,
            case.expected_starts.expect("an exact start count"),
            "{}",
            case.name
        );
    }
    for cut in cuts {
        let joined = case.resume(program, &unfinished[..cut], &end.text, 7);
        if cut == 1 {
            // Recut once per fixture, after newly appended material and before the end.
            let second_prefix = &joined[..joined.len() - 1];
            assert!(second_prefix.len() > cut);
            let twice = case.resume(program, second_prefix, &end.text, 23);
            assert_eq!(
                twice
                    .iter()
                    .filter(|line| line.text.contains(r#""ev":"resume""#))
                    .count(),
                2,
                "{}",
                case.name
            );
        }
    }
}
