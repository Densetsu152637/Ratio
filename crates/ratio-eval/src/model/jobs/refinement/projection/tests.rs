use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

use super::{
    Answer, Atom, Ctx, Cx, Labels, Locked, Repr, Shape, Value, assemble, decode_free, fields,
};
use crate::commitments::refinement::Untrusted;
use crate::heap::Heap;
use crate::pmap::Map;
use crate::{CancelToken, Prepared};

const SOURCE: &str = r#"
enum Mode { FastPath, Careful }
type Reply = { count: Int, mode: Mode, @len(1, 4) note: Str, extra?: Int }
type Free = { @len(1, 4) note: Str, extra?: Int }

fn ordinary() -> Json { json.schema::<Free>() }

fn refined(p: Prompt) -> {
  count: Locked<Int>, mode: Locked<Mode>, note: Untrusted<Str>, extra?: Untrusted<Int>
} {
  model.generate_as::<Reply>(p, refine: {
    count: RefineTarget.Decision { target: KeyTarget.Key { name: "count" } },
    mode: RefineTarget.Decision { target: KeyTarget.Key { name: "mode" } }
  })
}
"#;

fn context() -> Ctx {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let main = RelPath::parse("main.ratio").unwrap();
    let mut registry = MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let loaded = Loader::new(&registry, &MemoryRegistry::new())
        .load(&QualifiedName::parse("user:app").unwrap());
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    let p = crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap();
    let base = type_index(&p, &["count", "extra", "mode", "note"], |ty| {
        matches!(p.types.get(ty as usize), Some(ratio_ir::Type::Int))
    });
    let projected = type_index(&p, &["count", "extra", "mode", "note"], |ty| {
        super::locked_inner(&p, ty).is_some()
    });
    let heap = Heap::unmetered();
    let mut entries = ["count", "mode"]
        .into_iter()
        .map(|name| (Value::text(name), selector(&p, name)));
    let selector = Value::new_map(Map::from_sorted(&heap, 2, &mut entries).unwrap());
    Ctx {
        p,
        builtin: "model.generate_refined".into(),
        args: vec![None, None, Some(selector)],
        type_args: vec![base, projected],
        site: 0,
        node: 0,
        loc: ratio_ir::Loc::default(),
        secrets: false,
    }
}

fn type_index(p: &Prepared, names: &[&str], first: impl Fn(u32) -> bool) -> u32 {
    let index = p.types.iter().position(|ty| {
        let ratio_ir::Type::Record(fields) = ty else {
            return false;
        };
        fields
            .iter()
            .map(|f| f.name.as_str())
            .eq(names.iter().copied())
            && first(fields[0].ty)
    });
    u32::try_from(index.unwrap()).unwrap()
}

fn selector(p: &Prepared, name: &str) -> Value {
    let key = p
        .enum_value(
            "KeyTarget",
            "Key",
            Some(Value::record(vec![("name", Value::text(name))]).unwrap()),
        )
        .unwrap();
    p.enum_value(
        "RefineTarget",
        "Decision",
        Some(Value::record(vec![("target", key)]).unwrap()),
    )
    .unwrap()
}

fn cx<'a>(c: &'a Ctx, heap: &'a Heap, cancel: &'a CancelToken) -> Cx<'a> {
    Cx {
        p: &c.p,
        heap,
        loc: c.loc,
        type_args: &c.type_args,
        cancel,
        regex: None,
        steps_left: u64::MAX,
        work: 0,
        debit: 0,
    }
}

