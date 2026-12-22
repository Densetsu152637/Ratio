use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::host::EffectKey;
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared};

use super::support;
#[path = "fixture/host.rs"]
mod host;
use host::{FixtureHost, Gate};

pub(super) use host::Phase;

const KEY: [u8; 32] = [7; 32];

#[derive(Default)]
pub(super) struct Journal {
    lines: Mutex<Vec<String>>,
    wait_seen: Gate,
}

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        let mut lines = self.lines.lock().unwrap();
        if field(line, "ev") == Some("wait") {
            // Bound a stale release epoch regression before a recursive retry can overflow.
            assert!(
                lines.iter().all(|prior| field(prior, "ev") != Some("wait")),
                "admission retried before the competing effect could release its reservation"
            );
            self.wait_seen.open();
        }
        lines.push(line.to_owned());
        Ok(())
    }
}

pub(super) fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_once(&format!("\"{name}\":\""))?
        .1
        .split_once('"')
        .map(|(value, _)| value)
}

pub(super) fn events(lines: &[String], event: &str, key: &str) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            (field(line, "ev") == Some(event) && field(line, "key") == Some(key)).then_some(index)
        })
        .collect()
}

pub(super) fn entries(lines: &[String], key: &str) -> Vec<usize> {
    lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| {
            (line.starts_with("{\"e\":") && field(line, "e") == Some(key)).then_some(index)
        })
        .collect()
}

fn evaluate(program: &Arc<Prepared>, host: &FixtureHost, tape: &Arc<TapeHost>, expected: &str) {
    host.scripted.load(program);
    let session = host.scripted.session();
    let evaluation = ratio_eval::evaluate_with(
        program.clone(),
        program.find("main.ratio", "main").expect("fixture entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        tape.clone(),
    )
    .expect("fixture starts")
    .with_tape(tape.clone());
    let finished = support::with_timeout(move || ratio_eval::block_on(evaluation));
    assert_eq!(tape.divergence(), None);
    match finished.outcome {
        Outcome::Returned(value) => assert_eq!(ratio_eval::to_json_text(program, &value), expected),
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(program), error.message()),
    }
}

pub(super) struct Trace {
    pub(super) lines: Vec<String>,
    pub(super) embeds: Vec<EffectKey>,
    pub(super) models: Vec<EffectKey>,
    pub(super) operations: Vec<EffectKey>,
    pub(super) admitted_at_cut: Option<usize>,
}

fn trace(host: &FixtureHost, journal: &Journal) -> Trace {
    let lines = journal.lines.lock().unwrap().clone();
    assert!(
        lines
            .last()
            .is_some_and(|line| line.starts_with("{\"end\":"))
    );
    Trace {
        lines,
        embeds: host.embeds.lock().unwrap().clone(),
        models: host.models.lock().unwrap().clone(),
        operations: host.operations.lock().unwrap().clone(),
        admitted_at_cut: None,
    }
}

pub(super) fn record(program: &Arc<Prepared>, phase: Phase, expected: &str) -> Trace {
    let journal = Arc::new(Journal::default());
    let host = Arc::new(FixtureHost::new(phase, journal.clone()));
    let tape = Arc::new(TapeHost::record_to(
        host.clone(),
        RecordOptions::new(KEY).expect("redaction key"),
        journal.clone(),
    ));
    evaluate(program, &host, &tape, expected);
    trace(&host, &journal)
}

pub(super) fn resume(
    program: &Arc<Prepared>,
    prefix: &[String],
    phase: Phase,
    seed: u64,
    resolver: Arc<dyn Resolver>,
    expected: &str,
) -> Trace {
    let journal = Arc::new(Journal {
        lines: Mutex::new(prefix.to_vec()),
        ..Journal::default()
    });
    let host = Arc::new(FixtureHost::new(phase, journal.clone()));
    let tape = Arc::new(
        TapeHost::resume(
            host.clone(),
            &prefix.join("\n"),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: Some(seed),
            },
            journal.clone(),
            resolver,
        )
        .expect("recorded prefix verifies"),
    );
    assert!(!tape.live());
    let final_event = prefix.last().expect("nonempty prefix");
    let admitted_at_cut = (field(final_event, "ev") == Some("admit")).then(|| {
        let key = field(final_event, "key").expect("admission key");
        let base_key = key.split_once('~').map_or(key, |(base, _)| base);
        tape.prefix_admitted_count(base_key)
    });
    evaluate(program, &host, &tape, expected);
    assert!(tape.live());
    let mut trace = trace(&host, &journal);
    trace.admitted_at_cut = admitted_at_cut;
    assert_eq!(&trace.lines[..prefix.len()], prefix);
    assert_eq!(field(&trace.lines[prefix.len()], "ev"), Some("resume"));
    trace
}

pub(super) fn replay(program: &Arc<Prepared>, lines: &[String], expected: &str) {
    let journal = Arc::new(Journal::default());
    let host = Arc::new(FixtureHost::new(Phase::Unblocked, journal));
    let tape = Arc::new(
        TapeHost::replay(
            host.clone(),
            &lines.join("\n"),
            ReplayOptions {
                redaction_key: Some(KEY),
                permute: Some(97),
                lenient: false,
            },
        )
        .expect("joined tape loads in Complete mode"),
    );
    assert_eq!(tape.divergence(), None, "Complete verification failed");
    evaluate(program, &host, &tape, expected);
    assert_eq!(host.embeds.lock().unwrap().len(), 0);
    assert_eq!(host.models.lock().unwrap().len(), 0);
    assert_eq!(host.operations.lock().unwrap().len(), 0);
}
