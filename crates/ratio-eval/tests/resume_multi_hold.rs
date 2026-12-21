//! Journal cuts between the reservations of an actual batched embedding.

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
use ratio_eval::{CancelToken, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [7; 32];
const EMBED: &str = r#"
fn main() -> [Vector] {
  with { budget: { model_calls: 4 } } {
    let texts = list.map(list.range(0, 17), |i: Int| text.repeat("ab", i + 1))
    model.embed(texts)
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
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    });
    host
}

fn evaluate(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> String {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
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

fn event_positions(lines: &[String], event: &str) -> Vec<usize> {
    let event = format!("\"ev\":\"{event}\"");
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| line.contains(&event).then_some(index))
        .collect()
}

fn amounts<'a>(line: &'a str, field: &str) -> &'a str {
    line.split_once(&format!("\"{field}\":{{"))
        .and_then(|(_, tail)| tail.split_once('}'))
        .expect("reservation amounts")
        .0
}

#[test]
fn resumed_embedding_completes_each_held_batch_once_and_readmits_both() {
    let program = support::prepared(EMBED);
    let journal = Arc::new(Journal::default());
    let inner = host();
    let recording = Arc::new(TapeHost::record_to(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("redaction key"),
        Arc::clone(&journal) as Arc<dyn TapeSink>,
    ));
    let original = evaluate(&program, &inner, &recording);
    assert!(original.starts_with("[[2.0],"), "{original}");
    let lines = journal.0.lock().expect("journal lock");
    let admits = event_positions(&lines, "admit");
    let completes = event_positions(&lines, "complete");
    assert_eq!(admits.len(), 2, "one reservation per batch");
    assert_eq!(completes.len(), 2);
    assert!(admits[1] < completes[0]);

    for (held_index, &position) in admits.iter().enumerate() {
        let held = held_index + 1;
        let prefix = &lines[..=position];
        let inner = host();
        let journal = Arc::new(Journal(Mutex::new(prefix.to_vec())));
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
                Arc::clone(&journal) as Arc<dyn TapeSink>,
                Arc::new(DefaultResolver),
            )
            .unwrap_or_else(|error| panic!("{held} held: {error}")),
        );
        assert_eq!(evaluate(&program, &inner, &resume), original, "{held} held");
        assert!(resume.live(), "{held} held");

        let joined = journal.0.lock().expect("journal lock");
        let resumed = &joined[prefix.len()..];
        let interrupts = event_positions(resumed, "interrupted");
        let readmits = event_positions(resumed, "admit");
        let charges = event_positions(resumed, "complete");
        assert_eq!(interrupts.len(), 1, "{held} held");
        assert!(resumed[interrupts[0]].contains("\"how\":\"reissued\""));
        assert_eq!(readmits.len(), 2, "{held} held");
        assert_eq!(charges.len(), held + 2, "{held} held");
        assert!(interrupts[0] < charges[0] && charges[held - 1] < readmits[0]);
        assert!(readmits[1] < charges[held]);
        for (&charge, &admit) in charges[..held].iter().zip(&admits[..held]) {
            assert_eq!(
                amounts(&resumed[charge], "actual"),
                amounts(&lines[admit], "held"),
                "{held} held"
            );
        }
        for (&charge, &complete) in charges[held..].iter().zip(&completes) {
            assert_eq!(
                amounts(&resumed[charge], "actual"),
                amounts(&lines[complete], "actual"),
                "{held} held"
            );
        }
        assert_eq!(
            joined
                .iter()
                .filter(|line| line.starts_with("{\"e\":"))
                .count(),
            1,
            "{held} held"
        );

        let inner = host();
        let replay = Arc::new(
            TapeHost::replay(
                Arc::clone(&inner) as Arc<dyn Host>,
                &joined.join("\n"),
                ReplayOptions {
                    redaction_key: Some(KEY),
                    ..ReplayOptions::default()
                },
            )
            .unwrap_or_else(|error| panic!("joined tape with {held} held: {error}")),
        );
        assert_eq!(evaluate(&program, &inner, &replay), original, "{held} held");
        assert!(replay.divergence().is_none(), "{held} held");
    }
}