#[test]
fn free_schema_uses_only_unselected_fields_and_matches_ordinary_schema() {
    let c = context();
    let fields = fields(&c).unwrap();
    assert_eq!(fields[0].key, "key:count");
    assert_eq!(fields[0].shape, Shape::Integer);
    assert_eq!(fields[1].key, "key:mode");
    assert_eq!(
        fields[1].shape,
        Shape::Choice(vec!["fast_path".into(), "careful".into()])
    );

    let (schema, work) = super::free(&c, &fields).unwrap().unwrap();
    let free = type_index(&c.p, &["extra", "note"], |_| true);
    assert_eq!(schema, crate::schema::schema_text(&c.p, free).0.unwrap());
    assert!(schema.contains(r#""minLength":1,"maxLength":4"#));
    assert!(schema.contains(r#""required":["note"],"additionalProperties":false"#));
    assert!(!schema.contains("count"));
    assert!(!schema.contains("mode"));
    assert!(work > 0);
}

#[test]
fn free_decoder_preserves_options_labels_and_ordinary_field_violations() {
    let c = context();
    let heap = Heap::unmetered();
    let cancel = CancelToken::new();
    let mut cx = cx(&c, &heap, &cancel);
    let fields = fields(&c).unwrap();
    let labels = Labels::source(1);
    let good = Value::json_from_str(r#"{"note":"ok"}"#, labels).unwrap();
    let decoded = decode_free(&mut cx, &c, &fields, &good).unwrap();
    assert_eq!(decoded.field("note").unwrap().as_text(), Some("ok"));
    assert_eq!(decoded.field("note").unwrap().labels(), labels);
    assert!(decoded.field("extra").unwrap().is_none());

    let free = type_index(&c.p, &["extra", "note"], |_| true);
    for text in [r#"{"count":42,"note":"ok"}"#, r#"{"note":5}"#, "{}"] {
        let bad = Value::json_from_str(text, labels).unwrap();
        let violations = decode_free(&mut cx, &c, &fields, &bad).unwrap_err();
        let ordinary = crate::json::decode(&c.p, &heap, &bad, free).unwrap();
        assert_eq!(violations, ordinary.unwrap_err());
    }
}

#[test]
fn assembly_keeps_nominal_tags_and_separates_free_and_locked_labels() {
    let c = context();
    let heap = Heap::unmetered();
    let cancel = CancelToken::new();
    let mut cx = cx(&c, &heap, &cancel);
    let model = Labels::source(2);
    let free_labels = Labels::source(1);
    let free = Value::json_from_str(r#"{"note":"ok"}"#, free_labels).unwrap();
    let free = decode_free(&mut cx, &c, &fields(&c).unwrap(), &free).unwrap();
    let answer = Answer::from([
        ("mode".into(), Locked::Kept(Atom::Text("fast_path".into()))),
        (
            "count".into(),
            Locked::Superseded {
                value: Untrusted(Atom::Integer(3)),
                basis: Untrusted(vec!["evidence".into()]),
            },
        ),
    ]);
    let result = assemble(&mut cx, &c, Some(&free), &answer, model).unwrap();
    assert_eq!(result.quick(), model | free_labels);
    assert_eq!(result.field("note").unwrap().labels(), free_labels);
    let kept = result.field("mode").unwrap();
    assert_eq!(kept.labels(), model);
    let ("Kept", payload) = super::prelude_payload(&c.p, "Locked", &kept).unwrap() else {
        panic!("expected the genuine Locked.Kept");
    };
    let mode = payload.field("value").unwrap();
    let Repr::Variant(e, i, _) = mode.repr else {
        panic!("expected a nominal enum atom");
    };
    assert_eq!(
        c.p.enums[e as usize].variants[i as usize].name.as_ref(),
        "FastPath"
    );
    assert!(mode.labels().is_empty());

    let changed = result.field("count").unwrap();
    let ("Superseded", payload) = super::prelude_payload(&c.p, "Locked", &changed).unwrap() else {
        panic!("expected the genuine Locked.Superseded");
    };
    assert_eq!(changed.labels(), model);
    let value = payload.field("value").unwrap();
    assert_eq!(value.as_int(), Some(3));
    assert_eq!(value.labels(), model);
    let basis = payload.field("basis").unwrap().elements().unwrap();
    assert_eq!(basis[0].as_text(), Some("evidence"));
    assert_eq!(basis[0].labels(), model);
}
