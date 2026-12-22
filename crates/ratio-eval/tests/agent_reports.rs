mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Mode, Scope, ToolPat, ToolSet};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Evaluation, Labels, Limits, Outcome, Prepared, StartError, Value};

const SOURCE: &str = r#"
type Finding = { title: Str, count: Int }
fn direct() -> Untrusted<Finding> {
  let task = agents.spawn_as::<Finding>("look", opts: { agent: "doctrine:critic" })
  agents.join_as::<Finding>(task)
}
fn delegated() -> Untrusted<Finding> {
  agents.delegate_as::<Finding>("look")
}
fn writer() -> Untrusted<Finding> {
  agents.delegate_as::<Finding>("look", opts: { access: write })
}
fn hosted() -> Untrusted<Finding> {
  agents.delegate_as::<Finding>("look", opts: { location: cloud })
}
fn labelled(brief: Untrusted<Str>) -> Untrusted<Finding> {
  agents.delegate_as::<Finding>(brief)
}
"#;

fn start(
    p: &Arc<Prepared>,
    name: &str,
    host: Arc<dyn Host>,
    inner: &ScriptedHost,
    args: Vec<Value>,
) -> Result<Evaluation, StartError> {
    inner.load(p);
    ratio_eval::evaluate_with(
        Arc::clone(p),
        p.find("main.ratio", name).expect("entry"),
        args,
        Limits::default(),
        CancelToken::new(),
        &inner.session(),
        host,
    )
}

fn fake(scope: Scope) -> Arc<ScriptedHost> {
    Arc::new(ScriptedHost::new("turn", scope))
}

