use std::sync::Arc;

use ratio::frame::{Card, Location, Mode, Scope};
use ratio::host::ModelCard;
use ratio::{CancelToken, Labels, Limits, Outcome, Prepared, ScriptedHost, Value};

const SOURCE: &str = r#"
import std:workflow

type Review = { title: Str, count: Int }

fn review() -> Untrusted<Review> {
  workflow.agent({
    run: "portable", phase: "inspect", label: "runtime", profile: "critic",
    budget: { tokens: 2000 },
  }, |opts| agents.delegate_report::<Review>("review the source", opts: opts))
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

#[test]
fn workflow_agent_extracts_a_plain_report_on_an_older_host() {
    let prepared = prepared();
    let host = Arc::new(ScriptedHost::new(
        "turn",
        Scope {
            mode: Mode::Plan,
            ..Scope::session()
        },
    ));
    host.refuse_typed_agent_reports();
    host.card(ModelCard {
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(256),
            local: true,
            ..Card::default()
        },
    });
    let plain_report = Value::record(vec![
        ("ok", Value::bool(true)),
        ("report", Value::text("Two examples were reviewed.")),
    ])
    .unwrap();
    host.op("agents.delegate", Ok(plain_report));
    host.reply(r#"{"title":"reviewed","count":2}"#, Labels::NONE);
    host.load(&prepared);

    let evaluation = ratio::evaluate_with(
        Arc::clone(&prepared),
        prepared.find_root("main.ratio", "review").unwrap(),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(&host) as Arc<dyn ratio::Host>,
    )
    .expect("portable delegation must load without typed-report support");
    let report = match ratio::block_on(evaluation).outcome {
        Outcome::Returned(report) => report,
        Outcome::Raised(error) => panic!("{}: {:?}", error.kind(&prepared), error.message()),
    };
    assert_eq!(report.field("title").unwrap().as_text(), Some("reviewed"));
    assert_eq!(report.field("count").unwrap().as_int(), Some(2));
    assert!(host.seen().is_empty());
    let calls = host.model_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(&*calls[0].builtin, "model.extract");

    assert_portable_delegation(&prepared, &host);
    assert_portable_progress(&prepared, &host);
}

fn assert_portable_delegation(prepared: &Prepared, host: &ScriptedHost) {
    let operations = host.operations();
    let [delegation] = operations.as_slice() else {
        panic!("expected one host operation, got {}", operations.len());
    };
    assert_eq!(&*delegation.builtin, "agents.delegate");
    let (_, opts) = delegation
        .args
        .iter()
        .find(|(name, _)| &**name == "opts")
        .unwrap();
    assert_eq!(
        opts.field("agent").unwrap().as_text(),
        Some("doctrine:critic")
    );
    let access = opts.field("access").unwrap();
    assert_eq!(ratio::interp::to_json_text(prepared, &access), r#""read""#);
    let budget = opts.field("budget").unwrap();
    assert_eq!(budget.field("tokens").unwrap().as_int(), Some(2000));
}

fn assert_portable_progress(prepared: &Prepared, host: &ScriptedHost) {
    let events: Vec<String> = host
        .events()
        .iter()
        .map(|event| {
            let (_, data) = event
                .args
                .iter()
                .find(|(name, _)| &**name == "data")
                .unwrap();
            ratio::interp::to_json_text(prepared, data)
        })
        .collect();
    let [started, degraded, finished] = events.as_slice() else {
        panic!("expected three workflow events, got {events:?}");
    };
    assert!(started.contains(r#""kind":"agent_started""#), "{started}");
    for expected in [
        r#""schema":"workflow.event/1""#,
        r#""kind":"log""#,
        r#""status":"degraded""#,
        r#""run":"portable""#,
        r#""phase":"inspect""#,
        r#""label":"runtime""#,
    ] {
        assert!(degraded.contains(expected), "{expected} in {degraded}");
    }
    assert!(
        finished.contains(r#""kind":"agent_finished""#),
        "{finished}"
    );
    assert!(finished.contains(r#""status":"done""#), "{finished}");
}
