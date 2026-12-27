use std::sync::Mutex;

use ratio_eval::tape::{TapeError, TapeSink};

use super::*;

#[derive(Default)]
struct Journal {
    lines: Mutex<Vec<String>>,
    fail_at: Option<usize>,
}

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        assert!(!line.contains('\n'));
        let mut lines = self.lines.lock().unwrap();
        let index = lines.len();
        lines.push(line.to_owned());
        if self.fail_at == Some(index) {
            return Err(TapeError("journal write failed".to_owned()));
        }
        Ok(())
    }
}

fn run(
    host: &Arc<ScriptedHost>,
    program: &Arc<Prepared>,
    sink: Arc<Journal>,
    options: RecordOptions,
) -> (Finished, Arc<TapeHost>) {
    let tape = Arc::new(TapeHost::record_to(host.clone(), options, sink));
    assert!(!tape.resumable(), "the header has not been sent yet");
    let finished = evaluate(program, host, tape.clone(), tape.clone(), Vec::new());
    (finished, tape)
}

#[test]
fn streams_header_then_blob_before_entry_and_ends_with_reply_digest() {
    let program = support::prepared(TOOL_ONLY);
    let host = host();
    host.tool(
        "read_file",
        ToolClass::abort(false),
        Behaviour::Reply(Value::text(&"x".repeat(2_048))),
    );
    let sink = Arc::new(Journal::default());
    let options = RecordOptions::new([7; 32]).unwrap();
    let (finished, tape) = run(&host, &program, sink.clone(), options);
    assert_eq!(shown(&program, &finished), "\"done\"");
    assert!(tape.resumable());
    let lines = sink.lines.lock().unwrap();
    assert!(lines[0].starts_with("{\"tape\":10,"));
    assert!(lines.last().unwrap().starts_with("{\"end\":"));
    let admit = lines
        .iter()
        .position(|line| line.contains("\"ev\":\"admit\""))
        .unwrap();
    let blob = lines
        .iter()
        .position(|line| line.starts_with("{\"blob\":"))
        .unwrap();
    let entry = lines
        .iter()
        .position(|line| line.starts_with("{\"e\":"))
        .unwrap();
    assert!(admit < blob && blob < entry);
    let mut stream = lines.clone();
    let whole_tape = tape.tape();
    let mut whole: Vec<_> = whole_tape.lines().map(str::to_owned).collect();
    stream.sort_unstable();
    whole.sort_unstable();
    assert_eq!(stream, whole);
}

#[test]
fn sink_failure_stops_streaming_and_preserves_in_memory_recording() {
    let program = support::prepared(TOOL_ONLY);
    let options = RecordOptions::new([7; 32]).unwrap();
    for index in [0, 1] {
        let sink = Arc::new(Journal {
            fail_at: Some(index),
            ..Journal::default()
        });
        let (finished, tape) = run(&host(), &program, sink.clone(), options);
        assert_eq!(shown(&program, &finished), "\"done\"");
        assert!(!tape.resumable());
        assert_eq!(sink.lines.lock().unwrap().len(), index + 1);
        assert!(tape.tape().lines().last().unwrap().starts_with("{\"end\":"));
    }
}

#[test]
fn headless_or_truncated_recording_cannot_resume() {
    let program = support::prepared(TOOL_ONLY);
    let options = RecordOptions::new([7; 32]).unwrap();
    let (_, headless) = run(
        &host(),
        &program,
        Arc::new(Journal::default()),
        options.headless(true),
    );
    assert!(!headless.resumable());

    let sink = Arc::new(Journal::default());
    let (finished, limited) = run(&host(), &program, sink.clone(), options.limit(0));
    assert_eq!(shown(&program, &finished), "\"done\"");
    assert!(limited.truncated());
    assert!(!limited.resumable());
    assert_eq!(sink.lines.lock().unwrap().len(), 1);
}
