//! Slice R (design MR-1 to MR-3): `classify` and `choose` confidence from log probabilities,
//! `model.generate_rated`, and `model.cascade` with its outcomes, escalation, `budget` node and
//! tape. Every Ratio test here runs twice under the test runner (TS-3): recorded, then replayed
//! from its own tape under a permuted completion order, and must agree.

mod support;

use std::sync::Arc;

use ratio_eval::frame::{Card, Location, Prices, Scope};
use ratio_eval::host::{Host, ModelCard, TokenLogprob, Usage};
use ratio_eval::scripted::{Scripted, ScriptedHost};
use ratio_eval::tape::{RecordOptions, ReplayOptions, Tape, TapeHost};
use ratio_eval::testing::{self, TestOptions, TestOutcome, TestReport};
use ratio_eval::{CancelToken, Finished, Labels, Limits, Outcome, Prepared, Value};

fn test_program(files: &[(&str, &str)]) -> ratio_ir::Program {
    let loaded = support::load_files(files);
    assert!(
        loaded.is_clean(),
        "{:?} {:?}",
        loaded.diagnostics,
        loaded.modules.iter().map(|m| &m.syntax).collect::<Vec<_>>()
    );
    let checked = ratio_check::check(&loaded);
    assert!(
        checked.is_clean(),
        "{:#?}",
        checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    );
    ratio_ir::lower_tests(&loaded, &checked).expect("lowers")
}

fn run_opts(source: &str, opts: &TestOptions) -> TestReport {
    let full = format!("{PRELUDE}{source}");
    testing::run(&test_program(&[("main.ratio", &full)]), "user:app", opts).expect("runs")
}

fn run(source: &str) -> TestReport {
    run_opts(source, &TestOptions::default())
}

fn outcome<'a>(r: &'a TestReport, name: &str) -> &'a testing::TestResult {
    r.tests
        .iter()
        .find(|t| t.name == name)
        .unwrap_or_else(|| panic!("no test `{name}` in {}", r.to_json()))
}

fn passes(r: &TestReport, name: &str) {
    let t = outcome(r, name);
    assert_eq!(t.outcome, TestOutcome::Passed, "{name}: {}", r.to_json());
}

fn fails(r: &TestReport, name: &str, kind: &str) {
    let t = outcome(r, name);
    assert_ne!(t.outcome, TestOutcome::Passed, "{name}: {}", r.to_json());
    assert_eq!(t.kind.as_deref(), Some(kind), "{name}: {}", r.to_json());
}

/// Shared declarations of the Ratio tests: a record type, an enum, and replies scripted with
/// tokens that spell them.
const PRELUDE: &str = r#"
type Fix = { file: Str }
enum Kind { bug, feature }

// `{"file":"<f>"}` in two tokens, both of log probability `lp`.
fn fix(f: Str, lp: Float) -> ScriptedReply {
  {
    text: "\{\"file\":\"{f}\"\}",
    tokens: [
      { token: "\{\"file\":", logprob: lp, top: [] },
      { token: "\"{f}\"\}", logprob: lp, top: [] },
    ],
  }
}

fn task() -> Prompt { prompt { task "fix the build" } }
"#;

