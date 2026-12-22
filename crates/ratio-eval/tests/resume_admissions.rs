//! R-27 T8 admission boundaries and T1 host starts across two resumes.

mod support;

#[path = "resume_admissions/host.rs"]
mod host;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use host::{FixtureHost, Kind};
use ratio_eval::host::{EffectKey, Host};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost,
    TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [23; 32];
const SEEDS: [u64; 3] = [1, 6, 29];

const MODEL: &str = r#"
fn main() -> Int {
  model.generate(prompt { task "fixture" })
  42
}
"#;

const EMBED: &str = r#"
fn main() -> Int {
  let texts = list.map(list.range(0, 17), |i: Int| text.repeat("ab", i + 1))
  list.len(model.embed(texts))
}
"#;

const REFUSAL: &str = r"
fn main() -> Int {
  with { budget: { tool_calls: 1 } } {
    let conv = context.current()
    let reply = model.chat(conv)
    tools.dispatch_all(conv, reply.tool_calls)
    42
  }
}
";

#[derive(Default)]
struct Journal(Mutex<Vec<String>>);

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        self.0.lock().expect("journal lock").push(line.to_owned());
        Ok(())
    }
}

struct FixtureResolver;
impl Resolver for FixtureResolver {}

struct Fixture {
    program: Arc<Prepared>,
    lines: Vec<String>,
    end: String,
    result: &'static str,
}

