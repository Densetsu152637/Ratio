//! T7-default-unchanged: a tape recorded before `lower` existed replays with the same charge,
//! the same entries and the same output.

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const SOURCE: &str = include_str!("../../../conformance/lowering/T7-default-unchanged.ratio");

/// The charge, the output and the tape of [`SOURCE`], recorded on the parent of the change
/// that added `lower`: `steps N`, `output V`, then the tape as written.
const PINNED: &str = include_str!("../../../conformance/lowering/T7-default-unchanged.tape");

fn host(p: &Prepared) -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(ModelCard {
        name: Arc::from("default"),
        location: Location::Local,
        card: Card {
            max_output: Some(200),
            window: Some(8000),
            local: true,
            ..Card::default()
        },
    });
    h.load(p);
    h
}

fn scripted(p: &Prepared) -> Arc<ScriptedHost> {
    let h = host(p);
    h.reply(
        r#"{"step_1": "six sevens", "step_2": "42", "answer": 42}"#,
        Labels::NONE,
    );
    h.reply(
        r#"{"pass": true, "issues": [], "summary": "correct"}"#,
        Labels::NONE,
    );
    h
}

fn run(p: &Arc<Prepared>, h: &Arc<ScriptedHost>, tape: &Arc<TapeHost>) -> Finished {
    let session = h.session();
    let entry = p.find("main.ratio", "main").expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::<Value>::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

fn output(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => panic!("{} {:?}", e.kind(p), e.message()),
    }
}

fn record(p: &Arc<Prepared>) -> (u64, String, String) {
    let h = scripted(p);
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&h) as Arc<dyn Host>,
        RecordOptions::new([7; 32]).expect("a key"),
    ));
    let f = run(p, &h, &tape);
    let out = output(p, &f);
    (f.steps, out, tape.tape())
}

/// The entries of a tape, without its header (which names the library version).
fn entries(tape: &str) -> Vec<&str> {
    tape.lines().skip(1).collect()
}

#[test]
fn a_tape_recorded_before_lower_existed_replays_unchanged() {
    let p = support::prepared(SOURCE);
    let (steps, out, text) = record(&p);
    let mut pinned = PINNED.splitn(3, '\n');
    let (Some(want_steps), Some(want_out), Some(old)) =
        (pinned.next(), pinned.next(), pinned.next())
    else {
        panic!("nothing pinned; recorded:\nsteps {steps}\noutput {out}\n{text}");
    };
    assert_eq!(format!("steps {steps}"), want_steps);
    assert_eq!(format!("output {out}"), want_out);
    assert_eq!(entries(&text), entries(old));

    let h = host(&p);
    let replay = Arc::new(
        TapeHost::replay(
            Arc::clone(&h) as Arc<dyn Host>,
            old,
            ReplayOptions::default(),
        )
        .expect("loads the earlier tape"),
    );
    let f = run(&p, &h, &replay);
    assert_eq!(format!("output {}", output(&p, &f)), want_out);
    assert_eq!(format!("steps {}", f.steps), want_steps);
    assert!(h.model_calls().is_empty(), "replay asked the model");
}
