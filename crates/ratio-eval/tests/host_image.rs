//! A host's image answer: built without a run heap, limited, stored on the tape and replayed.

mod support;

use std::sync::Arc;
use std::time::Duration;

use ratio_eval::frame::Scope;
use ratio_eval::host::{Host, ToolClass};
use ratio_eval::scripted::{Behaviour, ScriptedHost};
use ratio_eval::tape::{RecordMode, Resolver, ResumeOptions, TapeError, TapeSink};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const SRC: &str = "fn shot() -> Image { tools.browser_screenshot() }\n";

fn png(len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    bytes.resize(len, 7);
    bytes
}

fn run(p: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> Finished {
    let entry = p.find("main.ratio", "shot").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(eval)
}

fn image_of(f: &Finished, p: &Prepared) -> (String, u32, u32, Vec<u8>) {
    let v = match &f.outcome {
        Outcome::Returned(v) => v,
        Outcome::Raised(e) => panic!("raised {} {:?}", e.kind(p), e.message()),
    };
    let i = v.as_image().expect("an image");
    (
        i.mime().to_owned(),
        i.width(),
        i.height(),
        i.bytes().to_vec(),
    )
}

/// Records one screenshot of `len` bytes, then replays it on a host that offers none.
fn round_trip(len: usize) {
    let p = support::prepared(SRC);
    let image = Value::host_image("image/png", 3, 2, png(len)).expect("a small image");
    let live = Arc::new(ScriptedHost::new("turn", Scope::session()));
    live.tool(
        "browser_screenshot",
        ToolClass::abort(false),
        Behaviour::Reply(image),
    );
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let recorded = image_of(&run(&p, &live, &tape), &p);
    assert_eq!(recorded, ("image/png".to_owned(), 3, 2, png(len)));
    let text = tape.tape();

    let other = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&other) as Arc<dyn Host>,
            &text,
            ReplayOptions::default(),
        )
        .expect("the tape loads"),
    );
    assert_eq!(image_of(&run(&p, &other, &replay), &p), recorded);
}

#[test]
fn a_screenshot_answer_replays_from_the_tape() {
    round_trip(64);
}

#[test]
fn a_screenshot_large_enough_for_a_tape_blob_replays() {
    round_trip(300_000);
}

#[test]
fn a_host_image_has_the_limits_of_any_image() {
    let over = Value::host_image("image/png", 1, 1, png(4 * 1024 * 1024 + 1));
    assert!(over.is_err(), "over 4 MiB");
    assert!(Value::host_image("image/png", 4097, 1, png(16)).is_err());
    assert!(Value::host_image("image/png", 0, 1, png(16)).is_err());
    assert!(Value::host_image("image/jpeg", 1, 1, png(16)).is_err());
    assert!(Value::host_image("text/html", 1, 1, png(16)).is_err());
}

struct Sink;
impl TapeSink for Sink {
    fn append(&self, _: &str) -> Result<(), TapeError> {
        Ok(())
    }
}
struct Unused;
impl Resolver for Unused {}

/// The tape of one screenshot of 64 bytes, the answer carrying `labels`.
fn record(p: &Arc<Prepared>, labels: Labels, headless: bool) -> String {
    let image = Value::host_image("image/png", 3, 2, png(64))
        .expect("a small image")
        .with_labels(labels);
    let live = Arc::new(ScriptedHost::new("turn", Scope::session()));
    live.tool(
        "browser_screenshot",
        ToolClass::abort(false),
        Behaviour::Reply(image),
    );
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32])
            .expect("a key")
            .headless(headless),
    ));
    image_of(&run(p, &live, &tape), p);
    tape.tape()
}

fn raised(p: &Arc<Prepared>, text: &str) -> bool {
    let other = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let Ok(replay) = TapeHost::replay(
        Arc::clone(&other) as Arc<dyn Host>,
        text,
        ReplayOptions::default(),
    ) else {
        return true;
    };
    matches!(
        run(p, &other, &Arc::new(replay)).outcome,
        Outcome::Raised(_)
    )
}

#[test]
fn a_turn_holding_a_screenshot_resumes_from_its_prefix() {
    let p = support::prepared(SRC);
    let text = record(&p, Labels::default(), false);
    let prefix = text
        .lines()
        .take_while(|line| !line.starts_with("{\"end\":"))
        .collect::<Vec<_>>()
        .join("\n");
    let other = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let resumed = Arc::new(
        TapeHost::resume(
            Arc::clone(&other) as Arc<dyn Host>,
            &prefix,
            ResumeOptions {
                redaction_key: [7; 32],
                mode: RecordMode::Default,
                since_start: Duration::ZERO,
                limit: None,
                permute: None,
            },
            Arc::new(Sink),
            Arc::new(Unused),
        )
        .expect("the prefix loads"),
    );
    let got = image_of(&run(&p, &other, &resumed), &p);
    assert_eq!(got, ("image/png".to_owned(), 3, 2, png(64)));
}

#[test]
fn a_secret_screenshot_is_redacted_from_a_headless_tape() {
    let p = support::prepared(SRC);
    let plain = record(&p, Labels::default(), true);
    let secret = record(&p, Labels::source(0), true);
    // The base64 of the PNG signature.
    assert!(plain.contains("iVBORw0KGgo"), "{plain}");
    assert!(!secret.contains("iVBORw0KGgo"), "{secret}");
    assert!(secret.contains("\"r:"), "{secret}");
    assert!(raised(&p, &secret), "a redacted body cannot be replayed");
}

#[test]
fn a_tampered_screenshot_is_refused() {
    let p = support::prepared(SRC);
    let text = record(&p, Labels::default(), false);
    assert!(!raised(&p, &text));
    for (from, to) in [("image/png", "text/html"), ("iVBORw0KGgo", "AAAAAAAAAAA")] {
        assert!(text.contains(from), "{text}");
        assert!(raised(&p, &text.replace(from, to)), "{to}");
    }
}
