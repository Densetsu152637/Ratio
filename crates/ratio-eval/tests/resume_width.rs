//! End-to-end S4 replay under the original width at an actual journal cut.

mod support;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::frame::Scope;
use ratio_eval::host::{EffectKey, Host, ToolClass, ToolInvocation, ToolOutcome};
use ratio_eval::scripted::{Behaviour, ScriptedHost, Seen};
use ratio_eval::tape::{
    RecordMode, RecordOptions, ReplayOptions, Resolution, Resolver, ResumeOptions, Tape, TapeError,
    TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const KEY: [u8; 32] = [19; 32];
const SEEDS: std::ops::RangeInclusive<u64> = 1..=33;
const SOURCES: &str = include_str!("resume_width/cases.ratio");

struct SafeReads;

impl Resolver for SafeReads {
    fn tool(
        &self,
        _: &ratio_eval::frame::FrameCtx,
        _: &EffectKey,
        call: &ToolInvocation,
    ) -> Resolution<ToolOutcome> {
        assert_eq!(&*call.tool, "read_file");
        Resolution::Reissue
    }
}

struct Continuation {
    host: Arc<ScriptedHost>,
    lines: Mutex<Vec<String>>,
}

impl TapeSink for Continuation {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        let mut accepted = self.lines.lock().expect("continuation journal");
        if accepted.is_empty() {
            assert!(event_is(line, "resume"), "first appended line: {line}");
            assert!(
                self.host.seen().is_empty(),
                "a read reached the host before the switch"
            );
        }
        accepted.push(line.to_owned());
        Ok(())
    }
}

struct Recording {
    text: String,
    reads: Vec<Seen>,
}

fn mock_host(width: u32) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new(
        "turn",
        Scope {
            width,
            ..Scope::session()
        },
    ));
    host.tool(
        "read_file",
        ToolClass::abort(true),
        Behaviour::Reply(Value::text("file contents")),
    );
    host
}

fn evaluate(
    prepared: &Arc<Prepared>,
    name: &str,
    inner: &ScriptedHost,
    tape: &Arc<TapeHost>,
) -> String {
    inner.load(prepared);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(prepared),
        prepared.find("main.ratio", name).expect("fixture entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &inner.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("fixture starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    match support::with_timeout(move || ratio_eval::block_on(eval)).outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(prepared, &value),
        Outcome::Raised(error) => panic!(
            "{name} raised {}: {:?}",
            error.kind(prepared),
            error.message()
        ),
    }
}

fn record(prepared: &Arc<Prepared>, name: &str, width: u32, expected: &str) -> Recording {
    let host = mock_host(width);
    // Make effects overlap without sleeping or changing the answer associated with a request.
    host.jitter(42);
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new(KEY).expect("recording key"),
    ));
    assert_eq!(evaluate(prepared, name, &host, &tape), expected);
    Recording {
        text: tape.tape(),
        reads: host.seen(),
    }
}

fn event_is(line: &str, kind: &str) -> bool {
    line.starts_with(r#"{"seq":"#) && line.contains(&format!(r#""ev":"{kind}""#))
}

fn entry_key(line: &str) -> Option<&str> {
    Some(line.strip_prefix(r#"{"e":""#)?.split_once('"')?.0)
}

/// Only the elapsed time of the switch can differ on a real monotonic clock.
fn stable_tape(tape: &str) -> Vec<&str> {
    tape.lines()
        .map(|line| {
            if event_is(line, "resume") {
                line.split_once(r#","us":"#).map_or(line, |(head, _)| head)
            } else {
                line
            }
        })
        .collect()
}

fn resume(
    prepared: &Arc<Prepared>,
    name: &str,
    width: u32,
    prefix: &str,
    seed: u64,
    expected: &str,
) -> Recording {
    let host = mock_host(width);
    let journal = Arc::new(Continuation {
        host: Arc::clone(&host),
        lines: Mutex::new(Vec::new()),
    });
    let tape = Arc::new(
        TapeHost::resume(
            Arc::clone(&host) as Arc<dyn Host>,
            prefix,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::from_millis(1),
                limit: None,
                permute: Some(seed),
            },
            Arc::clone(&journal) as Arc<dyn TapeSink>,
            Arc::new(SafeReads),
        )
        .expect("recorded cut verifies"),
    );
    assert!(!tape.live(), "the barrier is still closed");
    assert_eq!(
        evaluate(prepared, name, &host, &tape),
        expected,
        "seed {seed}"
    );
    assert!(tape.live(), "the scheduler crossed the barrier");
    let observed = journal.lines.lock().expect("continuation journal");
    assert_eq!(
        observed
            .iter()
            .filter(|line| event_is(line, "resume"))
            .count(),
        1
    );

    let reads = host.seen();
    let completed: BTreeSet<_> = prefix.lines().filter_map(entry_key).collect();
    for read in &reads {
        assert!(
            !completed.contains(read.key.as_str()),
            "read {} was already answered",
            read.key
        );
    }
    Recording {
        text: tape.tape(),
        reads,
    }
}

fn assert_replays(prepared: &Arc<Prepared>, name: &str, width: u32, joined: &str, expected: &str) {
    let host = mock_host(width);
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&host) as Arc<dyn Host>,
            joined,
            ReplayOptions {
                permute: Some(35),
                ..ReplayOptions::default()
            },
        )
        .expect("joined tape verifies as a complete turn"),
    );
    assert_eq!(evaluate(prepared, name, &host, &tape), expected);
    assert!(host.seen().is_empty(), "whole replay reached a live read");
}

