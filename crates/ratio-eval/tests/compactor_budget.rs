//! The model calls a host's compactor reports through `EffectCtx::compactor` are counted
//! against the run's budget: calls, tokens and cost, for `context.compact`,
//! `context.safe_point` and a model call that compacts first, and again in replay.

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Scope};
use ratio_eval::host::{Host, ModelCard, Usage};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

const SRC: &str = r#"
fn compacted() -> (Int, Int, Bool) {
  let _ = context.compact(context.current())
  (spent().model_calls, spent().tokens, spent().cost == $0.000030)
}
fn twice() -> Int {
  let c = context.current()
  with { budget: { model_calls: 3 } } {
    let _ = context.compact(c)
    context.compact(c).tokens_after
  }
}
fn generated() -> (Int, Bool) {
  let _ = model.generate(prompt { task "say something" })
  (spent().model_calls, spent().cost == $0.000030)
}
fn paused() -> (Int, Int, Bool) {
  let _ = context.safe_point(context.current())
  (spent().model_calls, spent().tokens, spent().cost == $0.000030)
}
fn paused_with_nothing_left() -> Int {
  let c = context.current()
  with { budget: { model_calls: 1 } } {
    let _ = context.compact(c)
    context.safe_point(c).notices
  }
}
fn fails() -> Int {
  context.compact(context.current()).tokens_after
}
"#;

/// Three compactor calls: 330 tokens and 30 micro-units of money in all.
fn three_calls() -> [Usage; 3] {
    [Usage {
        input_tokens: 100,
        output_tokens: 10,
        cost: 10,
    }; 3]
}

fn host() -> Arc<ScriptedHost> {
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
    h.op("context.current", Ok(Value::int(3)));
    h
}

fn compaction() -> Value {
    Value::record(vec![
        ("tokens_before", Value::int(900)),
        ("tokens_after", Value::int(300)),
        ("summarised", Value::int(4)),
        ("model", Value::text("default")),
    ])
    .expect("a record")
}

fn safe_point() -> Value {
    Value::record(vec![
        ("steered", Value::list(Vec::new()).expect("a list")),
        ("notices", Value::int(0)),
        ("compacted", Value::bool(true)),
        ("paused_agents", Value::list(Vec::new()).expect("a list")),
    ])
    .expect("a record")
}

fn evaluate(
    p: &Arc<Prepared>,
    name: &str,
    h: &Arc<ScriptedHost>,
    tape: Arc<TapeHost>,
) -> Finished {
    h.load(p);
    let session = h.session();
    let entry = p.find("main.ratio", name).expect("an entry");
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(tape as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(eval))
}

/// Runs `name` recording a tape, and gives the outcome as text with the tape.
fn record(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> (String, String) {
    let opts = RecordOptions::new([7; 32]).expect("a key");
    let tape = Arc::new(TapeHost::record(Arc::clone(h) as Arc<dyn Host>, opts));
    let finished = evaluate(p, name, h, Arc::clone(&tape));
    (shown(p, &finished), tape.tape())
}

/// Replays `text` against a host whose compactor reports nothing.
fn replay(p: &Arc<Prepared>, name: &str, text: &str) -> String {
    let h = host();
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&h) as Arc<dyn Host>,
            text,
            ReplayOptions::default(),
        )
        .expect("a tape"),
    );
    let finished = evaluate(p, name, &h, tape);
    shown(p, &finished)
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!(
            "raise {} {}",
            e.kind(p),
            e.budget(p).as_deref().unwrap_or_default()
        ),
    }
}

/// What a run returns, checked to be the same when its tape is replayed.
fn run_and_replay(p: &Arc<Prepared>, name: &str, h: &Arc<ScriptedHost>) -> String {
    let (live, text) = record(p, name, h);
    assert_eq!(replay(p, name, &text), live, "{name}: replay");
    live
}

#[test]
fn every_compactor_call_its_tokens_and_cost_are_charged() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.compact", Ok(compaction()))
        .compacts("context.compact", &three_calls());
    assert_eq!(run_and_replay(&p, "compacted", &h), "[3,330,true]");
}

#[test]
fn a_compaction_without_a_report_is_charged_one_model_call() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.compact", Ok(compaction()));
    assert_eq!(run_and_replay(&p, "compacted", &h), "[1,0,false]");
}

#[test]
fn the_further_calls_count_against_the_model_call_cap() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.compact", Ok(compaction()))
        .op("context.compact", Ok(compaction()))
        .compacts("context.compact", &three_calls());
    assert_eq!(run_and_replay(&p, "twice", &h), "raise Budget model_calls");
}

#[test]
fn a_model_call_that_compacts_first_is_charged_both() {
    let p = support::prepared(SRC);
    let h = host();
    h.reply("done", Labels::NONE)
        .compacts("model.generate", &three_calls());
    assert_eq!(run_and_replay(&p, "generated", &h), "[4,true]");
}

#[test]
fn a_safe_point_that_compacts_is_charged_the_compactor_calls() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.safe_point", Ok(safe_point()))
        .compacts("context.safe_point", &three_calls());
    assert_eq!(run_and_replay(&p, "paused", &h), "[3,330,true]");
}

#[test]
fn a_safe_point_that_does_not_compact_is_charged_nothing() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.safe_point", Ok(safe_point()));
    assert_eq!(run_and_replay(&p, "paused", &h), "[0,0,false]");
}

#[test]
fn a_safe_point_is_refused_when_no_model_call_is_left() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.compact", Ok(compaction()))
        .op("context.safe_point", Ok(safe_point()));
    assert_eq!(
        run_and_replay(&p, "paused_with_nothing_left", &h),
        "raise Budget model_calls"
    );
    assert!(
        h.ops_seen().iter().all(|(b, _)| b != "context.safe_point"),
        "the refused safe point reaches no host"
    );
}

#[test]
fn a_compaction_that_fails_is_still_charged_what_it_used() {
    let p = support::prepared(SRC);
    let h = host();
    h.op("context.compact", Err("the compactor gave up".to_owned()))
        .compacts("context.compact", &three_calls());
    let (live, text) = record(&p, "fails", &h);
    assert!(live.starts_with("raise "), "{live}");
    assert!(
        text.lines()
            .any(|l| l.contains("\"ev\":\"complete\"") && l.contains("\"model_calls\":3")),
        "{text}"
    );
}
