//! Enum values on the tape (version 10): a host answer holding one is written by its enum's and
//! its variant's names and restored in the program; without the program it is refused, and an
//! answer a recording cannot write is an error, never an entry left out.

use std::sync::Arc;

use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

use super::codec::{decode, decode_in, encode, encode_in, holds_variant, unlabelled};
use super::{RecordOptions, Tape, TapeHost};
use crate::frame::{FrameCtx, FrameKind, FrameOrigin, Ledgers, Scope, Settings};
use crate::heap::Heap;
use crate::host::Host;
use crate::labels::Labels;
use crate::machine::EffectRequest;
use crate::scripted::ScriptedHost;
use crate::value::Value;
use crate::{Prepared, to_json_text};

fn prepared(source: &str) -> Arc<Prepared> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&package, rel.clone());
    registry.add_file(&package, rel, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap()
}

/// Values holding enum values: a unit variant, a labelled one, a payload variant whose field
/// is labelled, and both inside a list of records (as `context.pending` answers).
fn samples(p: &Prepared) -> Vec<Value> {
    let secret = Labels::source(3);
    let steering = p.enum_value("PendingKind", "steering", None).unwrap();
    let named = p
        .enum_value(
            "ModelRef",
            "Named",
            Some(Value::record(vec![("id", Value::text("qwen").with_labels(secret))]).unwrap()),
        )
        .unwrap();
    let routed = p
        .enum_value(
            "ModelRef",
            "Routed",
            Some(Value::record(vec![("tags", Value::list(vec![]).unwrap())]).unwrap()),
        )
        .unwrap();
    let item = Value::record(vec![
        ("kind", steering.clone()),
        ("text", Value::text("run the tests")),
    ])
    .unwrap();
    vec![
        steering.clone(),
        p.enum_value("PermissionMode", "auto", None)
            .unwrap()
            .with_labels(secret),
        named,
        routed,
        Value::list(vec![item.clone(), item]).unwrap(),
    ]
}

