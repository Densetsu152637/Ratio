//! Authored harnesses at run time (chapter 07, stage 21): a frame entering an authored
//! package's harness never holds secrets, at either tier. Asking for `secrets` is refused, and
//! an inherited `sees` (a `fork` frame) drops them, so a secret-labelled value cannot reach
//! the authored code. The same program in a user package keeps its secrets.

mod support;

use std::sync::Arc;

use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};
use ratio_names::{
    Area, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

const SOURCE: &str = r"
harness asks(s: Str) -> Int with { sees: { secrets: true } } { 4 }
harness forked(s: Str) -> Int with { context: fork } { 5 }
harness plain(s: Str) -> Int { 6 }

fn call_asks(s: Str) -> Int { asks(s) }
fn call_forked(s: Str) -> Int { forked(s) }
fn call_plain(s: Str) -> Int { plain(s) }
";

fn prepared_as(source: &Source) -> Arc<Prepared> {
    let package = PackageId::new(source.clone(), PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&package, rel.clone());
    registry.add_file(&package, rel, SOURCE.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let name = QualifiedName {
        lookup: ratio_names::Lookup::In(source.clone()),
        name: PackageName::parse("app").unwrap(),
        range: None,
    };
    let loaded = Loader::new(&registry, &builtin).load(&name);
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    let program = ratio_ir::lower(&loaded, &checked).unwrap();
    ratio_eval::prepare(&program).unwrap()
}

fn outcome(p: &Arc<Prepared>, name: &str, arg: Value) -> Result<i64, (String, Option<String>)> {
    let entry = p.find("main.ratio", name).unwrap();
    let eval = ratio_eval::evaluate(
        Arc::clone(p),
        entry,
        vec![arg],
        Limits::default(),
        CancelToken::new(),
    )
    .unwrap();
    match ratio_eval::block_on(eval).outcome {
        Outcome::Returned(v) => Ok(v.as_int().unwrap()),
        Outcome::Raised(e) => Err((e.kind(p), e.denied_by(p))),
    }
}

#[test]
fn a_user_harness_keeps_the_secrets_it_asks_for_or_inherits() {
    let p = prepared_as(&Source::User);
    assert_eq!(outcome(&p, "call_asks", support::secret("key")), Ok(4));
    assert_eq!(outcome(&p, "call_forked", support::secret("key")), Ok(5));
}

#[test]
fn an_authored_harness_never_sees_secrets() {
    let p = prepared_as(&Source::Authored(Area::Session));
    let denied = Err(("Denied".to_owned(), Some("sees".to_owned())));
    // Asking for them is refused when the frame opens, labelled argument or not.
    assert_eq!(
        outcome(&p, "call_asks", Value::text("plain")),
        Err(("Denied".to_owned(), Some("attenuation".to_owned())))
    );
    // Inherited through `fork`, they are dropped: the labelled argument is refused.
    assert_eq!(outcome(&p, "call_forked", support::secret("key")), denied);
    assert_eq!(outcome(&p, "call_plain", support::secret("key")), denied);
    // Unlabelled values pass.
    assert_eq!(outcome(&p, "call_forked", Value::text("plain")), Ok(5));
    assert_eq!(outcome(&p, "call_plain", Value::text("plain")), Ok(6));
}
