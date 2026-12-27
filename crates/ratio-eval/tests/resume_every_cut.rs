//! Resume actual journal prefixes, including cuts after the last effect reply.

#[path = "resume_every_cut/audited_host.rs"]
mod audited_host;
#[path = "resume_every_cut/refusal.rs"]
mod refusal;
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::frame::{Card, Location, Prices, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [7; 32];
const WORKFLOW: &str = r#"
harness finish() -> Int {
  with { budget: { steps: 1000 } } { 42 }
}

fn main() -> Int {
  with { budget: { tokens: 10000, cost: $10, model_calls: 8 } } {
    let result = model.cascade::<Str>(prompt { task "fix it" }, tiers: ["m"],
      min_confidence: 0.5, budget: { model_calls: 4, tokens: 5000 })
    finish() + result.tier
  }
}
"#;

#[derive(Default)]
struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().expect("journal lock").push(line.to_owned());
        Ok(())
    }
}

struct DefaultResolver;
impl Resolver for DefaultResolver {}

fn host() -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.card(ModelCard {
        name: Arc::from("m"),
        location: Location::Local,
        card: Card {
            max_output: Some(100),
            window: Some(8000),
            prices: Some(Prices {
                input: 500_000_000,
                output: 1_000_000_000,
            }),
            ..Card::default()
        },
    });
    host.reply("hello there", Labels::NONE);
    host
}

fn run(program: &Arc<Prepared>, inner: &ScriptedHost, tape: &Arc<TapeHost>) -> String {
    inner.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &inner.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    let finished = support::with_timeout(move || ratio_eval::block_on(evaluation));
    match finished.outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(program, &value),
        Outcome::Raised(error) => panic!(
            "raised {}: {}",
            error.kind(program),
            error.message().unwrap_or_default()
        ),
    }
}

fn event_ids<'a>(lines: impl Iterator<Item = &'a str>, event: &str, field: &str) -> Vec<&'a str> {
    let event = format!("\"ev\":\"{event}\"");
    let field = format!("\"{field}\":\"");
    lines
        .filter(|line| line.contains(&event))
        .map(|line| {
            line.split_once(&field)
                .and_then(|(_, tail)| tail.split_once('"'))
                .expect("event identity")
                .0
        })
        .collect()
}

#[test]
fn every_unfinished_prefix_resumes_and_the_joined_journal_replays() {
    let program = support::prepared(WORKFLOW);
    let inner = host();
    let journal = Arc::new(Journal::default());
    let recording = Arc::new(TapeHost::record_to(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("key"),
        Arc::clone(&journal) as Arc<dyn TapeSink>,
    ));
    let original = run(&program, &inner, &recording);
    assert_eq!(original, "42");
    assert_eq!(inner.model_calls().len(), 1);
    let lines = journal.0.lock().expect("journal lock");
    let (end, unfinished) = lines.split_last().expect("recorded journal");
    assert!(end.starts_with("{\"end\":"), "{end}");
    let cap = unfinished
        .iter()
        .position(|line| line.contains("\"ev\":\"cap\""))
        .expect("recorded cascade cap");
    let admit = unfinished
        .iter()
        .position(|line| line.contains("\"ev\":\"admit\""))
        .expect("recorded model hold");
    let reply = unfinished
        .iter()
        .rposition(|line| line.starts_with("{\"e\":"))
        .expect("recorded reply");
    assert!(
        cap < admit && admit < reply,
        "expected cuts during admission"
    );
    assert!(reply + 1 < unfinished.len(), "expected trailing events");
    let ids = |event, field| event_ids(unfinished.iter().map(String::as_str), event, field);
    let caps = ids("cap", "node");
    let frames = ids("frame", "path");
    assert_eq!(caps.len(), 1);
    assert!(frames.len() > 1);

    for cut in 1..=unfinished.len() {
        let prefix = &unfinished[..cut];
        let continuation = Arc::new(Journal(Mutex::new(prefix.to_vec())));
        let inner = host();
        let resume = Arc::new(
            TapeHost::resume(
                Arc::clone(&inner) as Arc<dyn Host>,
                &prefix.join("\n"),
                ResumeOptions {
                    redaction_key: KEY,
                    mode: RecordMode::Default,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: None,
                },
                Arc::clone(&continuation) as Arc<dyn TapeSink>,
                Arc::new(DefaultResolver),
            )
            .unwrap_or_else(|error| panic!("cut {cut} after {}: {error}", prefix[cut - 1])),
        );
        assert!(!resume.live(), "cut {cut}");
        assert_eq!(run(&program, &inner, &resume), original, "cut {cut}");
        assert!(resume.live(), "cut {cut}");
        assert!(resume.divergence().is_none(), "cut {cut}");
        assert_eq!(
            inner.model_calls().len(),
            usize::from(cut <= reply),
            "cut {cut}"
        );

        let joined = continuation.0.lock().expect("journal lock");
        assert_eq!(&joined[..cut], prefix, "cut {cut}");
        assert!(joined[cut].contains("\"ev\":\"resume\""), "cut {cut}");
        assert_eq!(joined.last(), Some(end), "cut {cut}");
        let ids = |event, field| event_ids(joined.iter().map(String::as_str), event, field);
        assert_eq!(ids("cap", "node"), caps, "cut {cut}");
        assert_eq!(ids("frame", "path"), frames, "cut {cut}");
        let inner = host();
        let replayed_host = Arc::new(
            TapeHost::replay(
                Arc::clone(&inner) as Arc<dyn Host>,
                &joined.join("\n"),
                ReplayOptions {
                    redaction_key: Some(KEY),
                    permute: Some(17),
                    ..ReplayOptions::default()
                },
            )
            .unwrap_or_else(|error| panic!("joined tape for cut {cut}: {error}")),
        );
        assert_eq!(run(&program, &inner, &replayed_host), original, "cut {cut}");
        assert!(replayed_host.divergence().is_none(), "cut {cut}");
        assert!(inner.model_calls().is_empty(), "cut {cut}");
    }
}
