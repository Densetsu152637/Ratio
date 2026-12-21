use std::sync::Arc;

use ratio::frame::Scope;
use ratio::{CancelToken, Labels, Limits, Outcome, Prepared, ScriptedHost, Value};

const BRIEF: &str = "Review the example.";
const SOURCE: &str = r#"
import std:workflow

type Review = { title: Str }

fn review(brief: Str) -> Untrusted<Review> {
  workflow.agent({
    run: "run", phase: "inspect", label: "example", profile: "critic",
  }, |opts| agents.delegate_as::<Review>(brief, opts: opts))
}
"#;

fn prepared() -> Arc<Prepared> {
    let package = ratio::PackageId::new(
        ratio::Source::User,
        ratio::names::PackageName::parse("app").unwrap(),
    );
    let main = ratio::RelPath::parse("main.ratio").unwrap();
    let mut registry = ratio::MemoryRegistry::new();
    registry.set_entry(&package, main.clone());
    registry.add_file(&package, main, SOURCE.as_bytes().to_vec());
    let builtin = ratio::StdRegistry::embedded();
    let loaded = ratio::Loader::new(&registry, &builtin)
        .load(&ratio::QualifiedName::parse("user:app").unwrap());
    let checked = ratio::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    ratio::prepare(&ratio::lower(&loaded, &checked).unwrap()).unwrap()
}

fn review(program: &Arc<Prepared>, brief: Value) -> (Outcome, Arc<ScriptedHost>) {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(program);
    host.op("agents.spawn_as", Ok(Value::text("review-1")));
    host.op(
        "agents.join_as",
        Ok(Value::json_from_str(r#"{"title":"reviewed"}"#, Labels::NONE).unwrap()),
    );
    let evaluation = ratio::evaluate_with(
        Arc::clone(program),
        program.find_root("main.ratio", "review").unwrap(),
        vec![brief],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .unwrap();
    (ratio::block_on(evaluation).outcome, host)
}

#[test]
fn workflow_agent_refuses_a_labelled_brief_before_host_dispatch() {
    let program = prepared();
    let brief = Value::text(BRIEF).with_labels(Labels::source(0));
    let (outcome, host) = review(&program, brief);
    assert!(
        host.operations().is_empty(),
        "the host received an operation"
    );

    let Outcome::Raised(error) = outcome else {
        panic!("the labelled brief must raise Denied");
    };
    assert_eq!(error.kind(&program), "Denied");
    assert_eq!(error.denied_by(&program).as_deref(), Some("secrecy"));
}

#[test]
fn workflow_agent_accepts_the_same_brief_without_a_label() {
    let program = prepared();
    let (outcome, host) = review(&program, Value::text(BRIEF));
    let report = match outcome {
        Outcome::Returned(report) => report,
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(&program), error.message()),
    };
    assert_eq!(report.field("title").unwrap().as_text(), Some("reviewed"));

    let operations = host.operations();
    let [spawn, join] = operations.as_slice() else {
        panic!(
            "expected a spawn and join, got {} operations",
            operations.len()
        );
    };
    assert_eq!(&*spawn.builtin, "agents.spawn_as");
    assert_eq!(&*join.builtin, "agents.join_as");
}
