//! A `Computed` (slice F): its value form, written as its record by `json.encode` and
//! `text.show`, and refused by the tape's encoding. Only an evaluator makes one, so these tests
//! make one the way an evaluator will.

use std::sync::Arc;

use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

use crate::heap::Heap;
use crate::value::Value;
use crate::{CancelToken, Limits, Outcome, Prepared};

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

/// A `Computed<Float>` of one half, from the expression `1 / 2` over the operand `a`.
fn half() -> Value {
    Value::computed(
        &Heap::unmetered(),
        Value::float(0.5),
        Value::text("expr"),
        Value::text("a / 2"),
        Value::text("local"),
        Value::new_list(
            crate::plist::List::from_vec(&Heap::unmetered(), vec![Value::text("a")]).unwrap(),
        ),
        None,
    )
    .unwrap()
}

fn run(p: &Arc<Prepared>, name: &str, args: Vec<Value>) -> String {
    let entry = p.find("main.ratio", name).expect("a harness");
    let eval = crate::evaluate(
        Arc::clone(p),
        entry,
        args,
        Limits::default(),
        CancelToken::new(),
    )
    .unwrap();
    match crate::block_on(eval).outcome {
        Outcome::Returned(v) => crate::to_json_text(p, &v),
        Outcome::Raised(e) => format!("raised {} {:?}", e.kind(p), e.message()),
    }
}

#[test]
fn its_fields_read_and_json_encode_writes_its_record() {
    let p = prepared(
        r"
pub harness read(c: Computed<Float>) -> Float { c.value + 1.0 }
pub harness encoded(c: Computed<Float>) -> Json { json.encode(c) }
pub harness shown(c: Computed<Float>) -> Untrusted<Str> { text.show(c) }
",
    );
    assert_eq!(run(&p, "read", vec![half()]), "1.5");
    let record = r#"{"by":"local","kind":"expr","object":"a / 2","used":["a"],"value":0.5}"#;
    assert_eq!(run(&p, "encoded", vec![half()]), record);
    // `text.show` writes the record as text: a JSON string holding the record's JSON.
    let shown = run(&p, "shown", vec![half()]);
    let backslash = char::from(92u8);
    assert_eq!(
        shown.replace(backslash, ""),
        format!("{}{record}{}", '"', '"')
    );
}

#[test]
fn it_digests_by_its_fields_but_is_never_restored() {
    use crate::tape::codec::{decode, encode, request_text};
    let other = Value::computed(
        &Heap::unmetered(),
        Value::float(0.75),
        Value::text("expr"),
        Value::text("a / 2"),
        Value::text("local"),
        Value::new_list(
            crate::plist::List::from_vec(&Heap::unmetered(), vec![Value::text("a")]).unwrap(),
        ),
        None,
    )
    .unwrap();
    // Two different values give different request digests (a request holding one is not a
    // constant), the same value the same.
    let args = |v: &Value| vec![(std::sync::Arc::<str>::from("data"), v.clone())];
    let (a, b) = (
        request_text("log.info", &args(&half())),
        request_text("log.info", &args(&other)),
    );
    assert_ne!(a, b);
    assert_eq!(a, request_text("log.info", &args(&half())));
    // What was encoded is refused on the way back, in a list as well.
    for v in [half(), Value::list(vec![half()]).unwrap()] {
        for labels in [false, true] {
            let j = encode(&v, labels).unwrap();
            let err = decode(&j).unwrap_err();
            assert!(err.contains("Computed"), "{err}");
        }
    }
    // A record a program wrote with the same fields is a record: it encodes and decodes.
    let same = Value::record(vec![
        ("by", Value::text("local")),
        ("kind", Value::text("expr")),
        ("object", Value::text("a / 2")),
        ("used", Value::list(vec![Value::text("a")]).unwrap()),
        ("value", Value::float(0.5)),
    ])
    .unwrap();
    assert!(decode(&encode(&same, false).unwrap()).is_ok());
    assert_ne!(
        encode(&same, false).unwrap().text(),
        encode(&half(), false).unwrap().text()
    );
}
