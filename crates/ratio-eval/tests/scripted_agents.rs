//! Scripted typed subagents in `ratio test` (issue #144). Every check has a counter-proof: a
//! program that asks twice, in another order, or with another tier or schema, whose test
//! fails.

mod support;

use ratio_eval::testing::{self, TestOptions, TestOutcome, TestReport};

fn run_with(source: &str, opts: &TestOptions) -> TestReport {
    let loaded = support::load_files(&[("main.ratio", source)]);
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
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
    let program = ratio_ir::lower_tests(&loaded, &checked).expect("lowers");
    testing::run(&program, "user:app", opts).expect("runs")
}

fn run(source: &str) -> TestReport {
    run_with(source, &TestOptions::default())
}

fn passes(r: &TestReport, name: &str) {
    let t = r.tests.iter().find(|t| t.name == name).expect(name);
    assert_eq!(t.outcome, TestOutcome::Passed, "{name}: {}", r.to_json());
}

fn fails(r: &TestReport, name: &str, kind: &str) -> String {
    let t = r.tests.iter().find(|t| t.name == name).expect(name);
    assert_ne!(t.outcome, TestOutcome::Passed, "{name}: {}", r.to_json());
    assert_eq!(t.kind.as_deref(), Some(kind), "{name}: {}", r.to_json());
    t.message.clone().unwrap_or_default()
}

const HEADER: &str = r#"
type Verdict = { ok: Bool, note: Str }
type Other = { ok: Bool, note: Str, extra?: Str }

// The program under test: `variant` turns it into a wrong one.
fn review(variant: Str) -> Bool {
  let tier: Tier = if variant == "tier" { basic } else { strong }
  let opts: SpawnOpts = { title: "runtime", tier, tags: ["phase:inspect"] }
  if variant == "schema" {
    let other = agents.delegate_as::<Other>("Inspect the runtime", opts: opts)
    return trust(other.ok, "a test")
  }
  let first = agents.delegate_as::<Verdict>("Inspect the runtime", opts: opts)
  if variant == "twice" {
    let _ = agents.delegate_as::<Verdict>("Inspect the runtime", opts: opts)
  }
  trust(first.ok, "a test")
}

fn replies() -> [ScriptedAgentReply] {
  [
    { label: "runtime", json: json.encode({ ok: true, note: "fine" }) },
    { label: "runtime", json: json.encode({ ok: true, note: "fine" }) },
  ]
}

fn check_calls(calls: [AgentCall]) -> () {
  assert(calls.len() == 1, "asked once")
  assert(calls[0].order == 0, "first call")
  assert(calls[0].label == "runtime", "label")
  assert(calls[0].group == "inspect", "group")
  assert(calls[0].brief == "Inspect the runtime", "brief")
  assert(calls[0].tier == strong, "model tier")
  assert(calls[0].tags == ["phase:inspect"], "tags")
  assert(calls[0].repairs == 2, "repairs")
  assert(calls[0].attempts == 1, "one submission")
  assert(json.get(calls[0].schema, "/properties/note") != none, "the schema has a note")
  assert(json.get(calls[0].schema, "/properties/extra") == none, "the schema is Verdict's")
}
"#;

#[test]
fn a_wrong_program_fails_each_check() {
    let r = run(&format!(
        r#"{HEADER}
test "right" {{
  eval.script_agent(replies())
  eval.expect(review("right"), "the report reaches the program")
  check_calls(eval.agent_calls())
}}
test "asks twice" {{
  eval.script_agent(replies())
  eval.expect(review("twice"), "the report reaches the program")
  check_calls(eval.agent_calls())
}}
test "another tier" {{
  eval.script_agent(replies())
  eval.expect(review("tier"), "the report reaches the program")
  check_calls(eval.agent_calls())
}}
test "another schema" {{
  eval.script_agent(replies())
  eval.expect(review("schema"), "the report reaches the program")
  check_calls(eval.agent_calls())
}}
"#
    ));
    passes(&r, "right");
    for (test, check) in [
        ("asks twice", "asked once"),
        ("another tier", "model tier"),
        ("another schema", "the schema is Verdict's"),
    ] {
        let m = fails(&r, test, "Assertion");
        assert!(m.contains(check), "{test}: {m}");
    }
}

