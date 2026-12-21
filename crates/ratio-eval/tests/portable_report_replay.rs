//! A portable report's fallback extraction is tied to the model selected by its frame.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [7; 32];
const PLAIN_REPORT: &str = "Two examples were reviewed.";
const ORIGINAL_MODEL: &str = "extractor-a";
const CHANGED_MODEL: &str = "extractor-b";

const SOURCE: &str = r#"
type Finding = { count: Int }
fn portable(model_id: Str) -> Untrusted<Finding> {
  with { model: ModelRef.Named { id: model_id } } {
    agents.delegate_report::<Finding>("Count examples", opts: { tags: ["wf:test"] })
  }
}
"#;

fn fake_host(reply: &str) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.refuse_typed_agent_reports();
    for model in [ORIGINAL_MODEL, CHANGED_MODEL] {
        host.card(ModelCard {
            name: Arc::from(model),
            location: Location::Local,
            card: Card::default(),
        });
    }
    host.op(
        "agents.delegate",
        Ok(Value::record(vec![
            ("ok", Value::bool(true)),
            ("report", Value::text(PLAIN_REPORT)),
        ])
        .unwrap()),
    );
    host.reply(reply, Labels::NONE);
    host
}

fn run(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>, model: &str) -> Outcome {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "portable").unwrap(),
        vec![Value::text(model)],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .unwrap()
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(evaluation)).outcome
}

fn assert_report_count(outcome: Outcome, expected: i64) {
    let Outcome::Returned(report) = outcome else {
        panic!("expected a portable report, got {outcome:?}");
    };
    assert_eq!(report.field("count").unwrap().as_int(), Some(expected));
}

#[test]
fn portable_extraction_replays_only_with_the_recorded_frame_model() {
    let program = support::prepared(SOURCE);
    let live = fake_host(r#"{"count":2}"#);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new(KEY).unwrap(),
    ));
    assert_report_count(run(&program, &live, &recording, ORIGINAL_MODEL), 2);
    let calls = live.model_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(&*calls[0].builtin, "model.extract");
    assert_eq!(&*calls[0].model.0, ORIGINAL_MODEL);
    let recorded = recording.tape();

    for lenient in [false, true] {
        for model in [ORIGINAL_MODEL, CHANGED_MODEL] {
            let isolated = fake_host(r#"{"count":99}"#);
            let replay = Arc::new(
                TapeHost::replay(
                    Arc::clone(&isolated) as Arc<dyn Host>,
                    &recorded,
                    ReplayOptions {
                        lenient,
                        ..ReplayOptions::default()
                    },
                )
                .unwrap(),
            );
            let outcome = run(&program, &isolated, &replay, model);
            assert!(
                isolated.model_calls().is_empty(),
                "{model}, lenient={lenient}"
            );
            assert!(
                isolated.operations().is_empty(),
                "{model}, lenient={lenient}"
            );
            if model == ORIGINAL_MODEL {
                assert_eq!(replay.divergence(), None);
                assert_report_count(outcome, 2);
            } else {
                assert!(
                    matches!(outcome, Outcome::Raised(_)),
                    "expected divergence for {model}, lenient={lenient}, got {outcome:?}"
                );
                assert!(
                    replay.divergence().is_some(),
                    "missing tape divergence for {model}, lenient={lenient}"
                );
            }
        }
    }
}

#[derive(Default)]
struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().unwrap().push(line.to_owned());
        Ok(())
    }
}

struct NoReconciliation;
impl Resolver for NoReconciliation {}

fn recorded_delegate_prefix(lines: &[String]) -> &[String] {
    let issue = lines
        .iter()
        .find(|line| line.contains(r#""ev":"issue""#) && line.contains(r#""b":"agents.delegate""#))
        .expect("plain delegation issue");
    let (_, key) = issue.split_once(r#""key":""#).expect("issue key");
    let (key, _) = key.split_once('"').expect("end of issue key");
    let entry = format!(r#"{{"e":"{key}","#);
    let answered = lines
        .iter()
        .position(|line| line.starts_with(&entry))
        .expect("plain delegation answer");
    &lines[..=answered]
}

#[test]
fn portable_resume_extracts_a_recorded_plain_report_without_relaunching() {
    let program = support::prepared(SOURCE);
    let original = fake_host(r#"{"count":2}"#);
    let journal = Arc::new(Journal::default());
    let recording = Arc::new(TapeHost::record_to(
        Arc::clone(&original) as Arc<dyn Host>,
        RecordOptions::new(KEY).unwrap(),
        Arc::clone(&journal) as Arc<dyn TapeSink>,
    ));
    assert_report_count(run(&program, &original, &recording, ORIGINAL_MODEL), 2);
    assert_eq!(original.operations().len(), 1);

    // Cut at the delegate answer, before the program can issue its extraction.
    let prefix = recorded_delegate_prefix(&journal.0.lock().unwrap()).to_vec();
    let resumed = fake_host(r#"{"count":3}"#);
    let continuation = Arc::new(Journal(Mutex::new(prefix.clone())));
    let resume = Arc::new(
        TapeHost::resume(
            Arc::clone(&resumed) as Arc<dyn Host>,
            &prefix.join("\n"),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::clone(&continuation) as Arc<dyn TapeSink>,
            Arc::new(NoReconciliation),
        )
        .expect("valid prefix with a completed plain delegate"),
    );
    assert!(resume.open_calls().is_empty());
    assert_report_count(run(&program, &resumed, &resume, ORIGINAL_MODEL), 3);
    assert!(resume.live());
    assert_eq!(resume.divergence(), None);
    assert!(
        resumed.operations().is_empty(),
        "delegate must not relaunch"
    );
    let calls = resumed.model_calls();
    assert_eq!(calls.len(), 1, "unissued extraction runs once");
    assert_eq!(&*calls[0].builtin, "model.extract");
    assert_eq!(&*calls[0].model.0, ORIGINAL_MODEL);
    assert!(calls[0].rendered.canonical().contains(PLAIN_REPORT));

    let joined = continuation.0.lock().unwrap().join("\n");
    let isolated = fake_host(r#"{"count":99}"#);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&isolated) as Arc<dyn Host>,
            &joined,
            ReplayOptions {
                redaction_key: Some(KEY),
                ..ReplayOptions::default()
            },
        )
        .expect("joined journal can replay"),
    );
    assert_report_count(run(&program, &isolated, &replay, ORIGINAL_MODEL), 3);
    assert_eq!(replay.divergence(), None);
    assert!(isolated.operations().is_empty());
    assert!(isolated.model_calls().is_empty());
}
