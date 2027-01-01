use ratio_ir::SectionKind;
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

use super::*;
use crate::commitments::refinement::{Atom, Untrusted};
use crate::heap::Heap;
use crate::prepare::Prepared;
use crate::value::Section;

fn job() -> Refinement {
    Refinement {
        prompt: Value::default(),
        fields: Vec::new(),
        stage: Stage::Done,
    }
}

#[test]
fn kept_reply_finishes_without_commit() {
    let answer = Answer::from([("mode".to_owned(), Locked::Kept(Atom::Integer(1)))]);
    let mut job = job();

    let next = job.finish(7, "begin", &answer, Value::int(1), Labels::NONE);

    let Next::Done(result) = next else {
        panic!("a kept reply must finish without a host write");
    };
    assert_eq!(result.as_int(), Some(1));
}

#[test]
fn supersession_waits_for_commit() {
    let answer = Answer::from([(
        "mode".to_owned(),
        Locked::Superseded {
            value: Untrusted(Atom::Integer(2)),
            basis: Untrusted(vec!["evidence".to_owned()]),
        },
    )]);
    let mut job = job();

    let labels = Labels::source(0);
    let next = job.finish(7, "begin", &answer, Value::int(2), labels);

    let Next::Host(step) = next else {
        panic!("a superseding reply must await a host write");
    };
    assert_eq!(&*step.builtin, COMMIT);
    assert_eq!(step.site, 7);
    assert_eq!(
        step.args[0].as_ref().and_then(Value::as_text),
        Some("begin")
    );
    assert_eq!(step.args[0].as_ref().unwrap().quick(), Labels::NONE);
    assert_eq!(step.args[1].as_ref().unwrap().quick(), labels);
    let Stage::Commit(result) = job.stage else {
        panic!("the assembled result must stay parked");
    };
    assert_eq!(result.as_int(), Some(2));
}

fn prepared() -> Arc<Prepared> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let path = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&package, path.clone());
    registry.add_file(&package, path, b"fn answer() -> Int { 1 }".to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio_check::check(&loaded);
    crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap()
}

#[test]
fn projection_schema_replaces_nested_format() {
    let p = prepared();
    let heap = Heap::unmetered();
    let format = Section::new(
        &heap,
        SectionKind::Instruct,
        Some((Arc::from("Int"), None)),
        [].into(),
    )
    .unwrap();
    let prose = Section::new(
        &heap,
        SectionKind::Instruct,
        None,
        [Value::text("Nested instructions")].into(),
    )
    .unwrap();
    let inner = Value::new_prompt(&heap, vec![format, prose], false).unwrap();
    let system = Section::new(&heap, SectionKind::System, None, [inner].into()).unwrap();
    let outer = Value::new_prompt(&heap, vec![system], false).unwrap();
    let mut ordinary = Renderer::new(&p);
    assert!(ordinary.prompt(&outer).is_err());

    let mut projected = Renderer::new(&p).without_formats();
    projected.prompt(&outer).unwrap();
    projected.format(r#"{"type":"object"}"#).unwrap();
    let (rendered, _) = projected.finish().unwrap();

    assert_eq!(rendered.system_text(), "Nested instructions");
    assert_eq!(rendered.messages[0].parts.len(), 1);
    assert_eq!(rendered.messages[0].parts[0].section, "format");
}
