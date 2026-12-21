//! A portable report's fallback extraction is tied to the model selected by its frame.

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Labels, Limits, Outcome, Prepared, Value};

const ORIGINAL_MODEL: &str = "extractor-a";
const CHANGED_MODEL: &str = "extractor-b";

const SOURCE: &str = r#"
type Finding = { count: Int }
fn portable(model_id: Str) -> Untrusted<Finding> {
  with { model: ModelRef.Named { id: model_id } } {
    agents.delegate_report::<Finding>("Count examples", opts: { tags: ["wf:test"] })
  }
}
"#;

fn fake_host(reply: &str) -> Arc<ScriptedHost> {
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.refuse_typed_agent_reports();
    for model in [ORIGINAL_MODEL, CHANGED_MODEL] {
        host.card(ModelCard {
            name: Arc::from(model),
            location: Location::Local,
            card: Card::default(),
        });
    }
    host.op(
        "agents.delegate",
        Ok(Value::record(vec![
            ("ok", Value::bool(true)),
            ("report", Value::text("Two examples were reviewed.")),
        ])
        .unwrap()),
    );
    host.reply(reply, Labels::NONE);
    host
}

fn run(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>, model: &str) -> Outcome {
    host.load(program);
    let evaluation = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "portable").unwrap(),
        vec![Value::text(model)],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .unwrap()
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    ratio_eval::block_on(evaluation).outcome
}

fn assert_recorded_report(outcome: Outcome) {
    let Outcome::Returned(report) = outcome else {
        panic!("expected the recorded report, got {outcome:?}");
    };
    assert_eq!(report.field("count").unwrap().as_int(), Some(2));
}

#[test]
fn portable_extraction_replays_only_with_the_recorded_frame_model() {
    let program = support::prepared(SOURCE);
    let live = fake_host(r#"{"count":2}"#);
    let recording = Arc::new(TapeHost::record(
        Arc::clone(&live) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).unwrap(),
    ));
    assert_recorded_report(run(&program, &live, &recording, ORIGINAL_MODEL));
    let calls = live.model_calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(&*calls[0].builtin, "model.extract");
    assert_eq!(&*calls[0].model.0, ORIGINAL_MODEL);
    let recorded = recording.tape();

    for lenient in [false, true] {
        for model in [ORIGINAL_MODEL, CHANGED_MODEL] {
            let isolated = fake_host(r#"{"count":99}"#);
            let replay = Arc::new(
                TapeHost::replay(
                    Arc::clone(&isolated) as Arc<dyn Host>,
                    &recorded,
                    ReplayOptions {
                        lenient,
                        ..ReplayOptions::default()
                    },
                )
                .unwrap(),
            );
            let outcome = run(&program, &isolated, &replay, model);
            assert!(
                isolated.model_calls().is_empty(),
                "{model}, lenient={lenient}"
            );
            assert!(
                isolated.operations().is_empty(),
                "{model}, lenient={lenient}"
            );
            if model == ORIGINAL_MODEL {
                assert_eq!(replay.divergence(), None);
                assert_recorded_report(outcome);
            } else {
                assert!(
                    matches!(outcome, Outcome::Raised(_)),
                    "expected divergence for {model}, lenient={lenient}, got {outcome:?}"
                );
                assert!(
                    replay.divergence().is_some(),
                    "missing tape divergence for {model}, lenient={lenient}"
                );
            }
        }
    }
}
