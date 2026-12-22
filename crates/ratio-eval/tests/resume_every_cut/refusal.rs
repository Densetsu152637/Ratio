use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::host::{EffectKey, Host};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, ResumeOptions, Tape, TapeHost, TapeSink,
};
use ratio_eval::{Labels, Prepared};

use super::audited_host::AuditedHost;
use super::{DefaultResolver, Journal, KEY, event_ids, host, run, support};

const WORKFLOW: &str = r#"
fn main() -> Int {
  with { budget: { tokens: 5000, cost: $10, model_calls: 6 } } {
    let c = model.cascade::<Str>(prompt { task "fix it" }, tiers: ["m", "m", "m"],
      min_confidence: 0.5, budget: { model_calls: 2, tokens: 2000 })
    c.tier
  }
}
"#;

const SEEDS: [u64; 3] = [1, 17, 7_919];

fn cascade_host() -> Arc<AuditedHost> {
    let scripted = host();
    scripted.reply("hello there", Labels::NONE);
    Arc::new(AuditedHost::new(scripted))
}

fn record(program: &Arc<Prepared>) -> (Vec<String>, Vec<EffectKey>) {
    let inner = cascade_host();
    let journal = Arc::new(Journal::default());
    let tape = Arc::new(TapeHost::record_to(
        Arc::clone(&inner) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("key"),
        Arc::clone(&journal) as Arc<dyn TapeSink>,
    ));
    assert_eq!(run(program, &inner.scripted, &tape), "1");
    let lines = journal.0.lock().expect("journal lock").clone();
    (lines, inner.starts())
}

fn resume(program: &Arc<Prepared>, prefix: &[String], seed: u64) -> (Vec<String>, Vec<EffectKey>) {
    let inner = cascade_host();
    let journal = Arc::new(Journal(Mutex::new(prefix.to_vec())));
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&inner) as Arc<dyn Host>,
            &prefix.join("\n"),
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: Some(seed),
            },
            Arc::clone(&journal) as Arc<dyn TapeSink>,
            Arc::new(DefaultResolver),
        )
        .expect("resume a real journal prefix"),
    );
    assert!(!tape.live());
    assert_eq!(run(program, &inner.scripted, &tape), "1");
    assert!(tape.live(), "seed {seed}");
    assert!(tape.divergence().is_none(), "seed {seed}");

    let lines = journal.0.lock().expect("journal lock").clone();
    assert_eq!(&lines[..prefix.len()], prefix, "seed {seed}");
    assert!(
        lines[prefix.len()].contains("\"ev\":\"resume\""),
        "seed {seed}"
    );
    (lines, inner.starts())
}

fn verify_complete(program: &Arc<Prepared>, lines: &[String], seed: u64) {
    let inner = cascade_host();
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            &lines.join("\n"),
            ReplayOptions {
                redaction_key: Some(KEY),
                permute: Some(seed),
                ..ReplayOptions::default()
            },
        )
        .expect("load the complete joined journal"),
    );
    assert!(
        tape.divergence().is_none(),
        "Complete verification for seed {seed}"
    );
    assert_eq!(run(program, &inner.scripted, &tape), "1");
    assert!(
        tape.divergence().is_none(),
        "permuted replay for seed {seed}"
    );
    assert_eq!(
        inner.starts().len(),
        0,
        "replay started a model for seed {seed}"
    );
}

fn after_event(lines: &[String], event: &str) -> usize {
    let field = format!("\"ev\":\"{event}\"");
    lines
        .iter()
        .position(|line| line.contains(&field))
        .map(|index| index + 1)
        .expect("recorded event for the cut")
}

fn assert_cascade_journal(lines: &[String], original: &[String]) {
    let ids = |event, field| event_ids(lines.iter().map(String::as_str), event, field);
    let original_ids = |event, field| event_ids(original.iter().map(String::as_str), event, field);
    for (event, field) in [("cap", "node"), ("admit", "key"), ("refuse", "key")] {
        assert_eq!(ids(event, field), original_ids(event, field), "{event}");
    }
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("\"ev\":\"interrupted\""))
    );
    assert_eq!(lines.last(), original.last(), "same terminal reply digest");
}

#[test]
fn resume_after_cascade_cap_and_again_after_the_new_refusal() {
    let program = support::prepared(WORKFLOW);
    let (original, original_starts) = record(&program);
    let cap = after_event(&original, "cap");
    let admit = after_event(&original, "admit");
    let refuse = after_event(&original, "refuse");
    assert!(cap < admit && admit < refuse);
    assert!(original[refuse - 1].contains("\"by\":\"cap\""));
    assert_eq!(original_starts.len(), 2);
    assert_ne!(original_starts[0], original_starts[1]);
    let ids = |event, field| event_ids(original.iter().map(String::as_str), event, field);
    assert_eq!(ids("cap", "node").len(), 1);
    assert_eq!(ids("refuse", "key").len(), 1);
    assert_eq!(ids("admit", "key").len(), original_starts.len());

    for seed in SEEDS {
        let (joined, starts) = resume(&program, &original[..cap], seed);
        assert_eq!(starts, original_starts, "first resume for seed {seed}");
        assert_cascade_journal(&joined, &original);
        verify_complete(&program, &joined, seed);

        // The first restart wrote the refusal. The second must consume it and keep
        // both completed model attempts in the prefix without reaching the host.
        let refuse = after_event(&joined, "refuse");
        assert!(refuse > cap + 1);
        let (twice_joined, starts) = resume(&program, &joined[..refuse], seed);
        assert_eq!(starts.len(), 0, "second resume for seed {seed}");
        assert_eq!(
            twice_joined
                .iter()
                .filter(|line| line.contains("\"ev\":\"resume\""))
                .count(),
            2,
            "seed {seed}"
        );
        assert_cascade_journal(&twice_joined, &original);
        verify_complete(&program, &twice_joined, seed);
    }
}
