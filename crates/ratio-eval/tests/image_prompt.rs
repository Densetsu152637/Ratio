//! Image prompts through the Ratio checker, evaluator, scripted host and tape.

mod support;

#[path = "image_prompt/pixels.rs"]
mod pixels;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::prompt::{Role, render_prompt};
use ratio_eval::scripted::{ImageCallPart, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const PROGRAM: &str = include_str!("image_prompt/compare.ratio");
const OBSERVATION: &str =
    r#"{"features":[{"label":"white pixel","region":{"x":0,"y":0,"width":1,"height":1}}]}"#;
const MALFORMED: &str =
    r#"{"features":[{"label":"white pixel","region":{"x":0,"y":0,"width":"1","height":1}}]}"#;
const CUES: [&str; 3] = [
    "Inspect the left image.",
    "Now inspect the right image.",
    "Return the visible region labels.",
];

fn scripted(reply: &str) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.card(ModelCard {
        name: Arc::from("m"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    });
    host.reply(reply, Labels::NONE);
    host
}

fn run(
    prepared: &Arc<Prepared>,
    args: [Value; 2],
    scripted: &ScriptedHost,
    host: Arc<dyn Host>,
    tape: Option<Arc<TapeHost>>,
) -> Finished {
    scripted.load(prepared);
    let entry = prepared.find("main.ratio", "main").expect("entry point");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(prepared),
        entry,
        Vec::from(args),
        Limits::default(),
        CancelToken::new(),
        &scripted.session(),
        host,
    )
    .expect("evaluation starts");
    let eval = match tape {
        Some(tape) => eval.with_tape(tape as Arc<dyn Tape>),
        None => eval,
    };
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn live(prepared: &Arc<Prepared>, args: [Value; 2], host: &Arc<ScriptedHost>) -> Finished {
    run(
        prepared,
        args,
        host,
        Arc::clone(host) as Arc<dyn Host>,
        None,
    )
}

fn returned(prepared: &Prepared, finished: &Finished) -> String {
    match &finished.outcome {
        Outcome::Returned(value) => ratio_eval::to_json_text(prepared, value),
        Outcome::Raised(error) => panic!(
            "expected an observation, raised {} ({:?})",
            error.kind(prepared),
            error.message(),
        ),
    }
}

fn raised(prepared: &Prepared, finished: &Finished) -> String {
    match &finished.outcome {
        Outcome::Returned(value) => panic!(
            "expected a refusal, returned {}",
            ratio_eval::to_json_text(prepared, value),
        ),
        Outcome::Raised(error) => error.kind(prepared),
    }
}

fn assert_no_pixels(evidence: &str) {
    // PNG signature in common byte encodings and the inline image transport prefix.
    for marker in [
        "data:image/",
        "iVBORw0KGgo",
        "89504e470d0a1a0a",
        "137,80,78,71,13,10,26,10",
        "137, 80, 78, 71, 13, 10, 26, 10",
    ] {
        assert!(
            !evidence.contains(marker),
            "image payload marker in evidence: {marker}",
        );
    }
}

#[test]
fn generate_as_preserves_prompt_order_and_returns_a_typed_region() {
    let prepared = support::prepared(PROGRAM);
    let host = scripted(OBSERVATION);
    host.enable_images();
    let args = pixels::images();
    let ids = args
        .each_ref()
        .map(|value| value.as_image().expect("fixture image").sha256().to_owned());
    assert_ne!(ids[0], ids[1]);

    let finished = live(&prepared, args, &host);
    assert_eq!(
        support::normal(&returned(&prepared, &finished)),
        support::normal(OBSERVATION),
    );

    let calls = host.image_model_calls();
    assert_eq!(calls.len(), 1);
    let ordered: Vec<_> = calls[0]
        .parts
        .iter()
        .filter_map(|part| match part {
            ImageCallPart::Text(text) => CUES.contains(&text.as_str()).then_some(text.as_str()),
            ImageCallPart::Image {
                mime,
                width,
                height,
                sha256,
            } => {
                assert_eq!(mime, pixels::MIME);
                assert_eq!((*width, *height), (1, 1));
                Some(sha256.as_str())
            }
            ImageCallPart::Redacted => panic!("an unlabelled prompt part was redacted"),
        })
        .collect();
    assert_eq!(ordered, [CUES[0], &ids[0], CUES[1], &ids[1], CUES[2]]);
    assert!(host.model_calls().is_empty());
    assert_no_pixels(&format!("{calls:?}"));
    assert_no_pixels(&format!("{:?}", host.events()));
}

#[test]
fn fitting_truncates_text_without_changing_image_identity_order_or_labels() {
    let prepared = support::prepared(
        r#"
fn main(left: Image, right: Image) -> Prompt {
  let p = prompt {
    instruct "Inspect the left image."
    image left
    task "Now inspect the right image."
    image right
    data text.repeat("a line of notes\n", 128) as "notes"
    instruct "Return the visible region labels."
  }
  model.fit(p, 240, model: "m", truncate: true).fitted
}
"#,
    );
    let host = scripted(OBSERVATION);
    host.enable_images();
    let [left, right] = pixels::images();
    let ids =
        [&left, &right].map(|value| value.as_image().expect("fixture image").sha256().to_owned());

    let finished = live(&prepared, [left.with_labels(support::SECRET), right], &host);
    let Outcome::Returned(fitted) = &finished.outcome else {
        panic!(
            "expected the fitted prompt, raised {}",
            raised(&prepared, &finished)
        );
    };
    let rendered = render_prompt(&prepared, fitted).expect("render the fitted prompt");
    assert!(!rendered.system.iter().any(|part| part.image.is_some()));
    let [message] = rendered.messages.as_slice() else {
        panic!("expected a single user message");
    };
    assert_eq!(message.role, Role::User);
    let [before, left, between, right, notes, after] = message.parts.as_slice() else {
        panic!("expected two images interleaved with four text parts");
    };
    assert_eq!(
        [
            before.text.as_str(),
            between.text.as_str(),
            after.text.as_str()
        ],
        CUES
    );
    assert!(notes.text.contains("characters omitted by model.fit]"));
    for (part, id) in [(left, &ids[0]), (right, &ids[1])] {
        let image = part.image.as_ref().expect("fitted image");
        assert_eq!(image.sha256(), id);
        assert!(!part.trusted);
        assert!(part.labels.contains(support::SECRET));
    }
}

#[test]
fn generate_as_rejects_a_region_with_the_wrong_field_type() {
    let prepared = support::prepared(PROGRAM);
    let host = scripted(MALFORMED);
    host.enable_images();
    let finished = live(&prepared, pixels::images(), &host);

    assert_eq!(raised(&prepared, &finished), "SchemaMismatch");
    assert_eq!(host.image_model_calls().len(), 1);
}

#[test]
fn a_host_without_image_capability_refuses_without_a_text_fallback() {
    let prepared = support::prepared(PROGRAM);
    let host = scripted(OBSERVATION);
    let finished = live(&prepared, pixels::images(), &host);

    assert_eq!(raised(&prepared, &finished), "Unsupported");
    assert!(host.model_calls().is_empty());
    assert!(host.image_model_calls().is_empty());
}

#[test]
fn tape_replays_the_same_images_and_rejects_swapped_pixels() {
    let prepared = support::prepared(PROGRAM);
    let host = scripted(OBSERVATION);
    host.enable_images();
    let record = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("recording key"),
    ));
    let finished = run(
        &prepared,
        pixels::images(),
        &host,
        Arc::clone(&record) as Arc<dyn Host>,
        Some(Arc::clone(&record)),
    );
    let expected = returned(&prepared, &finished);
    let tape = record.tape();
    assert_no_pixels(&tape);

    let fresh = scripted(OBSERVATION);
    fresh.enable_images();
    let replay = || {
        Arc::new(
            TapeHost::replay(
                Arc::clone(&fresh) as Arc<dyn Host>,
                &tape,
                ReplayOptions::default(),
            )
            .expect("valid tape"),
        )
    };
    let same = replay();
    let finished = run(
        &prepared,
        pixels::images(),
        &fresh,
        Arc::clone(&same) as Arc<dyn Host>,
        Some(Arc::clone(&same)),
    );
    assert_eq!(returned(&prepared, &finished), expected);
    assert!(same.divergence().is_none());

    let swapped = replay();
    let [left, right] = pixels::images();
    let finished = run(
        &prepared,
        [right, left],
        &fresh,
        Arc::clone(&swapped) as Arc<dyn Host>,
        Some(Arc::clone(&swapped)),
    );
    assert_eq!(raised(&prepared, &finished), "Replay");
    let divergence = swapped.divergence().expect("the request digest changed");
    assert!(
        divergence.contains("differs from the tape's"),
        "{divergence}",
    );
    assert_no_pixels(&divergence);
    assert!(fresh.model_calls().is_empty());
    assert!(fresh.image_model_calls().is_empty());
}
