//! Complete replay of scoped agent refusals and ordinary version 10 tapes.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::{EffectKey, Host};
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::{CancelToken, Limits, Outcome, Prepared, Value};

const ROOT: &str = "turn";
const REFUSAL_EVENT: &str = r#""ev":"agent_refuse""#;

const REFUSAL_SOURCE: &str = r#"
type Report = { title: Str }

fn main() -> Bool {
  try {
    with { max_agents: 1 } {
      let _ = agents.spawn_as::<Report>("first")
      let _ = agents.spawn_as::<Report>("over budget")
      false
    }
  } catch e {
    if e.kind is Budget { true } else { false }
  }
}
"#;

fn host() -> Arc<ScriptedHost> {
    Arc::new(ScriptedHost::new(ROOT, Scope::session()))
}

fn record(host: &Arc<ScriptedHost>) -> Arc<TapeHost> {
    Arc::new(TapeHost::record(
        Arc::clone(host) as Arc<dyn Host>,
        RecordOptions::new([12; 32]).expect("recording key"),
    ))
}

fn replay(host: &Arc<ScriptedHost>, text: &str) -> Arc<TapeHost> {
    let tape = TapeHost::replay(
        Arc::clone(host) as Arc<dyn Host>,
        text,
        ReplayOptions::default(),
    )
    .expect("tape loads");
    assert_eq!(tape.divergence(), None, "tape verifies before execution");
    Arc::new(tape)
}

fn evaluate(program: &Arc<Prepared>, host: &ScriptedHost, tape: &Arc<TapeHost>) -> Outcome {
    host.load(program);
    let eval = ratio_eval::evaluate_with(
        Arc::clone(program),
        program.find("main.ratio", "main").expect("main entry"),
        vec![],
        Limits::default(),
        CancelToken::new(),
        &host.session(),
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>);
    support::with_timeout(move || ratio_eval::block_on(eval)).outcome
}

fn assert_caught_budget(outcome: &Outcome) {
    assert!(
        matches!(outcome, Outcome::Returned(value) if value.as_bool() == Some(true)),
        "expected a caught Budget error, got {outcome:?}",
    );
}

fn record_refusal(program: &Arc<Prepared>) -> (Outcome, String) {
    let host = host();
    host.op("agents.spawn_as", Ok(Value::text("first-task")));
    let tape = record(&host);
    let outcome = evaluate(program, &host, &tape);
    assert_caught_budget(&outcome);
    assert_eq!(
        host.operations().len(),
        1,
        "only the first spawn reaches the host",
    );
    (outcome, tape.tape())
}