fn degraded_events(p: &Prepared, host: &ScriptedHost) -> usize {
    host.events()
        .iter()
        .filter(|event| {
            event.args.iter().any(|(name, data)| {
                &**name == "data"
                    && ratio_eval::to_json_text(p, data).contains(r#""status":"degraded""#)
            })
        })
        .count()
}

fn submissions(host: &ScriptedHost, replies: &[&str]) {
    host.op("agents.spawn_as", Ok(Value::text("task-1")));
    for reply in replies {
        host.op(
            "agents.join_as",
            Ok(Value::json_from_str(reply, Labels::NONE).unwrap()),
        );
    }
}

fn operation_arg(op: &ratio_eval::host::Operation, name: &str) -> Option<Value> {
    op.args
        .iter()
        .find(|(n, _)| &**n == name)
        .map(|(_, value)| value.clone())
}

#[test]
fn invalid_submissions_are_repaired_on_the_same_task() {
    let p = support::prepared(SOURCE);
    let host = fake(Scope::session());
    submissions(
        &host,
        &[r#"{"title":"bad"}"#, r#"{"title":"ok","count":2}"#],
    );
    let eval = start(
        &p,
        "direct",
        Arc::clone(&host) as Arc<dyn Host>,
        &host,
        vec![],
    )
    .unwrap();
    let Outcome::Returned(report) = ratio_eval::block_on(eval).outcome else {
        panic!("report")
    };
    assert_eq!(report.field("title").unwrap().as_text(), Some("ok"));
    let ops = host.operations();
    assert_eq!(ops.len(), 3);
    assert_eq!(&*ops[0].builtin, "agents.spawn_as");
    assert!(operation_arg(&ops[0], "report_schema").is_some());
    assert_eq!(operation_arg(&ops[0], "repairs").unwrap().as_int(), Some(2));
    for (attempt, op) in [0, 1].into_iter().zip(&ops[1..]) {
        assert_eq!(&*op.builtin, "agents.join_as");
        assert_eq!(operation_arg(op, "task").unwrap().as_text(), Some("task-1"));
        assert_eq!(
            operation_arg(op, "attempt").unwrap().as_int(),
            Some(attempt)
        );
        assert_eq!(operation_arg(op, "violations").is_some(), attempt != 0);
    }
}

#[test]
fn refusal_at_load_and_repair_exhaustion() {
    let p = support::prepared(SOURCE);
    let old = fake(Scope::session());
    old.refuse_typed_agent_reports();
    assert!(matches!(
        start(
            &p,
            "delegated",
            Arc::clone(&old) as Arc<dyn Host>,
            &old,
            vec![]
        ),
        Err(StartError::TypedAgentReports)
    ));
    let host = fake(Scope::session());
    submissions(&host, &["{}", "{}", "{}"]);
    let eval = start(
        &p,
        "delegated",
        Arc::clone(&host) as Arc<dyn Host>,
        &host,
        vec![],
    )
    .unwrap();
    let Outcome::Raised(error) = ratio_eval::block_on(eval).outcome else {
        panic!("schema failure")
    };
    assert_eq!(error.kind(&p), "SchemaMismatch");
    assert_eq!(host.operations().len(), 4);
}

#[test]
fn both_hostless_evaluation_constructors_refuse_typed_reports_at_load() {
    let prepared = support::prepared(SOURCE);
    let entry = prepared.find("main.ratio", "direct").expect("entry");
    assert!(matches!(
        ratio_eval::evaluate(
            Arc::clone(&prepared),
            entry,
            vec![],
            Limits::default(),
            CancelToken::new(),
        ),
        Err(StartError::TypedAgentReports)
    ));
    assert!(matches!(
        ratio_eval::evaluate_in(
            prepared,
            entry,
            vec![],
            Limits::default(),
            CancelToken::new(),
            &ratio_eval::frame::Session::default(),
        ),
        Err(StartError::TypedAgentReports)
    ));
}

#[test]
fn denied_requests_never_reach_the_host() {
    let p = support::prepared(SOURCE);
    let cases = [
        (
            "writer",
            "mode",
            Scope {
                mode: Mode::Plan,
                ..Scope::session()
            },
            vec![],
        ),
        (
            "direct",
            "attenuation",
            Scope {
                tools: ToolSet::none(),
                ..Scope::session()
            },
            vec![],
        ),
        (
            "hosted",
            "attenuation",
            Scope {
                location: Location::Local,
                ..Scope::session()
            },
            vec![],
        ),
        (
            "delegated",
            "attenuation",
            Scope {
                tools: ToolSet::of([ToolPat::parse("spawn_agent").unwrap()]),
                ..Scope::session()
            },
            vec![],
        ),
        (
            "labelled",
            "secrecy",
            Scope::session(),
            vec![Value::text("private").with_labels(Labels::source(0))],
        ),
    ];
    for (name, by, scope, args) in cases {
        let host = fake(scope);
        let eval = start(&p, name, Arc::clone(&host) as Arc<dyn Host>, &host, args).unwrap();
        let Outcome::Raised(error) = ratio_eval::block_on(eval).outcome else {
            panic!("denial")
        };
        assert_eq!(error.kind(&p), "Denied", "{name}");
        assert_eq!(error.denied_by(&p).as_deref(), Some(by), "{name}");
        assert!(host.operations().is_empty());
    }
}

#[test]
fn a_completed_report_replays_without_spawning_or_collecting_again() {
    let p = support::prepared(SOURCE);
    let live = fake(Scope::session());
    submissions(&live, &[r#"{"title":"reviewed","count":1}"#]);
    let record = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).unwrap(),
    ));
    let eval = start(
        &p,
        "delegated",
        Arc::clone(&record) as Arc<dyn Host>,
        &live,
        vec![],
    )
    .unwrap()
    .with_tape(Arc::clone(&record) as Arc<dyn Tape>);
    let Outcome::Returned(expected) = ratio_eval::block_on(eval).outcome else {
        panic!("record")
    };
    assert!(
        live.model_calls().is_empty(),
        "typed reports need no extraction"
    );
    assert_eq!(
        degraded_events(&p, &live),
        0,
        "typed reports do not degrade"
    );

    let other = fake(Scope::session());
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&other) as Arc<dyn Host>,
            &record.tape(),
            ReplayOptions::default(),
        )
        .unwrap(),
    );
    let eval = start(
        &p,
        "delegated",
        Arc::clone(&tape) as Arc<dyn Host>,
        &other,
        vec![],
    )
    .unwrap()
    .with_tape(tape as Arc<dyn Tape>);
    let Outcome::Returned(actual) = ratio_eval::block_on(eval).outcome else {
        panic!("replay")
    };
    assert_eq!(
        ratio_eval::to_json_text(&p, &actual),
        ratio_eval::to_json_text(&p, &expected)
    );
    assert!(other.operations().is_empty());
    assert!(
        other.model_calls().is_empty(),
        "replay makes no extraction call"
    );
    assert_eq!(
        degraded_events(&p, &other),
        0,
        "typed replay does not degrade"
    );
}

