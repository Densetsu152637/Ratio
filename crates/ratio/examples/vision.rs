//! Run a typed Ratio image-labeling turn with an explicitly scripted local host.
//!
//! The example uses a real PNG path and dimensions supplied by the caller, but makes no
//! network requests. Its two injected transports are scripted: one for the labels endpoint
//! helper, and one `ScriptedHost` for the Ratio `model.generate_as` call.

use std::error::Error;
use std::io;
use std::sync::Arc;

use ratio::frame::{Card, FrameOrigin, Location, Scope, Sees, SeesItem};
use ratio::host::ModelCard;
use ratio::interp::Heap;
use ratio::prompt::{Message, Part, Rendered, Role};
use ratio::{CancelToken, Limits, Outcome, ScriptedHost, Value};

const PROGRAM: &str = r#"
type PixelBox = { x: Int, y: Int, width: Int, height: Int }
type Feature = { label: Str, region: PixelBox }
type Labels = { features: [Feature] }

fn label(photo: Image) -> Untrusted<Labels> {
  model.generate_as::<Labels>(prompt {
    instruct "Describe only visible objects and regions."
    image photo as "user attachment"
    format Labels
  }, opts: { model: "local-vision", repairs: 0 })
}

@turn
pub harness inspect(turn: Turn) -> Reply
  with { location: local, sees: { turn: true, attachments: true } }
{
  let photo = turn.attachments |> list.get(0) |> maybe.and_then(|attachment| attachment.image)
  let labels = photo.map(label)
  let text = labels.map(|value| json.stringify(value)) ?? "Attach a PNG image to label."
  { text, status: ReplyStatus.done }
}
"#;

const MODEL_LABELS: &str =
    r#"{"features":[{"label":"red square","region":{"x":0,"y":0,"width":1,"height":1}}]}"#;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .ok_or_else(|| io::Error::other("usage: vision <image.png> <width> <height"))?;
    let width = parse_dimension(args.next(), "width")?;
    let height = parse_dimension(args.next(), "height")?;
    if !path.to_ascii_lowercase().ends_with(".png") {
        return Err(io::Error::other("this example expects a PNG file").into());
    }

    let encoded = std::fs::read(&path)?;
    let byte_count = i64::try_from(encoded.len())?;
    let image_value = Value::image(&Heap::unmetered(), "image/png", width, height, encoded)
        .map_err(|fault| io::Error::other(format!("invalid image value: {fault:?}")))?;
    let image = image_value
        .as_image()
        .ok_or_else(|| io::Error::other("image constructor returned a non-image value"))?;
    preview_chat_protocol(image)?;

    // The helper formats the real JSON body. This scripted transport receives the POST route
    // and request body, then returns a bounded observation matching this image's identity.
    let image_id = format!("sha256:{}", image.sha256());
    let observation_body = format!(
        r#"{{"image_id":"{image_id}","width":{width},"height":{height},"source":"scripted-demo","features":[]}}"#
    );
    let observation = ratio::block_on(ratio::vision::label_image(
        image,
        |route, body| async move {
            if route != ratio::vision::IMAGE_LABELS_PATH
                || !body.starts_with(r#"{"image_url":"data:image/png;base64,"#)
            {
                return Err(io::Error::other("unexpected labels request"));
            }
            println!("Scripted POST {route}: PNG data URL supplied; body omitted.");
            Ok::<_, io::Error>(observation_body.into_bytes())
        },
    ))?;
    println!(
        "Scripted labels endpoint returned {} feature(s).",
        observation.features.len()
    );

    let turn = turn_value(image_value, byte_count)?;
    let (prepared, entry) = prepare()?;

    let mut scope = Scope::session();
    scope.sees = Sees::NONE.with(SeesItem::Turn).with(SeesItem::Attachments);
    let host = Arc::new(ScriptedHost::new("turn", scope));
    host.card(ModelCard {
        name: Arc::from("local-vision"),
        location: Location::Local,
        card: Card {
            local: true,
            max_output: Some(512),
            window: Some(8192),
            ..Card::default()
        },
    });
    host.enable_images()
        .reply(MODEL_LABELS, ratio::Labels::NONE);
    let FrameOrigin::Harness {
        package,
        entry_hash,
        key,
    } = prepared
        .loaded()
        .harnesses
        .into_iter()
        .find(|origin| matches!(origin, FrameOrigin::Harness { key, .. } if key.ends_with("::inspect")))
        .ok_or_else(|| io::Error::other("@turn harness was not loaded"))?
    else {
        return Err(io::Error::other("unexpected harness origin").into());
    };
    host.load(&prepared).start_entry(FrameOrigin::Entry {
        package,
        entry_hash,
        key,
    });

    let evaluation = ratio::evaluate_with(
        Arc::clone(&prepared),
        entry,
        vec![turn],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )?;
    match ratio::block_on(evaluation).outcome {
        Outcome::Returned(reply) => {
            println!(
                "Ratio reply: {}",
                ratio::interp::to_json_text(&prepared, &reply)
            );
        }
        Outcome::Raised(error) => {
            let message = error.message().unwrap_or_else(|| error.kind(&prepared));
            return Err(io::Error::other(message).into());
        }
    }
    let calls = host.image_model_calls();
    println!("Scripted image-aware model calls: {}.", calls.len());
    Ok(())
}