fn recorded_refusal(text: &str) -> (EffectKey, String) {
    let mut lines = text.lines().filter(|line| line.contains(REFUSAL_EVENT));
    let line = lines.next().expect("a refused spawn is recorded");
    assert_eq!(lines.next(), None, "exactly one spawn was refused");
    let field = |name| {
        line.split_once(&format!(r#""{name}":""#))
            .and_then(|(_, rest)| rest.split_once('"'))
            .map(|(value, _)| value)
            .expect("recorded string field")
    };
    let limiter = field("limiter");
    let key = field("key");
    let (frame, site) = key.rsplit_once("/e").expect("site suffix");
    let (site, occurrence) = site.split_once('#').expect("occurrence suffix");
    assert_eq!(frame, limiter, "the spawn runs in its only capped frame");

    // The wire key uses the site index and occurrence. This fixture has no fork branch.
    let effect = EffectKey {
        frame: frame.into(),
        branch: "".into(),
        site: ([0; 32], site.parse().expect("site index")),
        occurrence: occurrence.parse().expect("occurrence"),
    };
    assert_eq!(effect.to_string(), key);
    (effect, limiter.to_owned())
}

#[test]
fn complete_replay_consumes_the_refusal_once() {
    let program = support::prepared(REFUSAL_SOURCE);
    let (_, text) = record_refusal(&program);
    let (key, limiter) = recorded_refusal(&text);

    let host = host();
    let tape = replay(&host, &text);
    assert_eq!(tape.replayed_agent_refusal(&key), Some(limiter.as_str()));
    assert_caught_budget(&evaluate(&program, &host, &tape));
    assert_eq!(tape.divergence(), None);
    assert!(
        host.operations().is_empty(),
        "complete replay performs no live spawn",
    );

    assert!(!tape.consume_agent_refusal(&key, &limiter));
    assert!(tape.divergence().is_some(), "reusing a refusal diverges");
}

#[test]
fn complete_replay_cannot_finish_with_an_unconsumed_refusal() {
    let program = support::prepared(REFUSAL_SOURCE);
    let (outcome, text) = record_refusal(&program);
    let (key, limiter) = recorded_refusal(&text);
    let tape = replay(&host(), &text);

    assert_eq!(tape.replayed_agent_refusal(&key), Some(limiter.as_str()));
    let error = tape
        .turn_end(&outcome, &program)
        .expect_err("looking up the refusal does not consume it");
    assert!(error.contains("agent refusal"), "{error}");
    assert!(error.contains(key.to_string().as_str()), "{error}");
}

#[test]
fn ordinary_v10_tape_still_replays_without_an_agent_refusal() {
    let program = support::prepared("fn main() -> Untrusted<Str> { memory.environment() }");
    let original = host();
    original.op(
        "memory.environment",
        Ok(Value::text("recorded environment")),
    );
    let recording = record(&original);
    let expected = evaluate(&program, &original, &recording);
    assert!(matches!(expected, Outcome::Returned(value)
            if value.as_text() == Some("recorded environment")),);

    // This ordinary write-ahead issue and response were supported by the v10 format
    // before agent budgets, and need no refusal marker.
    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(text.contains(r#""ev":"issue""#));
    assert!(!text.contains(REFUSAL_EVENT));

    let fresh = host();
    let tape = replay(&fresh, &text);
    let result = evaluate(&program, &fresh, &tape);
    assert!(matches!(result, Outcome::Returned(value)
            if value.as_text() == Some("recorded environment")),);
    assert_eq!(tape.divergence(), None);
    assert!(fresh.operations().is_empty());
}

#[test]
fn reader_accepts_a_handwritten_marker_free_v10_tape() {
    let program = support::prepared(
        r#"
fn main() -> Bool { true }
fn reply_digest() -> Untrusted<Str> { hash.blake3("ok:true") }
"#,
    );
    let digest = support::run_with(&program, "reply_digest", vec![], Limits::default());
    let Outcome::Returned(digest) = digest.outcome else {
        panic!("the fixture's reply digest must return");
    };

    // An effect-free root turn writes only its header and reply footer. The
    // header carries the clamped evaluation limit as its step cap.
    let text = format!(
        concat!(
            r#"{{"tape":10,"ir":2,"mode":"default","headless":false,"#,
            r#""seed":"{seed}","root":"turn","caps":{{"steps":{step_cap}}},"width":16}}"#,
            "\n",
            r#"{{"end":"{end}"}}"#,
        ),
        seed = "00".repeat(32),
        step_cap = Limits::default().clamped().steps,
        end = digest.as_text().expect("reply digest text"),
    );
    let fresh = host();
    let tape = replay(&fresh, &text);
    let outcome = evaluate(&program, &fresh, &tape);
    assert!(
        matches!(&outcome, Outcome::Returned(value) if value.as_bool() == Some(true)),
        "expected the historical tape's reply, got {outcome:?}",
    );
    assert_eq!(tape.divergence(), None);
}

#[test]
fn legacy_spawn_without_context_replays_from_a_v10_tape() {
    let program = support::prepared(
        r#"
type Report = { title: Str }
fn main() -> Untrusted<Report> {
  agents.delegate_as::<Report>("legacy request", opts: { title: "review" })
}
"#,
    );
    let original = host();
    original.op(SPAWN, Ok(Value::text("legacy-task")));
    original.op(
        "agents.join_as",
        Ok(Value::json_from_str(r#"{"title":"legacy"}"#, ratio_eval::Labels::NONE).unwrap()),
    );
    let recording = record(&original);
    let expected = evaluate(&program, &original, &recording);
    assert!(
        matches!(expected, Outcome::Returned(value) if value.field("title").and_then(|v| v.as_text().map(str::to_owned)).as_deref() == Some("legacy"))
    );
    let text = recording.tape();
    assert!(text.starts_with(r#"{"tape":10,"#));
    assert!(
        !text.contains("legacy request"),
        "spawn brief remains redacted"
    );

    let fresh = host();
    let tape = replay(&fresh, &text);
    let replayed = evaluate(&program, &fresh, &tape);
    assert!(matches!(replayed, Outcome::Returned(_)));
    assert_eq!(tape.divergence(), None);
    assert!(
        fresh.operations().is_empty(),
        "legacy replay launches no live agent"
    );
}