#[test]
fn narrow_widths_do_not_starve_unread_prefix_branches() {
    let prepared = support::prepared(SOURCES);
    let expected = "[[0,1,2],[10,11,12],[20,21,22]]";
    for width in [1, 2] {
        let whole = record(&prepared, "fanout", width, expected);
        assert_eq!(whole.reads.len(), 9);
        let lines: Vec<_> = whole.text.lines().collect();
        let cut = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| entry_key(line).is_some())
            .nth(3)
            .expect("fourth read answer")
            .0
            + 1;
        let prefix = lines[..cut].join("\n");
        let completed: BTreeSet<_> = prefix.lines().filter_map(entry_key).collect();
        let pending: BTreeSet<_> = whole
            .reads
            .iter()
            .map(|read| read.key.as_str())
            .filter(|key| !completed.contains(key))
            .collect();
        assert!(pending.len() > width as usize);
        let mut reference = None;
        // Replay forces the seed odd, so use 17 distinct odd seeds.
        for seed in SEEDS.step_by(2) {
            let joined = resume(&prepared, "fanout", width, &prefix, seed, expected);
            let live: BTreeSet<_> = joined.reads.iter().map(|call| call.key.as_str()).collect();
            assert_eq!(live, pending, "width {width}, seed {seed}");
            assert_eq!(
                joined.reads.len(),
                pending.len(),
                "each remaining read starts once"
            );
            compare_recordings(&mut reference, joined.text, seed);
        }
        assert_replays(&prepared, "fanout", width, &reference.unwrap(), expected);
    }
}

fn compare_recordings(reference: &mut Option<String>, joined: String, seed: u64) {
    if let Some(previous) = reference {
        assert_eq!(
            stable_tape(previous),
            stable_tape(&joined),
            "permutation {seed}"
        );
    } else {
        *reference = Some(joined);
    }
}

fn path_of(read: &Seen) -> &str {
    read.args
        .iter()
        .find(|(name, _)| &**name == "path")
        .and_then(|(_, value)| value.as_text())
        .expect("scripted read path")
}

#[test]
fn the_recorded_construct_decision_survives_permuted_replay() {
    let prepared = support::prepared(SOURCES);
    for (entry, event, deciding_path, expected) in [
        ("race_case", "race_won", Some("winner-1"), r#""winner""#),
        ("fail_case", "par_failed", Some("failure"), "true"),
        ("fold_case", "fold", None, "1"),
    ] {
        for width in [1, 2] {
            let whole = record(&prepared, entry, width, expected);
            let lines: Vec<_> = whole.text.lines().collect();
            let decision = lines
                .iter()
                .position(|line| event_is(line, event))
                .expect("recorded decision");
            let mut cuts = BTreeSet::from([decision + 1]);
            if let Some(path) = deciding_path {
                let deciding_read = whole
                    .reads
                    .iter()
                    .find(|read| path_of(read) == path)
                    .expect("deciding read");
                let answer = lines
                    .iter()
                    .position(|line| entry_key(line) == Some(deciding_read.key.as_str()))
                    .expect("deciding read was answered");
                assert!(answer < decision, "answer precedes decision");
                cuts.extend([answer + 1, decision]);
            }
            for cut in cuts {
                let prefix = lines[..cut].join("\n");
                let mut reference = None;
                for seed in SEEDS.step_by(2) {
                    let joined = resume(&prepared, entry, width, &prefix, seed, expected);
                    let paths: Vec<_> = joined.reads.iter().map(path_of).collect();
                    assert_eq!(
                        paths,
                        ["after-decision"],
                        "{entry}, width {width}, cut {cut}, seed {seed}"
                    );
                    assert_eq!(
                        joined
                            .text
                            .lines()
                            .filter(|line| event_is(line, event))
                            .count(),
                        1
                    );
                    compare_recordings(&mut reference, joined.text, seed);
                }
                assert_replays(&prepared, entry, width, &reference.unwrap(), expected);
            }
        }
    }
}