#[test]
fn answers_go_by_label_or_in_order() {
    let r = run(r#"
fn ask(brief: Str, title: Str) -> Str {
  let opts: SpawnOpts = { title: title }
  let a = agents.delegate_as::<Str>(brief, opts: opts)
  trust(a, "a test")
}

#[test]
fn selected_context_stays_out_of_the_agent_call_projection() {
    let r = run(r#"
test "context is not exposed as report text" {
  eval.script_agent([{ json: json.encode("ok") }])
  let conv = context.main()
  context.append_user(conv, prompt { instruct "PRIVATE_PROJECTION_SENTINEL_6301" })
  let transcript = context.excerpt(conv, last_turns: 1)
  let opts: SpawnOpts = { context: SpawnContext.Excerpt { transcript } }
  let _ = agents.delegate_as::<Str>("inspect the excerpt", opts: opts)
  let projection = json.encode(eval.agent_calls()[0])
  assert(json.get(projection, "/context") == none, "agent call projection has no transcript field")
  assert(json.get(projection, "/brief_digest") != none, "projection keeps only its existing brief digest")
}
"#);
    passes(&r, "context is not exposed as report text");
    assert!(!r.to_json().contains("PRIVATE_PROJECTION_SENTINEL_6301"));
}

fn ask_both(first: Str, second: Str) -> () {
  assert_eq(ask(first, ""), "one")
  assert_eq(ask(second, ""), "two")
}

fn two() -> [ScriptedAgentReply] {
  [{ json: json.encode("one") }, { json: json.encode("two") }]
}

test "in order" {
  eval.script_agent(two())
  ask_both("a", "b")
  assert_eq([c.brief ?? "" for c in eval.agent_calls()], ["a", "b"])
}
test "another order" {
  eval.script_agent(two())
  ask_both("b", "a")
  assert_eq([c.brief ?? "" for c in eval.agent_calls()], ["a", "b"])
}

test "by label, whatever the order" {
  eval.script_agent([
    { label: "x", json: json.encode("ex") },
    { label: "y", json: json.encode("why") },
    { json: json.encode("rest") },
  ])
  assert_eq(ask("1", "y"), "why")
  assert_eq(ask("2", "z"), "rest")
  assert_eq(ask("3", "x"), "ex")
}

test "spawn and join separately" {
  eval.script_agent([{ json: json.encode("later") }])
  let task: Task<Str> = agents.spawn_as("brief")
  assert_eq(eval.agent_calls()[0].attempts, 0)
  assert_eq(trust(agents.join_as(task), "a test"), "later")
  assert_eq(eval.agent_calls()[0].attempts, 1)
}
"#);
    passes(&r, "in order");
    fails(&r, "another order", "Assertion");
    passes(&r, "by label, whatever the order");
    passes(&r, "spawn and join separately");
}

#[test]
fn a_report_is_checked_refused_or_left_unfinished() {
    let r = run(r#"
type Verdict = { ok: Bool }

fn ask(repairs: Int) -> () {
  let _ = agents.delegate_as::<Verdict>("brief", repairs: repairs)
}

test "an invalid report fails the schema check" {
  eval.script_agent([{ json: json.encode({ ok: "yes" }) }])
  ask(1)
}

test "an invalid report is repaired" {
  eval.script_agent([{ reports: [json.encode({ ok: "yes" }), json.encode({ ok: true })] }])
  ask(1)
  let call = eval.agent_calls()[0]
  assert_eq(call.attempts, 2)
  assert_eq(call.feedback.len(), 1)
  assert_eq(call.feedback[0], "/ok: the wrong kind of value")
}

test "a refusal" {
  eval.script_agent([{ refused: rule }])
  ask(1)
}

test "an unfinished agent" {
  eval.script_agent([{ unfinished: true }])
  ask(1)
}

test "a failed collection" {
  eval.script_agent([{ error: ModelFailed }])
  ask(1)
}

test "two endings are one too many" {
  eval.script_agent([{ json: json.encode(1), unfinished: true }])
}
"#);
    fails(
        &r,
        "an invalid report fails the schema check",
        "SchemaMismatch",
    );
    passes(&r, "an invalid report is repaired");
    fails(&r, "a refusal", "Denied");
    let unfinished = fails(&r, "an unfinished agent", "Timeout");
    assert!(unfinished.contains("step limit"), "{unfinished}");
    fails(&r, "a failed collection", "ModelFailed");
    fails(&r, "two endings are one too many", "Invalid");
}

#[test]
fn a_call_without_a_reply_fails_the_test_and_names_it() {
    let r = run(r#"
fn ask(title: Str) -> Bool {
  try {
    let _ = agents.delegate_as::<Str>("brief", opts: { title: title })
    true
  } catch error {
    false
  }
}

test "no script, and the program catches the error" {
  let _ = ask("lonely")
}

test "a second call" {
  eval.script_agent([{ json: json.encode("a") }])
  let _ = ask("first")
  let _ = ask("second")
}

test "in a branch only a label answers" {
  eval.script_agent([{ json: json.encode("a") }, { json: json.encode("b") }])
  let _ = par_map_settled(["p", "q"], |t| ask(t))
}

test "a secret never reaches the agent" {
  eval.script_model([{ text: "key", secret: true }])
  eval.script_agent([{ json: json.encode("a") }])
  let secret = model.generate(prompt { task "x" })
  let _ = agents.delegate_as::<Str>(secret)
}
"#);
    let none = fails(&r, "no script, and the program catches the error", "script");
    assert!(
        none.contains("lonely") && none.contains("sha256:") && none.contains("delegate_as"),
        "{none}"
    );
    let second = fails(&r, "a second call", "script");
    assert!(
        second.contains("call 1") && second.contains("second"),
        "{second}"
    );
    let branch = fails(&r, "in a branch only a label answers", "script");
    assert!(branch.contains("label"), "{branch}");
    fails(&r, "a secret never reaches the agent", "Denied");
}

#[test]
fn an_unused_reply_fails_a_strict_script() {
    let source = r#"
test "a spare submission" {
  eval.script_agent([{ reports: [json.encode("a"), json.encode("b")] }])
  let _ = agents.delegate_as::<Str>("brief")
}
"#;
    passes(&run(source), "a spare submission");
    let strict = TestOptions {
        strict_script: true,
        ..TestOptions::default()
    };
    fails(&run_with(source, &strict), "a spare submission", "script");
}

#[test]
fn a_long_brief_is_a_digest_and_reading_calls_is_top_level() {
    let r = run(r#"
fn reply() -> [ScriptedAgentReply] { [{ json: json.encode("a") }] }

fn ask() -> () {
  let _ = agents.delegate_as::<Str>("twelve bytes")
}

test "within the limit" {
  eval.script_agent(reply())
  ask()
  let call = eval.agent_calls(max_brief: 12)[0]
  assert_eq(call.brief, "twelve bytes")
  assert_eq(call.group, none)
  assert_eq(call.label, none)
  assert_eq(call.feedback.len(), 0)
}

test "over the limit" {
  eval.script_agent(reply())
  ask()
  let call = eval.agent_calls(max_brief: 11)[0]
  assert_eq(call.brief, none)
  assert(call.brief_digest.starts_with("sha256:"), call.brief_digest)
}

test "not in a branch" {
  let _ = par([|| eval.agent_calls()])
}
"#);
    passes(&r, "within the limit");
    passes(&r, "over the limit");
    let m = fails(&r, "not in a branch", "Invalid");
    assert!(m.contains("top level"), "{m}");
}