fn parse_dimension(value: Option<String>, name: &str) -> Result<u32, Box<dyn Error>> {
    let value = value.ok_or_else(|| io::Error::other(format!("missing {name}")))?;
    Ok(value.parse()?)
}

fn preview_chat_protocol(image: &ratio::Image) -> Result<(), Box<dyn Error>> {
    let rendered = Rendered {
        system: Vec::new(),
        messages: vec![Message {
            role: Role::User,
            parts: vec![
                Part {
                    section: "instruct",
                    text: "Describe the visible regions.".to_owned(),
                    image: None,
                    trusted: true,
                    labels: ratio::Labels::NONE,
                },
                Part {
                    section: "image",
                    text: String::new(),
                    image: Some(image.clone()),
                    trusted: false,
                    labels: ratio::Labels::NONE,
                },
            ],
        }],
    };
    let messages = ratio::vision::openai_chat_messages(&rendered)?;
    println!(
        "OpenAI-compatible messages prepared ({} bytes); image data omitted.",
        messages.len()
    );
    Ok(())
}

fn turn_value(image: Value, byte_count: i64) -> Result<Value, Box<dyn Error>> {
    let attachment = Value::record(vec![
        ("name", Value::text("image.png")),
        ("kind", Value::text("image/png")),
        ("image", image),
        ("bytes", Value::int(byte_count)),
    ])
    .map_err(|fault| io::Error::other(format!("could not build attachment: {fault:?}")))?;
    let turn = Value::record(vec![
        ("message", Value::text("Label this image.")),
        (
            "payloads",
            Value::list(Vec::new()).map_err(|fault| {
                io::Error::other(format!("could not build payload list: {fault:?}"))
            })?,
        ),
        (
            "attachments",
            Value::list(vec![attachment]).map_err(|fault| {
                io::Error::other(format!("could not build attachment list: {fault:?}"))
            })?,
        ),
        ("index", Value::int(0)),
        ("resumed", Value::bool(false)),
    ])
    .map_err(|fault| io::Error::other(format!("could not build turn value: {fault:?}")))?;
    Ok(turn)
}

fn prepare() -> Result<(Arc<ratio::Prepared>, ratio::interp::Entry), Box<dyn Error>> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("vision_demo")?,
    );
    let main = ratio::RelPath::parse("main.ratio")
        .map_err(|error| io::Error::other(format!("invalid Ratio entry path: {error}")))?;
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, PROGRAM.as_bytes().to_vec());
    let loaded = ratio::Loader::new(&registry, &ratio::StdRegistry::embedded())
        .load(&ratio::QualifiedName::parse("user:vision_demo")?);
    if !loaded.is_clean() {
        return Err(
            io::Error::other(format!("Ratio load diagnostics: {:?}", loaded.diagnostics)).into(),
        );
    }
    let checked = ratio::check(&loaded);
    if !checked.is_clean() {
        return Err(io::Error::other(format!(
            "Ratio check diagnostics: {:?}",
            checked.diagnostics
        ))
        .into());
    }
    let program = ratio::lower(&loaded, &checked)?;
    let prepared = ratio::prepare(&program)?;
    let entry = prepared
        .find("main.ratio", "inspect")
        .ok_or_else(|| io::Error::other("Ratio entry was not prepared"))?;
    Ok((prepared, entry))
}
