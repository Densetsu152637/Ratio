//! Journal cuts between the reservations of an actual batched embedding.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{
    RecordMode, RecordOptions, Resolver, ResumeOptions, Tape, TapeError, TapeHost, TapeSink,
};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared};

const KEY: [u8; 32] = [7; 32];
const EMBED: &str = r#"
fn main() -> [Vector] {
  with { budget: { model_calls: 6 } } {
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

fn reservation_key(line: &str) -> &str {
    line.split_once("\"key\":\"")
        .and_then(|(_, tail)| tail.split_once('"'))
        .expect("effect key")
        .0
}

fn resume_from(inner: &Arc<ScriptedHost>, text: &str, journal: &Arc<Journal>) -> Arc<TapeHost> {
    Arc::new(
        TapeHost::resume(
            Arc::clone(inner) as Arc<dyn Host>,
            text,
            ResumeOptions {
                redaction_key: KEY,
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::clone(journal) as Arc<dyn TapeSink>,
            Arc::new(DefaultResolver),
        )
        .expect("valid tape"),
    )
}

fn run_resume(program: &Arc<Prepared>, prefix: &[String], original: &str) -> Vec<String> {
    let inner = host();
    let journal = Arc::new(Journal(Mutex::new(prefix.to_vec())));
    let resumed = resume_from(&inner, &prefix.join("\n"), &journal);
    assert_eq!(evaluate(program, &inner, &resumed), original);
    assert!(resumed.live());
    assert!(resumed.divergence().is_none());
    let joined = std::mem::take(&mut *journal.0.lock().expect("journal lock"));
    assert_eq!(&joined[..prefix.len()], prefix);
    joined
}

fn assert_epoch(
    appended: &[String],
    held: &[&str],
    batch_admits: [&str; 2],
    batch_completes: [&str; 2],
) -> [usize; 2] {
    let resumes = event_positions(appended, "resume");
    let interruptions = event_positions(appended, "interrupted");
    let admits = event_positions(appended, "admit");
    let completes = event_positions(appended, "complete");
    assert_eq!(resumes.len(), 1);
    assert_eq!(interruptions.len(), 1);
    assert_eq!(admits.len(), 2);
    assert_eq!(completes.len(), held.len() + 2);
    let interrupted = &appended[interruptions[0]];
    assert!(interrupted.contains("\"how\":\"reissued\""));
    assert_eq!(
        reservation_key(interrupted),
        reservation_key(batch_admits[0])
    );
    assert!(resumes[0] < interruptions[0] && interruptions[0] < completes[0]);
    assert!(completes[held.len() - 1] < admits[0] && admits[1] < completes[held.len()]);

    for (&index, &admit) in completes.iter().zip(held) {
        let settled = &appended[index];
        assert_eq!(reservation_key(settled), reservation_key(admit));
        assert_eq!(amounts(settled, "actual"), amounts(admit, "held"));
    }
    for (&index, admit) in admits.iter().zip(batch_admits) {
        let readmitted = &appended[index];
        assert_eq!(reservation_key(readmitted), reservation_key(admit));
        assert_eq!(amounts(readmitted, "held"), amounts(admit, "held"));
    }
    for (&index, complete) in completes[held.len()..].iter().zip(batch_completes) {
        let settled = &appended[index];
        assert_eq!(reservation_key(settled), reservation_key(complete));
        assert_eq!(amounts(settled, "actual"), amounts(complete, "actual"));
    }
    [admits[0], admits[1]]
}

fn assert_complete_replay(program: &Arc<Prepared>, lines: &[String], original: &str) {
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.starts_with("{\"e\":"))
            .count(),
        1
    );
    let inner = host();
    let journal = Arc::new(Journal::default());
    let replay = resume_from(&inner, &lines.join("\n"), &journal);
    assert!(replay.replaying());
    assert!(!replay.resumable());
    assert_eq!(evaluate(program, &inner, &replay), original);
    assert!(replay.divergence().is_none());
    assert!(!replay.live());
    let appended = journal.0.lock().expect("journal lock");
    assert_eq!(*appended, Vec::<String>::new());
}

#[test]
fn resumed_embedding_settles_only_holds_from_each_cut_and_readmits_both() {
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
    let batch_admits = [lines[admits[0]].as_str(), lines[admits[1]].as_str()];
    let batch_completes = [lines[completes[0]].as_str(), lines[completes[1]].as_str()];
    assert_ne!(
        reservation_key(batch_admits[0]),
        reservation_key(batch_admits[1])
    );

    for (held_index, &position) in admits.iter().enumerate() {
        let prefix = &lines[..=position];
        let joined = run_resume(&program, prefix, &original);
        let appended = &joined[prefix.len()..];
        let readmits = assert_epoch(
            appended,
            &batch_admits[..=held_index],
            batch_admits,
            batch_completes,
        );
        assert_complete_replay(&program, &joined, &original);

        // Start the retry with both old holds settled. Cutting after its first admit must
        // leave just that hold, even though the other batch appeared in the earlier epoch.
        if held_index == 1 {
            let retry_admits = readmits.map(|index| appended[index].as_str());
            for (retry_index, position) in readmits.into_iter().enumerate() {
                let recut = &joined[..=prefix.len() + position];
                let recovered = run_resume(&program, recut, &original);
                assert_epoch(
                    &recovered[recut.len()..],
                    &retry_admits[..=retry_index],
                    batch_admits,
                    batch_completes,
                );
                assert_complete_replay(&program, &recovered, &original);
            }
        }
    }
}