#[test]
fn an_enum_value_round_trips_through_the_codec_by_its_names() {
    let p = prepared("fn main() -> Int { 1 }\n");
    for v in samples(&p) {
        let j = encode_in(&v, true, Some(&p)).expect("encodes");
        assert!(holds_variant(&j));
        let text = j.text();
        assert!(text.contains(r#"["e","#), "{text}");
        let back = decode_in(&j, Some(&p)).expect("decodes");
        // The same value: the same encoding (labels included), rendering and labels.
        assert_eq!(encode_in(&back, true, Some(&p)).unwrap().text(), text);
        assert_eq!(to_json_text(&p, &back), to_json_text(&p, &v));
        assert_eq!(back.scan(), v.scan());
        // A digest's text (no labels) is the recorded text without its labels.
        assert_eq!(
            unlabelled(&j).text(),
            encode_in(&v, false, Some(&p)).unwrap().text()
        );
    }
    // Names, not indexes: the unit variant is written as its enum and its own name.
    let j = encode_in(&samples(&p)[0], false, Some(&p)).unwrap();
    assert_eq!(j.text(), r#"["e","PendingKind","steering"]"#);
}

#[test]
fn an_enum_value_is_refused_without_its_program_or_outside_it() {
    let p = prepared("fn main() -> Int { 1 }\n");
    let v = p.enum_value("PendingKind", "steering", None).unwrap();
    assert!(encode(&v, true).is_err(), "no program, no names");
    let j = encode_in(&v, true, Some(&p)).unwrap();
    assert!(decode(&j).is_err(), "no program, no enum to rebuild");
    // A name the program lacks, or a payload the variant does not declare, is refused.
    for bad in [
        r#"["e","NoSuchEnum","x"]"#,
        r#"["e","PendingKind","nope"]"#,
        r#"["e","PendingKind","steering",["r",{}]]"#,
        r#"["e","ModelRef","Named",["r",{"nope":["i",1]}]]"#,
        r#"["e","ModelRef","Named"]"#,
        r#"["e","PendingKind"]"#,
    ] {
        let j = super::json::parse(bad).unwrap();
        assert!(decode_in(&j, Some(&p)).is_err(), "{bad}");
    }
}

fn root() -> FrameCtx {
    let scope = Scope::session();
    let (ledgers, node) = Ledgers::new(scope.budget, scope.width.max(1));
    FrameCtx {
        origin: FrameOrigin::Session,
        path: Arc::from("turn"),
        parent: None,
        kind: FrameKind::Entry,
        harness: Arc::from("turn"),
        scope: Arc::new(scope),
        ledgers,
        node,
        settings: Arc::new(Settings::default()),
        main_system: None,
    }
}

/// A recording that cannot write an answer fails, never leaves the entry out: the same answer
/// is written once the tape has the program.
#[test]
fn an_answer_the_recording_cannot_write_is_an_error() {
    let p = prepared("fn main() -> Int { 1 }\n");
    let inner = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let tape = TapeHost::record(
        inner as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    );
    let frame = root();
    tape.turn_start([1; 32], &frame);
    let req = EffectRequest {
        builtin: Arc::from("context.pending"),
        args: vec![Some(Value::int(3))],
        site: ([0; 32], 1),
        loc: ratio_ir::Loc::default(),
        frame,
        branch: String::new(),
        occurrence: 0,
        in_defer: false,
        model: None,
        ratio_tools: Vec::new(),
    };
    let answer = Ok(samples(&p).pop().unwrap());
    let err = tape.answered(&req, &answer).unwrap_err();
    assert!(err.contains("cannot be recorded"), "{err}");
    assert!(!tape.tape().contains(r#""e":"#), "no entry was written");
    tape.program(&p);
    tape.answered(&req, &answer).expect("written");
    let text = tape.tape();
    assert!(text.contains(r#"["e","PendingKind","steering"]"#), "{text}");
}

#[test]
fn session_turn_images_and_paths_are_never_recorded() {
    let inner = Arc::new(ScriptedHost::new("turn", Scope::session()));
    let tape = TapeHost::record(
        inner as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    );
    let frame = root();
    tape.turn_start([1; 32], &frame);
    let mut req = EffectRequest {
        builtin: Arc::from("session.turn"),
        args: Vec::new(),
        site: ([0; 32], 1),
        loc: ratio_ir::Loc::default(),
        frame,
        branch: String::new(),
        occurrence: 0,
        in_defer: false,
        model: None,
        ratio_tools: Vec::new(),
    };
    let image = Value::image(
        &Heap::unmetered(),
        "image/png",
        1,
        1,
        b"\x89PNG\r\n\x1a\nimage-payload".to_vec(),
    )
    .unwrap();
    let attachment = Value::record(vec![
        ("image", image),
        ("path", Value::text("/fixtures/private-image.png")),
    ])
    .unwrap();
    let answer = Ok(Value::record(vec![
        ("attachments", Value::list(vec![attachment]).unwrap()),
        ("message", Value::text("look at the attachment")),
    ])
    .unwrap());

    let scope = Arc::make_mut(&mut req.frame.scope);
    scope.sees = scope.sees.with(crate::frame::SeesItem::Attachments);
    let err = tape.answered(&req, &answer).unwrap_err();
    assert!(err.contains("image values must be supplied again"), "{err}");
    assert!(!tape.tape().contains(r#""e":"#));

    let scope = Arc::make_mut(&mut req.frame.scope);
    scope.sees = scope.sees.without(crate::frame::SeesItem::Attachments);
    tape.answered(&req, &answer).expect("scrubbed answer");
    let text = tape.tape();
    assert!(text.contains(r#""attachments":["l",[]]"#), "{text}");
    assert!(text.contains("look at the attachment"));
    assert!(!text.contains("private-image.png"));
    assert!(!text.contains("image-payload"));
}