impl Fixture {
    fn record(source: &str, result: &'static str) -> (Self, Vec<(Kind, EffectKey)>) {
        let program = support::prepared(source);
        let host = FixtureHost::new(source == REFUSAL);
        let journal = Arc::new(Journal::default());
        let tape = Arc::new(TapeHost::record_to(
            host.clone(),
            RecordOptions::new(KEY).expect("recording key"),
            journal.clone(),
        ));
        assert_eq!(evaluate(&program, &host, &tape), result);
        let mut lines = journal.0.lock().expect("journal lock").clone();
        let end = lines.pop().expect("recorded terminator");
        assert!(end.starts_with(r#"{"end":"#));
        (
            Self {
                program,
                lines,
                end,
                result,
            },
            host.starts(),
        )
    }

    fn complete_replay(&self, joined: &[String], seed: u64) {
        let host = FixtureHost::new(false);
        let tape = Arc::new(
            TapeHost::replay(
                host.clone(),
                &joined.join("\n"),
                ReplayOptions {
                    redaction_key: Some(KEY),
                    permute: Some(seed),
                    ..ReplayOptions::default()
                },
            )
            .expect("joined tape loads"),
        );
        assert_eq!(
            tape.divergence(),
            None,
            "Complete verification, seed {seed}"
        );
        assert_eq!(evaluate(&self.program, &host, &tape), self.result);
        assert_eq!(tape.divergence(), None, "permuted replay, seed {seed}");
        assert_eq!(host.starts().len(), 0, "replay started a host effect");
    }

    fn resume(
        &self,
        prefix: &[String],
        seed: u64,
        expected_starts: &[(Kind, EffectKey)],
    ) -> Vec<String> {
        let host = FixtureHost::new(false);
        let prefix_text = prefix.join("\n");
        let journal = Arc::new(Journal(Mutex::new(prefix.to_vec())));
        let tape = Arc::new(
            TapeHost::resume(
                host.clone(),
                &prefix_text,
                ResumeOptions {
                    redaction_key: KEY,
                    mode: RecordMode::Default,
                    since_start: Duration::ZERO,
                    limit: None,
                    permute: Some(seed),
                },
                journal.clone(),
                Arc::new(FixtureResolver),
            )
            .expect("prefix verifies"),
        );
        assert!(!tape.live(), "cut must start in replay, seed {seed}");
        assert_eq!(evaluate(&self.program, &host, &tape), self.result);
        assert!(tape.live(), "cut must cross the barrier, seed {seed}");
        assert_eq!(tape.divergence(), None);
        assert_eq!(
            host.starts().as_slice(),
            expected_starts,
            "host starts, seed {seed}"
        );

        let joined = journal.0.lock().expect("journal lock").clone();
        assert_eq!(
            &joined[..prefix.len()],
            prefix,
            "prefix must survive intact"
        );
        assert!(
            event(&joined[prefix.len()], "resume"),
            "missing resume marker"
        );
        assert_eq!(joined.last(), Some(&self.end));
        self.complete_replay(&joined, seed);
        joined
    }

    fn resume_again(&self, joined: &[String], seed: u64) {
        let prefix = &joined[..joined.len() - 1];
        let resumed = self.resume(prefix, seed, &[]);
        let markers = |lines: &[String]| lines.iter().filter(|line| event(line, "resume")).count();
        assert_eq!(markers(joined), 1);
        assert_eq!(markers(&resumed), 2);
    }
}

fn evaluate(program: &Arc<Prepared>, host: &FixtureHost, tape: &Arc<TapeHost>) -> String {
    host.inner.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("entry"),
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.inner.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    match support::with_timeout(move || ratio_eval::block_on(evaluation)).outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(program, &value),
        Outcome::Raised(error) => format!("raised:{}", error.kind(program)),
    }
}

fn event(line: &str, kind: &str) -> bool {
    line.starts_with(r#"{"seq":"#) && line.contains(&format!(r#""ev":"{kind}""#))
}

fn keyed(line: &str, kind: &str, key: &str) -> bool {
    event(line, kind) && line.contains(&format!(r#""key":"{key}""#))
}

fn event_count(lines: &[String], kind: &str, key: &str) -> usize {
    lines.iter().filter(|line| keyed(line, kind, key)).count()
}

fn event_index(lines: &[String], kind: &str, key: &str) -> usize {
    lines
        .iter()
        .position(|line| keyed(line, kind, key))
        .unwrap_or_else(|| panic!("missing {kind} for {key}"))
}

fn sequence(line: &str) -> u64 {
    line.strip_prefix(r#"{"seq":"#)
        .and_then(|tail| tail.split_once(','))
        .expect("sequence field")
        .0
        .parse()
        .expect("numeric sequence")
}

fn assert_entry_count(lines: &[String], key: &str, count: usize) {
    let tag = format!(r#"{{"e":"{key}","#);
    assert_eq!(
        lines.iter().filter(|line| line.starts_with(&tag)).count(),
        count,
        "entries for {key}"
    );
}

#[test]
fn model_wait_without_a_hold_admits_only_after_resume() {
    let (fixture, starts) = Fixture::record(MODEL, "42");
    let [(Kind::Generate, effect)] = starts.as_slice() else {
        panic!("the recording must start exactly one generation");
    };
    let key = effect.to_string();
    let admit = event_index(&fixture.lines, "admit", &key);
    let mut prefix = fixture.lines[..admit].to_vec();
    // Synthetic scheduler boundary: the waiting call has not acquired a reservation.
    let seq = sequence(&fixture.lines[admit]);
    prefix.push(format!(r#"{{"seq":{seq},"ev":"wait","key":"{key}"}}"#));

    for seed in SEEDS {
        let joined = fixture.resume(&prefix, seed, &starts);
        assert_eq!(event_count(&joined, "wait", &key), 1);
        assert_eq!(event_count(&joined, "interrupted", &key), 0);
        assert_eq!(event_count(&joined[prefix.len()..], "admit", &key), 1);
        assert_entry_count(&joined, &key, 1);
        fixture.resume_again(&joined, seed + 1);
    }
}

#[test]
fn embed_giveback_is_open_before_wait_and_parked_after_wait() {
    let (fixture, starts) = Fixture::record(EMBED, "17");
    let [(Kind::Embed, effect)] = starts.as_slice() else {
        panic!("the recording must start exactly one embedding");
    };
    let key = effect.to_string();
    let subkey = format!("{key}~1");
    let admit = event_index(&fixture.lines, "admit", &key);
    assert_eq!(event_index(&fixture.lines, "admit", &subkey), admit + 1);
    let mut prefix = fixture.lines[..=admit].to_vec();
    let seq = sequence(&fixture.lines[admit]) + 1;
    // The first batch was admitted, but the second waited. Give back the first
    // reservation before appending the wait, without starting an embedding.
    prefix.push(format!(
        r#"{{"seq":{seq},"ev":"complete","key":"{key}","actual":{{}}}}"#
    ));
    let before_wait = prefix.len();
    let seq = seq + 1;
    prefix.push(format!(r#"{{"seq":{seq},"ev":"wait","key":"{key}"}}"#));

    for (cut, interrupted) in [(before_wait, 1), (prefix.len(), 0)] {
        for seed in SEEDS {
            let joined = fixture.resume(&prefix[..cut], seed, &starts);
            let suffix = &joined[cut..];
            assert_eq!(event_count(suffix, "interrupted", &key), interrupted);
            if interrupted == 1 {
                let marker = &suffix[event_index(suffix, "interrupted", &key)];
                assert!(marker.contains(r#""how":"reissued""#));
            }
            for reservation in [&key, &subkey] {
                assert_eq!(event_count(suffix, "admit", reservation), 1);
                assert_eq!(event_count(suffix, "complete", reservation), 1);
            }
            assert_entry_count(&joined, &key, 1);
            fixture.resume_again(&joined, seed + 1);
        }
    }
}

#[test]
fn part_way_tool_refusal_keeps_its_decision_on_both_sides_of_the_giveback() {
    let (fixture, starts) = Fixture::record(REFUSAL, "raised:Budget");
    assert!(starts.iter().any(|(kind, _)| *kind == Kind::Chat));
    assert!(starts.iter().all(|(kind, _)| *kind != Kind::Tool));
    let refusal = fixture
        .lines
        .iter()
        .position(|line| event(line, "refuse"))
        .expect("recorded dispatch refusal");
    let subkey = fixture.lines[refusal]
        .split_once(r#""key":""#)
        .and_then(|(_, tail)| tail.split_once('"'))
        .expect("refusal key")
        .0;
    let key = subkey
        .strip_suffix("~1")
        .expect("second reservation refused");
    assert!(keyed(&fixture.lines[refusal - 1], "admit", key));
    assert!(keyed(&fixture.lines[refusal + 1], "complete", key));
    assert!(fixture.lines[refusal + 1].contains(concat!(
        r#""actual":{"tokens":0,"cost":0,"wall":null,"steps":0,"#,
        r#""model_calls":0,"tool_calls":0}"#
    )));

    for cut in [refusal + 1, refusal + 2] {
        for seed in SEEDS {
            let joined = fixture.resume(&fixture.lines[..cut], seed, &[]);
            assert_eq!(event_count(&joined, "admit", key), 1);
            assert_eq!(event_count(&joined, "refuse", subkey), 1);
            assert_eq!(event_count(&joined, "complete", key), 1);
            assert_eq!(event_count(&joined, "interrupted", key), 0);
            assert_entry_count(&joined, key, 0);
            fixture.resume_again(&joined, seed + 1);
        }
    }
}
