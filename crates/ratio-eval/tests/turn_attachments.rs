//! Opaque image attachments at the authored turn and model dispatch boundaries.

#[path = "image_prompt/pixels.rs"]
mod pixels;
mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, FrameOrigin, Location, Scope, SeesItem};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::{ImageCallPart, ScriptedHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const VISIBILITY: &str = r#"
@turn
pub harness inspect(turn: Turn) -> Reply with {
  title: if list.is_empty(turn.attachments) { "hidden in configuration" } else { "visible in configuration" }
} {
  let current = session.turn()
  let title = meta.frame().title
  let entry_count = list.len(turn.attachments)
  let session_count = list.len(current.attachments)
  { text: "${title}|${turn.message}|${entry_count}|${current.message}|${session_count}", status: done }
}
"#;

const LABEL: &str = r#"
type Region = { label: Str, x: Int, y: Int, width: Int, height: Int }

@turn
pub harness inspect(turn: Turn) -> Reply {
  let attachment = turn.attachments[0]
  if let screenshot = attachment.image {
    let result = model.generate_as::<Region>(prompt {
      instruct "Inspect the attached region."
      image screenshot as attachment.name
      task "Return one visible feature."
    }, opts: { model: "m", repairs: 1 })
    { text: result.label, status: done }
  } else {
    { text: "No image", status: done }
  }
}
"#;

const MALFORMED: &str = r#"{"label":"white pixel","x":0,"y":0,"width":"1","height":1}"#;
const REGION: &str = r#"{"label":"white pixel","x":0,"y":0,"width":1,"height":1}"#;

fn turn(message: &str, image: Value) -> Value {
    let n = image.as_image().expect("fixture image").bytes().len();
    let attachment = Value::record(vec![
        ("name", Value::text("Screen capture")),
        ("kind", Value::text("image")),
        ("image", image),
        ("bytes", Value::int(i64::try_from(n).expect("image size"))),
    ])
    .expect("attachment record");
    Value::record(vec![
        ("message", Value::text(message)),
        ("payloads", Value::list(Vec::new()).expect("empty payloads")),
        (
            "attachments",
            Value::list(vec![attachment]).expect("attachments"),
        ),
        ("index", Value::int(0)),
        ("resumed", Value::bool(false)),
    ])
    .expect("turn record")
}

fn scripted(scope: Scope, location: Location) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", scope));
    host.card(ModelCard {
        name: Arc::from("m"),
        location,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: location == Location::Local,
            ..Card::default()
        },
    });
    host
}

fn run(prepared: &Arc<Prepared>, host: &Arc<ScriptedHost>, turn: Value) -> Finished {
    let FrameOrigin::Harness {
        package,
        entry_hash,
        key,
    } = prepared.loaded().harnesses[0].clone()
    else {
        panic!("expected the inspect harness");
    };
    host.load(prepared).start_entry(FrameOrigin::Entry {
        package,
        entry_hash,
        key,
    });
    let entry = prepared.find("main.ratio", "inspect").expect("turn entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(prepared),
        entry,
        vec![turn],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(host) as Arc<dyn Host>,
    )
    .expect("evaluation starts");
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn reply_text(prepared: &Prepared, finished: &Finished) -> String {
    match &finished.outcome {
        Outcome::Returned(value) => value
            .field("text")
            .expect("reply text")
            .as_text()
            .expect("text")
            .to_owned(),
        Outcome::Raised(error) => panic!(
            "expected a reply, raised {} ({:?})",
            error.kind(prepared),
            error.message(),
        ),
    }
}

#[test]
fn turn_attachments_require_visibility_and_stay_hidden_during_configuration() {
    let prepared = support::prepared(VISIBILITY);
    let [image, _] = pixels::images();
    let full = Scope::session();
    let restricted = Scope {
        sees: full.sees.without(SeesItem::Attachments),
        ..full.clone()
    };
    for (scope, count) in [(full, 1), (restricted, 0)] {
        let host = scripted(scope, Location::Local);
        host.op("session.turn", Ok(turn("ambient message", image.clone())));
        let finished = run(&prepared, &host, turn("entry message", image.clone()));
        assert_eq!(
            reply_text(&prepared, &finished),
            format!("hidden in configuration|entry message|{count}|ambient message|{count}"),
        );
    }
}

#[test]
fn typed_repair_keeps_the_caption_and_image_in_order() {
    let prepared = support::prepared(LABEL);
    let host = scripted(Scope::session(), Location::Local);
    host.enable_images();
    host.reply(MALFORMED, Labels::NONE)
        .reply(REGION, Labels::NONE);
    let [_, image] = pixels::images();
    let sha256 = image.as_image().expect("fixture image").sha256().to_owned();
    let finished = run(&prepared, &host, turn("Inspect the screenshot", image));

    assert_eq!(reply_text(&prepared, &finished), "white pixel");
    let calls = host.image_model_calls();
    assert_eq!(calls.len(), 2);
    assert!(host.model_calls().is_empty());
    for call in &calls {
        assert!(
            call.parts.windows(4).any(|parts| matches!(
                parts,
                [
                    ImageCallPart::Text(before),
                    ImageCallPart::Text(caption),
                    ImageCallPart::Image { sha256: id, .. },
                    ImageCallPart::Text(after),
                ] if before == "Inspect the attached region."
                    && caption.contains("<data label=\"Screen capture\">")
                    && id == &sha256
                    && after == "Return one visible feature."
            )),
            "attachment and caption order changed: {:?}",
            call.parts,
        );
        assert_eq!(
            call.parts
                .iter()
                .filter(|part| matches!(part, ImageCallPart::Image { .. }))
                .count(),
            1,
        );
    }
}

#[test]
fn a_visible_attachment_still_requires_host_image_opt_in() {
    let prepared = support::prepared(LABEL);
    let host = scripted(Scope::session(), Location::Local);
    host.reply(REGION, Labels::NONE);
    let [image, _] = pixels::images();
    let finished = run(&prepared, &host, turn("Inspect the screenshot", image));

    let Outcome::Raised(error) = finished.outcome else {
        panic!("expected an unsupported image request");
    };
    assert_eq!(error.kind(&prepared), "Unsupported");
    assert_eq!(host.count_calls(), 0);
    assert!(host.model_calls().is_empty());
    assert!(host.image_model_calls().is_empty());
}

#[test]
fn an_image_capable_host_cannot_send_a_secret_attachment_to_a_cloud_model() {
    let prepared = support::prepared(LABEL);
    let host = scripted(Scope::session(), Location::Cloud);
    host.enable_images().reply(REGION, Labels::NONE);
    let [image, _] = pixels::images();
    let finished = run(
        &prepared,
        &host,
        turn(
            "Inspect the screenshot",
            image.with_labels(Labels::source(0)),
        ),
    );

    let Outcome::Raised(error) = finished.outcome else {
        panic!("expected the secrecy guard to refuse the image");
    };
    assert_eq!(error.kind(&prepared), "Denied");
    assert_eq!(error.denied_by(&prepared).as_deref(), Some("secrecy"));
    assert_eq!(host.count_calls(), 0);
    assert!(host.model_calls().is_empty());
    assert!(host.image_model_calls().is_empty());
}