#[test]
fn classify_and_choose_confidence() {
    let r = run(r#"
test "classify: exp of the label's tokens" {
  eval.script_model([{ text: "\"bug\"", tokens: [
    { token: "\"", logprob: -0.5, top: [] },
    { token: "bu", logprob: -0.1, top: [] },
    { token: "g", logprob: -0.2, top: [] },
    { token: "\"", logprob: -0.7, top: [] },
  ] }])
  let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
  assert_eq(c.confidence, math.exp(-0.1 + -0.2))
}

test "classify: a token across the quote counts" {
  eval.script_model([{ text: "\"bug\"", tokens: [
    { token: "\"b", logprob: -0.25, top: [] },
    { token: "ug\"", logprob: -0.5, top: [] },
  ] }])
  let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
  assert_eq(c.confidence, math.exp(-0.25 + -0.5))
}

test "classify: a bare word" {
  eval.script_model([{ text: " feature\n", tokens: [
    { token: " feat", logprob: -0.3, top: [] },
    { token: "ure", logprob: -0.4, top: [] },
    { token: "\n", logprob: -2.0, top: [] },
  ] }])
  let c = model.classify::<Kind>("add a flag", opts: { sampling: { logprobs: 1 } })
  assert_eq(c.confidence, math.exp(-0.3 + -0.4))
}

test "classify: inside a code fence, offsets in the raw reply" {
  eval.script_model([{ text: "\n```json\n\"bug\"\n```\n", tokens: [
    { token: "\n```json\n\"", logprob: -1.0, top: [] },
    { token: "bu", logprob: -0.1, top: [] },
    { token: "g", logprob: -0.2, top: [] },
    { token: "\"\n```\n", logprob: -1.5, top: [] },
  ] }])
  let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
  assert_eq(c.confidence, math.exp(-0.1 + -0.2))
}

test "classify: an escaped label has none" {
  eval.script_model([{ text: "\"b\\u0075g\"", tokens: [
    { token: "\"", logprob: -0.1, top: [] },
    { token: "b\\u0075g", logprob: -0.1, top: [] },
    { token: "\"", logprob: -0.1, top: [] },
  ] }])
  let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
  assert(maybe.is_none(c.confidence), "an escape is not the label's spelling")
}

test "classify: no tokens give none" {
  eval.script_model([{ text: "\"bug\"" }])
  let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
  assert(maybe.is_none(c.confidence), "no tokens")
}

test "classify: without logprobs, none is asked for" {
  eval.script_model([{ text: "\"bug\"", tokens: [
    { token: "\"bug\"", logprob: -0.1, top: [] },
  ] }])
  let c = model.classify::<Kind>("it crashes")
  assert(maybe.is_none(c.confidence), "opt-in")
}

test "choose: exp of the option's tokens" {
  eval.script_model([{ text: "\"no\"", tokens: [
    { token: "\"", logprob: -0.5, top: [] },
    { token: "n", logprob: -0.125, top: [] },
    { token: "o", logprob: -0.25, top: [] },
    { token: "\"", logprob: -0.5, top: [] },
  ] }])
  let c = model.choose("ship it?", ["yes", "no"], opts: { sampling: { logprobs: 2 } })
  assert_eq(c.index, 1)
  assert_eq(c.confidence, math.exp(-0.125 + -0.25))
}

test "choose: without tokens, none" {
  eval.script_model([{ text: "\"no\"" }])
  let c = model.choose("ship it?", ["yes", "no"], opts: { sampling: { logprobs: 1 } })
  assert(maybe.is_none(c.confidence), "no tokens")
}
"#);
    for t in &r.tests {
        passes(&r, &t.name);
    }
    assert_eq!(r.passed, 9, "{}", r.to_json());
}

#[test]
fn generate_rated() {
    let r = run(r#"
test "rated: the mean over the reply that validated, usage over every attempt" {
  eval.script_model([
    { text: "not json", tokens: [{ token: "not json", logprob: -9.0, top: [] }],
      usage: { input: 3, output: 1 } },
    { text: "\{\"file\":\"a\"\}",
      tokens: [
        { token: "\{\"file\":", logprob: -0.25, top: [] },
        { token: "\"a\"\}", logprob: -0.75, top: [] },
      ],
      usage: { input: 10, output: 5, cost: $0.01 } },
  ])
  let r = model.generate_rated::<Fix>(task(), opts: { model: "local:a" })
  assert_eq(r.attempts, 2)
  assert_eq(r.confidence, math.exp((-0.25 + -0.75) / 2.0))
  assert_eq(r.usage.prompt_tokens, 13)
  assert_eq(r.usage.completion_tokens, 6)
  assert_eq(r.usage.cost, $0.01)
  assert_eq(r.model, "local:a")
  assert_eq(trust(r.value, because: "scripted").file, "a")
}

test "rated: a unit-only enum has the label's confidence" {
  eval.script_model([{ text: "\"bug\"", tokens: [
    { token: "\"", logprob: -0.5, top: [] },
    { token: "bug", logprob: -0.1, top: [] },
    { token: "\"", logprob: -0.5, top: [] },
  ] }])
  let r = model.generate_rated::<Kind>(task())
  assert_eq(r.confidence, math.exp(-0.1))
}

test "rated: without tokens, none" {
  eval.script_model([{ text: "\{\"file\":\"a\"\}" }])
  let r = model.generate_rated::<Fix>(task())
  assert(maybe.is_none(r.confidence), "no tokens")
  assert_eq(r.attempts, 1)
}

test "rated: a mismatch after the repairs" {
  eval.script_model([{ text: "no" }, { text: "still no" }])
  let _ = model.generate_rated::<Fix>(task(), opts: { repairs: 1 })
}
"#);
    passes(
        &r,
        "rated: the mean over the reply that validated, usage over every attempt",
    );
    passes(&r, "rated: a unit-only enum has the label's confidence");
    passes(&r, "rated: without tokens, none");
    fails(&r, "rated: a mismatch after the repairs", "SchemaMismatch");
}

/// The cascade's outcomes and escalation, as Ratio tests.
const OUTCOMES: &str = r#"
test "below the threshold, the next tier" {
  eval.script_model([fix("a", -2.0), fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
  assert(c.accepted, "accepted")
  assert_eq(c.tier, 1)
  assert(c.stopped == CascadeStop.accepted, "stopped: accepted")
  assert_eq(c.confidence, math.exp(-0.1))
  assert_eq(list.map(c.attempts, |a| a.accepted), [false, true])
  assert_eq(list.map(c.attempts, |a| a.model), ["local:a", "local:b"])
  assert_eq(trust(c.value, because: "scripted").file, "b")
}

test "a schema mismatch after the repairs escalates" {
  eval.script_model([{ text: "not json" }, fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5,
    opts: { repairs: 0 })
  assert(c.accepted, "accepted")
  assert_eq(c.tier, 1)
  assert_eq(list.map(c.attempts, |a| maybe.is_some(a.error)), [true, false])
}

test "a model failure escalates" {
  eval.script_model([{ error: ModelFailed }, fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
  assert_eq(c.tier, 1)
}

test "the attempt's own timeout escalates" {
  eval.script_model([{ error: Timeout }, fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
  assert_eq(c.tier, 1)
}

test "an enclosing timeout does not escalate" {
  eval.script_model([fix("a", -0.1), fix("b", -0.1)])
  let _ = timeout(1ms, || model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"],
    min_confidence: 0.5))
}

test "a rejected candidate beats a later failure" {
  eval.script_model([fix("a", -2.0), { error: ModelFailed }])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
  assert(not c.accepted, "not accepted")
  assert_eq(c.tier, 0)
  assert(c.stopped == CascadeStop.exhausted, "stopped: exhausted")
  assert_eq(trust(c.value, because: "scripted").file, "a")
}

test "every tier failing raises the last tier's error" {
  eval.script_model([{ error: ModelFailed }, { error: Timeout }])
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
}

test "unsupported propagates" {
  eval.script_model([{ error: Unsupported }, fix("b", -0.1)])
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
}

test "a reply without a confidence fails the threshold" {
  eval.script_model([{ text: "\{\"file\":\"a\"\}" }, fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
  assert_eq(c.tier, 1)
}

test "accept decides, without a threshold" {
  eval.script_model([fix("a", -0.1), fix("b", -3.0)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"],
    accept: |r| trust(r.value, because: "scripted").file == "b")
  assert(c.accepted, "accepted")
  assert_eq(c.tier, 1)
}

test "accept is not asked below the threshold" {
  eval.script_model([fix("a", -3.0), fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5,
    accept: |r| {
      assert(trust(r.value, because: "scripted").file == "b", "asked about a")
      true
    })
  assert_eq(c.tier, 1)
}

test "accept's error propagates" {
  eval.script_model([fix("a", -0.1), fix("b", -0.1)])
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"],
    accept: |r| {
      assert(false, "boom")
      true
    })
}

test "carry frames the rejected reply for the next tier" {
  eval.script_model([
    fix("a", -2.0),
    { when: "an earlier attempt (rejected)", text: "\{\"file\":\"b\"\}" },
  ])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"],
    accept: |r| trust(r.value, because: "scripted").file == "b", carry: true)
  assert(c.accepted, "accepted")
}

test "without carry the next tier sees only the prompt" {
  eval.script_model([
    fix("a", -2.0),
    { when: "an earlier attempt (rejected)", text: "\{\"file\":\"b\"\}" },
    fix("c", -0.1),
  ])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"],
    accept: |r| trust(r.value, because: "scripted").file != "a")
  assert_eq(trust(c.value, because: "scripted").file, "c")
}

test "a labelled prompt to a hosted tier is denied after the first rejection" {
  eval.script_model([{ text: "s3cret", secret: true }, fix("a", -2.0), fix("b", -0.1)])
  let s = model.generate(prompt { task "a secret" }, opts: { model: "local:x" })
  let _ = model.cascade::<Fix>(prompt { task "fix it"; data s as "secret" },
    tiers: ["local:a", "hosted"], min_confidence: 0.5)
}

test "min_confidence outside 0 to 1 is invalid" {
  eval.script_model([fix("a", -0.1)])
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a"], min_confidence: 1.5)
}

test "no tiers is invalid" {
  let _ = model.cascade::<Fix>(task(), tiers: [], min_confidence: 0.5)
}

test "a steps cap is invalid in a cascade's budget" {
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a"], min_confidence: 0.5,
    budget: { steps: 10 })
}
"#;

#[test]
fn cascade_outcomes_and_escalation() {
    let r = run(OUTCOMES);
    for name in [
        "below the threshold, the next tier",
        "a schema mismatch after the repairs escalates",
        "a model failure escalates",
        "the attempt's own timeout escalates",
        "a rejected candidate beats a later failure",
        "a reply without a confidence fails the threshold",
        "accept decides, without a threshold",
        "accept is not asked below the threshold",
        "carry frames the rejected reply for the next tier",
        "without carry the next tier sees only the prompt",
    ] {
        passes(&r, name);
    }
    fails(&r, "an enclosing timeout does not escalate", "Timeout");
    fails(
        &r,
        "every tier failing raises the last tier's error",
        "Timeout",
    );
    fails(&r, "unsupported propagates", "Unsupported");
    fails(&r, "accept's error propagates", "Assertion");
    fails(
        &r,
        "a labelled prompt to a hosted tier is denied after the first rejection",
        "Denied",
    );
    fails(&r, "min_confidence outside 0 to 1 is invalid", "Invalid");
    fails(&r, "no tiers is invalid", "Invalid");
    fails(
        &r,
        "a steps cap is invalid in a cascade's budget",
        "Invalid",
    );
}

#[test]
fn cascade_budget_node() {
    let r = run(r#"
test "the node stops the cascade after a candidate" {
  eval.script_model([fix("a", -2.0), fix("b", -0.1)])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5,
    budget: { model_calls: 1 })
  assert(not c.accepted, "not accepted")
  assert(c.stopped == CascadeStop.budget, "stopped: budget")
  assert_eq(c.tier, 0)
  assert_eq(list.map(c.attempts, |a| maybe.is_some(a.error)), [false, true])
}

test "the node refusing the first attempt raises Budget, catchably" {
  eval.script_model([fix("a", -0.1)])
  let r = result::<Cascaded<Fix>>(|| model.cascade::<Fix>(task(), tiers: ["local:a"], min_confidence: 0.5,
    budget: { model_calls: 0 }))
  let refused = match r {
    Ok { .. } => false,
    Err { error } => error.kind == Budget { which: model_calls },
  }
  assert(refused, "refused by the node's model_calls")
}

test "the node refusing the first attempt, uncaught" {
  eval.script_model([fix("a", -0.1)])
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a"], min_confidence: 0.5,
    budget: { model_calls: 0 })
}

test "a frame's budget propagates through the cascade" {
  eval.script_model([fix("a", -2.0), fix("b", -0.1)])
  with { budget: { model_calls: 1 } } {
    let _ = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5)
  }
}

test "the node and the frame both exhausted: the frame's refusal" {
  eval.script_model([fix("a", -2.0), fix("b", -0.1)])
  with { budget: { model_calls: 1 } } {
    let _ = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5,
      budget: { model_calls: 1 })
  }
}

test "a tokens cap the node can cover" {
  eval.script_model([
    { text: "\{\"file\":\"a\"\}", usage: { input: 10, output: 5 } },
    { text: "\{\"file\":\"b\"\}", usage: { input: 10, output: 5 } },
  ])
  let c = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"],
    accept: |r| trust(r.value, because: "scripted").file == "b", budget: { tokens: 100000 })
  assert(c.accepted, "accepted")
  assert_eq(list.map(c.attempts, |a| a.usage.prompt_tokens + a.usage.completion_tokens),
    [15, 15])
}
"#);
    passes(&r, "the node stops the cascade after a candidate");
    passes(
        &r,
        "the node refusing the first attempt raises Budget, catchably",
    );
    fails(
        &r,
        "the node refusing the first attempt, uncaught",
        "Budget",
    );
    fails(
        &r,
        "a frame's budget propagates through the cascade",
        "Budget",
    );
    // Not `stopped: budget`: the frame's `Budget` leaves the `with` block.
    fails(
        &r,
        "the node and the frame both exhausted: the frame's refusal",
        "Budget",
    );
    passes(&r, "a tokens cap the node can cover");
}

#[test]
fn the_cap_event_is_on_the_tape() {
    let r = run_opts(
        r#"
test "budget" {
  eval.script_model([fix("a", -2.0), fix("b", -0.1)])
  let _ = model.cascade::<Fix>(task(), tiers: ["local:a", "local:b"], min_confidence: 0.5,
    budget: { model_calls: 1, cost: $1 })
}
"#,
        &TestOptions {
            keep_tapes: true,
            ..TestOptions::default()
        },
    );
    passes(&r, "budget");
    let tape = outcome(&r, "budget").tape.clone().expect("a tape");
    assert!(tape.starts_with("{\"tape\":5,"), "{tape}");
    let cap = tape
        .lines()
        .find(|l| l.contains("\"ev\":\"cap\""))
        .unwrap_or_else(|| panic!("no cap event in {tape}"));
    assert!(cap.contains("\"model_calls\":1"), "{cap}");
    assert!(cap.contains("\"cost\":1000000"), "{cap}");
    assert!(cap.contains("\"steps\":null"), "{cap}");
    let node = cap
        .split("\"node\":\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("a node name");
    // Both attempts are admitted against the node; the second is refused by it.
    let named = tape
        .lines()
        .filter(|l| l.contains(&format!("\"frame\":\"{node}\"")))
        .count();
    assert_eq!(named, 2, "{tape}");
    assert!(
        tape.lines()
            .any(|l| l.contains("\"ev\":\"refuse\"") && l.contains("\"by\":\"cap\"")),
        "{tape}"
    );
}

// ---- the tape, on a scripted host ----

fn card(name: &str) -> ModelCard {
    ModelCard {
        name: Arc::from(name),
        location: Location::Local,
        card: Card {
            max_output: Some(100),
            window: Some(10_000),
            prices: Some(Prices {
                input: 1_000_000,
                output: 1_000_000,
            }),
            local: true,
            ..Card::default()
        },
    }
}

fn tokens(text: &str, lp: f64) -> Vec<TokenLogprob> {
    let mid = text.len() / 2;
    vec![
        TokenLogprob {
            token: text[..mid].to_owned(),
            logprob: lp,
            top: Vec::new(),
        },
        TokenLogprob {
            token: text[mid..].to_owned(),
            logprob: lp,
            top: Vec::new(),
        },
    ]
}

fn scripted(text: &str, lp: Option<f64>, input: u64, output: u64) -> Scripted {
    let mut s = Scripted::text(text, Labels::NONE);
    s.tokens = lp.map(|lp| tokens(text, lp));
    s.usage = Some(Usage {
        input_tokens: input,
        output_tokens: output,
        cost: 0,
    });
    s
}

fn scripted_host() -> Arc<ScriptedHost> {
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("local:a")).card(card("local:b"));
    h.script(scripted("{\"file\":\"a\"}", Some(-2.0), 40, 7))
        .script(scripted("{\"file\":\"b\"}", Some(-0.1), 41, 9));
    h
}

const MAIN: &str = r#"
type Fix = { file: Str }

fn main() -> Cascaded<Fix> {
  model.cascade::<Fix>(prompt { task "fix the build" }, tiers: ["local:a", "local:b"],
    min_confidence: 0.5, budget: { tokens: 5000, model_calls: 4 })
}
"#;

fn start(
    p: &Arc<Prepared>,
    h: Arc<dyn Host>,
    s: &ratio_eval::frame::Session,
) -> ratio_eval::Evaluation {
    let entry = p.find("main.ratio", "main").expect("a main");
    ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        s,
        h,
    )
    .expect("starts")
}

fn record(p: &Arc<Prepared>) -> (Finished, String) {
    let inner = scripted_host();
    inner.load(p);
    let session = inner.session();
    let opts = RecordOptions::new([7; 32]).expect("a key");
    let tape = Arc::new(TapeHost::record(Arc::clone(&inner) as Arc<dyn Host>, opts));
    let eval = start(p, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = ratio_eval::block_on(eval);
    (f, tape.tape())
}

fn replay(p: &Arc<Prepared>, text: &str) -> Result<Finished, String> {
    let inner = scripted_host();
    inner.load(p);
    let session = inner.session();
    let tape = Arc::new(
        TapeHost::replay(
            Arc::clone(&inner) as Arc<dyn Host>,
            text,
            ReplayOptions::default(),
        )
        .map_err(|e| e.to_string())?,
    );
    let eval = start(p, Arc::clone(&tape) as Arc<dyn Host>, &session)
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    Ok(ratio_eval::block_on(eval))
}

/// Why a replay was refused: at load, or (the tape checked against itself when the turn
/// starts) as a `Replay` error.
fn refused(p: &Prepared, r: Result<Finished, String>) -> String {
    match r {
        Err(e) => e,
        Ok(f) => {
            let s = shown(p, &f);
            assert!(s.starts_with("raise Replay"), "{s}");
            s
        }
    }
}

fn shown(p: &Prepared, f: &Finished) -> String {
    match &f.outcome {
        Outcome::Returned(v) => ratio_eval::to_json_text(p, v),
        Outcome::Raised(e) => format!("raise {} {}", e.kind(p), e.message().unwrap_or_default()),
    }
}

/// The `n` of `"key":n` in `line`.
fn number(line: &str, key: &str) -> u64 {
    let at = line
        .find(&format!("\"{key}\":"))
        .unwrap_or_else(|| panic!("no {key} in {line}"));
    line[at + key.len() + 3..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap()
}

#[test]
fn replay_is_exact_and_the_node_is_checked() {
    let p = support::prepared(MAIN);
    let (f, tape) = record(&p);
    let got = shown(&p, &f);
    assert!(got.contains("\"accepted\":true"), "{got}");
    assert!(got.contains("\"tier\":1"), "{got}");
    // Σ attempts[].usage is what the node spent: every completion admitted against it.
    let cap = tape
        .lines()
        .find(|l| l.contains("\"ev\":\"cap\""))
        .expect("a cap event");
    let node = cap
        .split("\"node\":\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .unwrap()
        .to_owned();
    let keys: Vec<String> = tape
        .lines()
        .filter(|l| l.contains("\"ev\":\"admit\"") && l.contains(&format!("\"frame\":\"{node}\"")))
        .map(|l| {
            l.split("\"key\":\"")
                .nth(1)
                .and_then(|s| s.split('"').next())
                .unwrap()
                .to_owned()
        })
        .collect();
    assert_eq!(keys.len(), 2, "{tape}");
    let spent: u64 = tape
        .lines()
        .filter(|l| {
            l.contains("\"ev\":\"complete\"")
                && keys.iter().any(|k| l.contains(&format!("\"key\":\"{k}\"")))
        })
        .map(|l| number(l.split("\"actual\":").nth(1).unwrap(), "tokens"))
        .sum();
    assert_eq!(spent, 40 + 7 + 41 + 9);
    assert!(got.contains("\"prompt_tokens\":40"), "{got}");
    assert!(got.contains("\"completion_tokens\":9"), "{got}");
    // Replay reproduces the result exactly.
    let again = replay(&p, &tape).expect("loads");
    assert_eq!(shown(&p, &again), got);
    // A cap changed so that the recorded admissions still follow: the program's own `budget`
    // differs from the tape's, and replay diverges.
    let loose = tape.replace("\"tokens\":5000", "\"tokens\":5001");
    assert_ne!(loose, tape);
    let r = replay(&p, &loose).expect("still loads");
    assert!(
        shown(&p, &r).starts_with("raise Replay"),
        "{}",
        shown(&p, &r)
    );
    // The attempts admitted in the frame instead of the node: the node's caps would be lifted.
    let in_frame = tape.replace(&format!("\"frame\":\"{node}\""), "\"frame\":\"turn\"");
    assert_ne!(in_frame, tape);
    let moved = shown(&p, &replay(&p, &in_frame).expect("loads"));
    assert!(moved.starts_with("raise Replay"), "{moved}");
    // A rated entry whose recorded model is not what the replaying host resolves: diverges.
    let other = tape.replace(
        "\"model\":[\"s\",\"local:b\"]",
        "\"model\":[\"s\",\"local:z\"]",
    );
    assert_ne!(other, tape);
    let renamed = shown(&p, &replay(&p, &other).expect("loads"));
    assert!(renamed.starts_with("raise Replay"), "{renamed}");
    // A cap tightened below what was admitted: refused when the tape loads.
    let tight = tape.replace("\"tokens\":5000", "\"tokens\":10");
    let e = refused(&p, replay(&p, &tight));
    assert!(
        e.contains("not coverable") || e.contains("does not follow"),
        "{e}"
    );
    // A cap event with a steps cap is malformed.
    let steps_cap = cap.replace("\"steps\":null", "\"steps\":5");
    assert_ne!(steps_cap, cap);
    let e = refused(&p, replay(&p, &tape.replace(cap, &steps_cap)));
    assert!(e.contains("malformed"), "{e}");
    // A refusal recorded as the node's own when an ancestor gave it, or the other way round.
    let refuse = tape.lines().find(|l| l.contains("\"ev\":\"refuse\""));
    assert!(refuse.is_none(), "nothing is refused here: {tape}");
}

#[test]
fn a_taped_token_list_is_bounded_on_load() {
    let p = support::prepared(MAIN);
    let (_, tape) = record(&p);
    // A log probability above 0 (the bits of 0.5).
    let above = tape.replacen(
        &format!("{:016x}", (-2.0f64).to_bits()),
        &format!("{:016x}", 0.5f64.to_bits()),
        1,
    );
    assert_ne!(above, tape);
    let e = refused(&p, replay(&p, &above));
    assert!(e.contains("above 0"), "{e}");
    let nan = tape.replacen(
        &format!("{:016x}", (-2.0f64).to_bits()),
        &format!("{:016x}", f64::NAN.to_bits()),
        1,
    );
    let e = refused(&p, replay(&p, &nan));
    assert!(e.contains("not finite"), "{e}");
}

#[test]
fn a_missing_token_warning_is_made_once_per_site() {
    let p = support::prepared(
        r#"
enum Kind { bug, feature }

fn main() -> Int {
  var n = 0
  for _ in [1, 2, 3] {
    let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
    if maybe.is_none(c.confidence) {
      n = n + 1
    }
  }
  n
}
"#,
    );
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("default"));
    for _ in 0..3 {
        h.reply("\"bug\"", Labels::NONE);
    }
    h.load(&p);
    let session = h.session();
    let f = ratio_eval::block_on(start(&p, Arc::clone(&h) as Arc<dyn Host>, &session));
    assert_eq!(shown(&p, &f), "3");
    let warnings: Vec<_> = h
        .events()
        .into_iter()
        .filter(|e| &*e.builtin == "log.warn")
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let _ = Value::unit();
}

#[test]
fn tokens_that_do_not_spell_the_reply_give_none() {
    let p = support::prepared(
        r#"
enum Kind { bug, feature }

fn main() -> Bool {
  let c = model.classify::<Kind>("it crashes", opts: { sampling: { logprobs: 1 } })
  maybe.is_none(c.confidence)
}
"#,
    );
    let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
    h.card(card("default"));
    let mut s = Scripted::text("\"bug\"", Labels::NONE);
    s.tokens = Some(vec![TokenLogprob {
        token: "\"bag\"".to_owned(),
        logprob: -0.1,
        top: Vec::new(),
    }]);
    h.script(s);
    h.load(&p);
    let session = h.session();
    let f = ratio_eval::block_on(start(&p, Arc::clone(&h) as Arc<dyn Host>, &session));
    assert_eq!(shown(&p, &f), "true");
    assert_eq!(
        h.events()
            .iter()
            .filter(|e| &*e.builtin == "log.warn")
            .count(),
        1
    );
}

/// `main(s)` on a fresh scripted host with `replies`, recorded; and its replay.
fn record_main(
    p: &Arc<Prepared>,
    args: Vec<Value>,
    replies: &[Scripted],
) -> (Finished, String, Result<Finished, String>) {
    let make = || {
        let h = Arc::new(ScriptedHost::new("turn", Scope::session()));
        for m in ["local:a", "local:b", "local:c", "local:d", "default"] {
            h.card(card(m));
        }
        for r in replies {
            h.script(r.clone());
        }
        h.load(p);
        h
    };
    let entry = p.find("main.ratio", "main").expect("a main");
    let inner = make();
    let session = inner.session();
    let opts = RecordOptions::new([7; 32]).expect("a key");
    let tape = Arc::new(TapeHost::record(Arc::clone(&inner) as Arc<dyn Host>, opts));
    let eval = ratio_eval::evaluate_with(
        Arc::clone(p),
        entry,
        args.clone(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&tape) as Arc<dyn Host>,
    )
    .expect("starts")
    .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
    let f = ratio_eval::block_on(eval);
    let text = tape.tape();
    let again = (|| {
        let inner = make();
        let session = inner.session();
        let tape = Arc::new(
            TapeHost::replay(
                Arc::clone(&inner) as Arc<dyn Host>,
                &text,
                ReplayOptions {
                    permute: Some(3),
                    ..ReplayOptions::default()
                },
            )
            .map_err(|e| e.to_string())?,
        );
        let eval = ratio_eval::evaluate_with(
            Arc::clone(p),
            entry,
            args,
            Limits::default(),
            CancelToken::new(),
            &session,
            Arc::clone(&tape) as Arc<dyn Host>,
        )
        .map_err(|e| format!("{e:?}"))?
        .with_tape(Arc::clone(&tape) as Arc<dyn Tape>);
        Ok(ratio_eval::block_on(eval))
    })();
    (f, text, again)
}

#[test]
fn the_result_carries_the_prompts_labels() {
    let p = support::prepared(
        r#"
type Fix = { file: Str }

fn main(s: Str) -> [Int] {
  let c = model.cascade::<Fix>(prompt { task "fix it"; data s as "log" },
    tiers: ["local:a", "local:b"], min_confidence: 0.5)
  [c.tier, if c.accepted { 1 } else { 0 }]
}
"#,
    );
    let replies = [
        scripted("{\"file\":\"a\"}", Some(-2.0), 1, 1),
        scripted("{\"file\":\"b\"}", Some(-0.1), 1, 1),
    ];
    let (f, _, again) = record_main(&p, vec![support::secret("a log")], &replies);
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{}", shown(&p, &f));
    };
    // What the cascade decided from a secret prompt is secret: its tier and `accepted`.
    let items = v.elements().unwrap_or_default();
    assert_eq!(items.len(), 2, "{v:?}");
    assert!(
        items.iter().all(|x| x.labels().contains(support::SECRET)),
        "{v:?}"
    );
    assert_eq!(shown(&p, &again.expect("replays")), shown(&p, &f));
}

/// A small generator (xorshift), so the property test needs no crate.
struct Gen(u64);

impl Gen {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// Acceptance (design MR-3): over random replies, token lists and caps, a cascade never spends
/// more than its node's caps or its frame's, and its replay reproduces its result exactly.
#[test]
fn a_cascade_never_spends_past_a_cap_and_replays_exactly() {
    let mut g = Gen(0x9e37_79b9_7f4a_7c15);
    for case in 0..48 {
        let tiers = 1 + g.below(4);
        let node_calls = g.below(4);
        let node_tokens = 200 + g.below(800);
        let frame_calls = 1 + g.below(6);
        let names: Vec<String> = (0..tiers)
            .map(|i| {
                format!(
                    "\"local:{}\"",
                    ["a", "b", "c", "d"][usize::try_from(i).unwrap()]
                )
            })
            .collect();
        let source = format!(
            r#"
type Fix = {{ file: Str }}

fn main() -> Cascaded<Fix> {{
  with {{ budget: {{ model_calls: {frame_calls} }} }} {{
    model.cascade::<Fix>(prompt {{ task "fix it" }}, tiers: [{}], min_confidence: 0.5,
      opts: {{ repairs: 1 }}, budget: {{ model_calls: {node_calls}, tokens: {node_tokens} }})
  }}
}}
"#,
            names.join(", ")
        );
        let p = support::prepared(&source);
        let replies: Vec<Scripted> = (0..tiers * 2)
            .map(|_| match g.below(5) {
                0 => Scripted::text("not json", Labels::NONE),
                1 => {
                    let mut s = Scripted::text("x", Labels::NONE);
                    s.answer = Err(ratio_eval::host::HostError::ModelFailed {
                        message: ratio_eval::host::Labelled::plain("down".to_owned()),
                    });
                    s
                }
                2 => scripted("{\"file\":\"a\"}", None, 0, 3),
                _ => {
                    #[allow(clippy::cast_precision_loss, reason = "a small number")]
                    let lp = -(g.below(30) as f64) / 10.0;
                    let mut s = scripted("{\"file\":\"z\"}", Some(lp), 0, 4);
                    s.usage = None;
                    s
                }
            })
            .collect();
        let (f, tape, again) = record_main(&p, Vec::new(), &replies);
        let again = again.unwrap_or_else(|e| panic!("case {case}: {e}\n{tape}"));
        assert_eq!(shown(&p, &again), shown(&p, &f), "case {case}\n{tape}");
        // What was admitted against the node, and what its completions charged.
        let node = tape
            .lines()
            .find(|l| l.contains("\"ev\":\"cap\""))
            .and_then(|l| l.split("\"node\":\"").nth(1))
            .and_then(|s| s.split('"').next())
            .map(str::to_owned);
        let admitted: Vec<String> = tape
            .lines()
            .filter(|l| l.contains("\"ev\":\"admit\""))
            .filter_map(|l| l.split("\"key\":\"").nth(1))
            .filter_map(|s| s.split('"').next())
            .map(str::to_owned)
            .collect();
        let on_node: Vec<&String> = admitted
            .iter()
            .filter(|k| {
                node.as_ref().is_some_and(|n| {
                    tape.lines().any(|l| {
                        l.contains("\"ev\":\"admit\"")
                            && l.contains(&format!("\"key\":\"{k}\""))
                            && l.contains(&format!("\"frame\":\"{n}\""))
                    })
                })
            })
            .collect();
        // A failed call is charged what it used (nothing): count what completions charged.
        let charged = |keys: &[&String], what: &str| -> u64 {
            tape.lines()
                .filter(|l| {
                    l.contains("\"ev\":\"complete\"")
                        && keys.iter().any(|k| l.contains(&format!("\"key\":\"{k}\"")))
                })
                .map(|l| number(l.split("\"actual\":").nth(1).unwrap(), what))
                .sum()
        };
        let all: Vec<&String> = admitted.iter().collect();
        assert!(
            charged(&on_node, "model_calls") <= node_calls,
            "case {case}\n{tape}"
        );
        assert!(
            charged(&all, "model_calls") <= frame_calls,
            "case {case}\n{tape}"
        );
        let spent = charged(&on_node, "tokens");
        assert!(spent <= node_tokens, "case {case}: {spent}\n{tape}");
    }
}