#[test]
fn report_types_need_json_form_and_cannot_hold_secrets_or_unchecked_quotes() {
    for (ty, code) in [
        ("Prompt", "C0038"),
        ("{ private: Secret<Str> }", "C0060"),
        ("Quote", "C0055"),
    ] {
        let loaded = support::load_files(&[(
            "main.ratio",
            &format!(
                "type ReportShape = {ty}\nfn invalid() -> () {{ let _ = agents.spawn_as::<ReportShape>(\"brief\") }}"
            ),
        )]);
        assert!(loaded.is_clean());
        let result = ratio_check::check(&loaded);
        assert!(
            result
                .diagnostics
                .iter()
                .any(|d| d.code.to_string() == code),
            "{ty}: {:?}",
            result.diagnostics
        );
    }
}

#[test]
fn a_changed_typed_report_request_cannot_spawn_during_lenient_replay() {
    let p = support::prepared(SOURCE);
    let live = fake(Scope::session());
    submissions(&live, &[r#"{"title":"reviewed","count":1}"#]);
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).unwrap(),
    ));
    let evaluation = start(
        &p,
        "labelled",
        Arc::clone(&tape) as Arc<dyn Host>,
        &live,
        vec![Value::text("original")],
    )
    .unwrap()
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    assert!(matches!(
        ratio_eval::block_on(evaluation).outcome,
        Outcome::Returned(_)
    ));

    let isolated = fake(Scope::session());
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&isolated) as Arc<dyn Host>,
            &tape.tape(),
            ReplayOptions {
                lenient: true,
                ..ReplayOptions::default()
            },
        )
        .unwrap(),
    );
    let evaluation = start(
        &p,
        "labelled",
        Arc::clone(&replay) as Arc<dyn Host>,
        &isolated,
        vec![Value::text("changed")],
    )
    .unwrap()
    .with_tape(replay as Arc<dyn Tape>);
    assert!(matches!(
        ratio_eval::block_on(evaluation).outcome,
        Outcome::Raised(_)
    ));
    assert!(isolated.operations().is_empty());
}

#[test]
fn portable_delegation_extracts_a_plain_report_on_an_older_host() {
    let p = support::prepared(
        r#"
type Finding = { title: Str, count: Int }
fn portable() -> Untrusted<Finding> {
  agents.delegate_report::<Finding>("look", opts: { tags: ["wf:test", "phase:read"] })
}
"#,
    );
    let host = fake(Scope::session());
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
    host.op(
        "agents.delegate",
        Ok(Value::record(vec![
            ("ok", Value::bool(true)),
            ("report", Value::text("Two examples were reviewed.")),
        ])
        .unwrap()),
    );
    host.reply(r#"{"title":"reviewed","count":2}"#, Labels::NONE);
    let eval = start(
        &p,
        "portable",
        Arc::clone(&host) as Arc<dyn Host>,
        &host,
        vec![],
    )
    .unwrap();
    let outcome = ratio_eval::block_on(eval).outcome;
    let Outcome::Returned(value) = outcome else {
        panic!("expected an extracted report, got {outcome:?}")
    };
    assert_eq!(value.field("count").unwrap().as_int(), Some(2));
    assert_eq!(
        host.operations()
            .iter()
            .map(|op| &*op.builtin)
            .collect::<Vec<_>>(),
        ["agents.delegate"]
    );
    assert!(host.seen().is_empty());
    let calls = host.model_calls();
    assert_eq!(calls.len(), 1, "one extraction after the delegation");
    assert_eq!(&*calls[0].builtin, "model.extract");
    assert_eq!(degraded_events(&p, &host), 1, "one fallback event");
}
