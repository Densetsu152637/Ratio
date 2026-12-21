use std::future::ready;

use ratio_eval::prompt::{Message, Part, Rendered, Role};
use ratio_eval::{Heap, Image, Labels, Value, block_on};

use super::{
    ImageLabelsError, MAX_IMAGE_LABELS_RESPONSE_BYTES, VisionError, label_image,
    openai_chat_messages, parse_image_labels,
};

// The mock endpoint tests encoded payload identity. Pixel decoding belongs to the endpoint.
fn png() -> Image {
    Value::image(
        &Heap::unmetered(),
        "image/png",
        2,
        2,
        b"\x89PNG\r\n\x1a\n".to_vec(),
    )
    .unwrap()
    .as_image()
    .unwrap()
    .clone()
}

fn jpeg() -> Image {
    Value::image(&Heap::unmetered(), "image/jpeg", 2, 2, vec![255, 216, 255])
        .unwrap()
        .as_image()
        .unwrap()
        .clone()
}

fn text(section: &'static str, content: &str) -> Part {
    Part {
        section,
        text: content.to_owned(),
        image: None,
        trusted: true,
        labels: Labels::NONE,
    }
}

fn attachment(image: Image) -> Part {
    Part {
        section: "image",
        text: String::new(),
        image: Some(image),
        trusted: false,
        labels: Labels::NONE,
    }
}

#[test]
fn chat_preserves_roles_and_order_with_inline_payloads() {
    let rendered = Rendered {
        system: vec![
            text("system", "Use \"evidence\"."),
            text("system", "Describe."),
        ],
        messages: vec![
            Message {
                role: Role::Assistant,
                parts: vec![text("context", "Ready.")],
            },
            Message {
                role: Role::User,
                parts: vec![
                    text("instruct", "Before"),
                    attachment(png()),
                    text("note", "Between"),
                    attachment(jpeg()),
                    text("instruct", "After"),
                ],
            },
        ],
    };
    assert_eq!(
        openai_chat_messages(&rendered).unwrap(),
        concat!(
            r#"[{"role":"system","content":"Use \"evidence\".\n\nDescribe."},"#,
            r#"{"role":"assistant","content":"Ready."},"#,
            r#"{"role":"user","content":[{"type":"text","text":"Before"},"#,
            r#"{"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgo="}},"#,
            r#"{"type":"text","text":"Between"},"#,
            r#"{"type":"image_url","image_url":{"url":"data:image/jpeg;base64,/9j/"}},"#,
            r#"{"type":"text","text":"After"}]}]"#,
        ),
    );
}

#[test]
fn chat_keeps_all_text_user_requests_in_legacy_string_shape() {
    let rendered = Rendered {
        system: vec![text("system", "Answer from the supplied context.")],
        messages: vec![
            Message {
                role: Role::Assistant,
                parts: vec![text("context", "Ready.")],
            },
            Message {
                role: Role::User,
                parts: vec![
                    text("instruct", "What changed?"),
                    text("context", "Compare the two descriptions."),
                ],
            },
        ],
    };

    assert_eq!(
        openai_chat_messages(&rendered).unwrap(),
        concat!(
            r#"[{"role":"system","content":"Answer from the supplied context."},"#,
            r#"{"role":"assistant","content":"Ready."},"#,
            r#"{"role":"user","content":"What changed?\n\nCompare the two descriptions."}]"#,
        ),
    );
}

#[test]
fn chat_refuses_images_outside_user_content_or_over_server_limit() {
    let part = attachment(png());
    let invalid_role = Rendered {
        system: Vec::new(),
        messages: vec![Message {
            role: Role::Tool,
            parts: vec![part.clone()],
        }],
    };
    assert_eq!(
        openai_chat_messages(&invalid_role),
        Err(VisionError::InvalidImagePart),
    );

    let too_many = Rendered {
        system: Vec::new(),
        messages: vec![Message {
            role: Role::User,
            parts: vec![part; 5],
        }],
    };
    assert_eq!(
        openai_chat_messages(&too_many),
        Err(VisionError::TooManyImages)
    );
}

const RED: &str = r#"{"label":"\ud83d\udd34 red","region":{"x":1,"y":0,"width":1,"height":2}}"#;
const DARK: &str = r#"{"label":"dark","region":{"x":0,"y":0,"width":1,"height":1}}"#;

fn observation_body(digest: &str, items: &str) -> String {
    format!(
        r#"{{"image_id":"sha256:{digest}","width":2,"height":2,"source":"components-v1","features":[{items}]}}"#
    )
}

#[test]
fn labeling_uses_caller_transport_and_returns_ordered_evidence() {
    let image = png();
    let reply = observation_body(image.sha256(), &format!("{RED},{DARK}"));
    let observed = block_on(label_image(&image, |path, body| {
        assert_eq!(path, "/v1/images/labels");
        assert_eq!(
            body,
            r#"{"image_url":"data:image/png;base64,iVBORw0KGgo="}"#
        );
        ready(Ok::<_, ()>(reply.into_bytes()))
    }))
    .unwrap();
    assert_eq!(observed.source, "components-v1");
    assert_eq!(observed.features[0].label, "🔴 red");
    assert_eq!(observed.features[0].region.x, 1);
    assert_eq!(observed.features[1].label, "dark");
}

#[test]
fn labeling_keeps_transport_data_out_of_error_formats() {
    let error = block_on(label_image(&png(), |_, _| {
        ready(Err("request data from transport"))
    }))
    .unwrap_err();
    assert!(matches!(error, ImageLabelsError::Transport(_)));
    assert_eq!(format!("{error:?}"), "Transport(..)");
    assert_eq!(error.to_string(), "image labels transport failed");
}

#[test]
fn labels_must_identify_the_image_and_its_coordinates() {
    let image = png();
    let reply = observation_body(jpeg().sha256(), "");
    assert_eq!(
        parse_image_labels(&image, reply.as_bytes()),
        Err(VisionError::ImageMismatch),
    );
    let reply = observation_body(image.sha256(), "").replace(r#""width":2"#, r#""width":1"#);
    assert_eq!(
        parse_image_labels(&image, reply.as_bytes()),
        Err(VisionError::ImageMismatch),
    );
    let reply = observation_body(image.sha256(), "");
    let observation = parse_image_labels(&image, reply.as_bytes()).unwrap();
    assert_eq!(observation.features, [] as [ratio_eval::vision::Feature; 0]);
}

#[test]
fn labels_reject_bad_fields_regions_and_repeated_features() {
    let image = png();
    let valid = observation_body(image.sha256(), DARK);
    let cases = [
        valid.replace(r#""x":0"#, r#""x":2"#),
        valid.replace(r#""x":0"#, r#""x":00"#),
        valid.replace(r#""x":0"#, r#""x":0.0"#),
        valid.replace(r#""x":0"#, r#""x":0,"x":1"#),
        valid.replace(r#""x":0"#, r#""x":0,"z":1"#),
        valid.replace("dark", r"dark\u202e"),
        observation_body(image.sha256(), &format!("{DARK},{DARK}")),
    ];
    for body in cases {
        assert_eq!(
            parse_image_labels(&image, body.as_bytes()),
            Err(VisionError::InvalidObservation),
        );
    }
}

#[test]
fn labels_reject_oversized_responses() {
    let body = vec![b' '; MAX_IMAGE_LABELS_RESPONSE_BYTES + 1];
    assert_eq!(
        parse_image_labels(&png(), &body),
        Err(VisionError::ResponseTooLarge),
    );
}
