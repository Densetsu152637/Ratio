//! Slice T: the test runner, the testing host and its script, the refusals of
//! the script built-ins outside tests, fixture and golden confinement, and the overlay's hashes.

mod support;

use std::sync::Arc;

use ratio_eval::frame::Scope;
use ratio_eval::host::Host;
use ratio_eval::scripted::ScriptedHost;
use ratio_eval::testing::{self, TestFiles, TestOptions, TestOutcome, TestReport};
use ratio_eval::{CancelToken, Limits, Outcome, Value};

/// The program of `files` lowered with its tests.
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

fn run_with(files: &[(&str, &str)], opts: &TestOptions) -> TestReport {
    testing::run(&test_program(files), "user:app", opts).expect("runs")
}

fn run(source: &str) -> TestReport {
    run_with(&[("main.ratio", source)], &TestOptions::default())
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

fn fails(r: &TestReport, name: &str, kind: &str) -> String {
    let t = outcome(r, name);
    assert_ne!(t.outcome, TestOutcome::Passed, "{name}: {}", r.to_json());
    assert_eq!(t.kind.as_deref(), Some(kind), "{name}: {}", r.to_json());
    t.message.clone().unwrap_or_default()
}

#[test]
fn tests_run_pass_and_fail() {
    let r = run(r#"
fn double(x: Int) -> Int { x * 2 }

test "doubles" {
  assert_eq(double(2), 4)
}

test "an expectation fails" {
  eval.expect(double(2) == 5, "two doubled is five")
}

test "an error escapes" {
  assert(false, "boom")
}
"#);
    passes(&r, "doubles");
    let m = fails(&r, "an expectation fails", "expectation");
    assert!(m.contains("two doubled is five"), "{m}");
    assert_eq!(outcome(&r, "an error escapes").outcome, TestOutcome::Error);
    assert_eq!(r.passed, 1);
    assert_eq!(r.failed, 2);
    assert!(outcome(&r, "an error escapes").site.is_some());
    // Module order, then source order.
    let names: Vec<&str> = r.tests.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["doubles", "an expectation fails", "an error escapes"]
    );
}

#[test]
fn when_order_and_the_fallback() {
    let r = run(r#"
test "when picks its reply, the rest go in order" {
  eval.script_model([
    { text: "first" },
    { when: "capital", text: "Paris" },
    { text: "second" },
  ])
  let a = model.generate(prompt { task "what is the capital of France?" })
  let b = model.generate(prompt { task "say something" })
  let c = model.generate(prompt { task "and again" })
  assert_eq(trust(a, "a test"), "Paris")
  assert_eq(trust(b, "a test"), "first")
  assert_eq(trust(c, "a test"), "second")
}

test "no scripted reply fails the test" {
  let _ = model.generate(prompt { task "unscripted" })
}
"#);
    passes(&r, "when picks its reply, the rest go in order");
    let m = fails(&r, "no scripted reply fails the test", "script");
    assert!(
        m.contains("no scripted reply") && m.contains("sha256:"),
        "{m}"
    );
}

#[test]
fn an_unscripted_tool_fails_the_test_and_scripted_ones_match_their_arguments() {
    let r = run(r#"
test "scripted reads" {
  eval.script_tool("read_file", [
    { when: json.encode({ path: "b.txt" }), ok: true, text: "B" },
    { ok: true, text: "any" },
  ])
  let any = tools.read_file("a.txt")
  let b = tools.read_file("b.txt")
  eval.expect(true, "read")
}

test "unscripted tool" {
  let _ = tools.read_file("x.txt")
}
"#);
    passes(&r, "scripted reads");
    let m = fails(&r, "unscripted tool", "script");
    assert!(m.contains("no scripted result for `read_file`"), "{m}");
}

#[test]
fn usage_tokens_secret_and_finish() {
    let r = run(r#"
test "usage counts" {
  eval.script_model([{ text: "abcd", usage: { input: 10, output: 5 } }])
  let _ = model.generate(prompt { task "x" })
}

test "tokens must concatenate" {
  eval.script_model([{ text: "abc", tokens: [{ token: "ab", logprob: -0.1, top: [] }] }])
}

test "a secret reply cannot reach a hosted model" {
  eval.script_model([{ text: "s3cret", secret: true }, { text: "never" }])
  let s = model.generate(prompt { task "a secret" })
  let _ = model.generate(prompt { data s as "secret" })
}
"#);
    passes(&r, "usage counts");
    assert_eq!(outcome(&r, "usage counts").tokens, 15);
    assert_eq!(outcome(&r, "usage counts").model_calls, 1);
    assert_eq!(
        outcome(&r, "tokens must concatenate").kind.as_deref(),
        Some("Invalid")
    );
    let t = outcome(&r, "a secret reply cannot reach a hosted model");
    assert_eq!(t.kind.as_deref(), Some("Denied"), "{}", r.to_json());
}

#[test]
fn samples_by_attempt_in_sample_order_under_every_seed() {
    let source = r#"
test "generate_n by attempt" {
  eval.script_model([
    { attempt: 2, text: "c" },
    { attempt: 0, text: "a" },
    { attempt: 1, text: "b" },
  ])
  let xs = model.generate_n(prompt { task "pick" }, 3)
  assert_eq(list.map(xs, |x| trust(x, "a test")), ["a", "b", "c"])
}

test "par under jitter replays" {
  eval.script_tool("read_file", [
    { when: json.encode({ path: "a" }), ok: true, text: "A" },
    { when: json.encode({ path: "b" }), ok: true, text: "B" },
  ])
  let pair = par { tools.read_file("a"); tools.read_file("b") }
  eval.expect(true, "both")
}

test "a script call in a branch is refused" {
  let pair = par { eval.script_model([]); 1 }
}
"#;
    for _ in 0..3 {
        let r = run(source);
        passes(&r, "generate_n by attempt");
        passes(&r, "par under jitter replays");
        assert_eq!(
            outcome(&r, "a script call in a branch is refused")
                .kind
                .as_deref(),
            Some("Invalid"),
            "{}",
            r.to_json()
        );
    }
}

#[test]
fn self_consistency_votes_on_exactly_the_sampled_replies() {
    let r = run(r#"
test "three samples" {
  eval.script_model([
    { sample: 0, text: "x" },
    { sample: 1, text: "y" },
    { sample: 2, text: "x" },
  ])
  let v = think.self_consistency(3, || model.generate(prompt { task "q" }), |a: Untrusted<Str>| a)
  eval.expect(trust(v.key, "a test") == "x" and v.failures == 0, "x by two of three")
}
"#);
    passes(&r, "three samples");
}

#[test]
fn reports_are_the_same_for_any_number_of_jobs() {
    let source = r#"
test "a" { eval.expect(1 + 1 == 2, "sum") }
test "b" {
  eval.script_model([{ text: "hi" }])
  let _ = model.generate(prompt { task "x" })
}
test "c" { eval.expect(false, "no") }
test "d" { assert(true) }
"#;
    let one = run_with(&[("main.ratio", source)], &TestOptions::default()).to_json();
    let four = run_with(
        &[("main.ratio", source)],
        &TestOptions {
            jobs: 4,
            ..TestOptions::default()
        },
    )
    .to_json();
    assert_eq!(one, four);
}

#[test]
fn a_test_in_a_non_entry_module_sees_its_private_items() {
    let r = run_with(
        &[
            (
                "main.ratio",
                "import \"lib.ratio\" as lib\npub fn main() -> Int { lib.twice(1) }\n",
            ),
            (
                "lib.ratio",
                "fn secret_helper() -> Int { 2 }\npub fn twice(x: Int) -> Int { x * secret_helper() }\ntest \"private\" { assert_eq(secret_helper(), 2) }\n",
            ),
        ],
        &TestOptions::default(),
    );
    passes(&r, "lib.ratio::private");
}

#[test]
fn the_overlay_changes_no_hash_and_numbers_after_the_package() {
    let plain = "pub fn f() -> Int { 1 + 2 }\n";
    let with_tests = "pub fn f() -> Int { 1 + 2 }\ntest \"t\" { assert_eq(f(), 3) }\n";
    let edited = "pub fn f() -> Int { 1 + 2 }\ntest \"t\" {\n  assert_eq(f(), 3)\n  eval.expect(true, \"x\")\n}\n";
    let base = support::program(plain);
    for source in [with_tests, edited] {
        let lowered = support::program(source);
        let tested = test_program(&[("main.ratio", source)]);
        for p in [&lowered, &tested] {
            assert_eq!(p.packages[0].hash, base.packages[0].hash, "{source}");
            assert_eq!(p.packages[0].closure_hash, base.packages[0].closure_hash);
        }
        assert_ne!(tested.packages[0].overlay_hash, [0; 32]);
        assert_eq!(lowered.packages[0].overlay_hash, [0; 32]);
        assert_eq!(
            ratio_ir::canon::canonical_text(&tested, 0),
            ratio_ir::canon::canonical_text(&base, 0)
        );
        // Every overlay node is numbered after the package's last.
        let last = max_id(&base);
        let overlay = ratio_ir::canon::overlay_text(&tested, 0).expect("an overlay");
        assert!(overlay.starts_with("ratio-test-overlay"));
        let test_item = tested.modules[0]
            .items
            .iter()
            .flatten()
            .find(|i| i.test.is_some())
            .expect("the test item");
        let ratio_ir::ItemKind::Fn(f) = &test_item.kind else {
            panic!("a test is a function");
        };
        assert!(f.body.id > last, "{} after {last}", f.body.id);
    }
    let a = test_program(&[("main.ratio", with_tests)]);
    let b = test_program(&[("main.ratio", edited)]);
    assert_ne!(a.packages[0].overlay_hash, b.packages[0].overlay_hash);
}

/// The largest id of a function body of the package's own items.
fn max_id(p: &ratio_ir::Program) -> u32 {
    p.modules
        .iter()
        .flat_map(|m| m.items.iter().flatten())
        .filter_map(|item| match &item.kind {
            ratio_ir::ItemKind::Fn(f) => Some(f.body.id),
            _ => None,
        })
        .max()
        .unwrap_or(0)
}

#[test]
fn the_script_built_ins_are_refused_without_the_test_flag() {
    // An evaluation that is not a test's: the interpreter refuses before any host is asked.
    // The checker allows the calls in `test` blocks only, so the entries are test blocks,
    // evaluated here without the runner's flag.
    let loaded = support::load_files(&[(
        "main.ratio",
        "test \"main\" { eval.script_model([{ text: \"x\" }]) }\ntest \"tool\" { eval.script_tool(\"read_file\", []) }\n",
    )]);
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    let program = ratio_ir::lower_tests(&loaded, &checked).expect("lowers");
    let p = ratio_eval::prepare(&program).expect("prepares");
    for name in ["main", "tool"] {
        let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
        host.load(&p);
        let session = host.session();
        let item = program
            .modules
            .iter()
            .flat_map(|m| m.items.iter().flatten())
            .find(|i| i.test.as_deref() == Some(name))
            .expect("the test block");
        let entry = p.find("main.ratio", &item.name).unwrap();
        let eval = ratio_eval::evaluate_with(
            Arc::clone(&p),
            entry,
            Vec::new(),
            Limits::default(),
            CancelToken::new(),
            &session,
            Arc::clone(&host) as Arc<dyn Host>,
        )
        .unwrap();
        let f = ratio_eval::block_on(eval);
        let Outcome::Raised(e) = &f.outcome else {
            panic!("{name}: the script call must raise");
        };
        assert_eq!(e.kind(&p), "Invalid", "{name}");
        assert!(host.ops_seen().is_empty(), "{name}: no host was asked");
    }
}

#[test]
fn fixture_and_golden_keep_their_behaviour_outside_tests() {
    // A headless host answers `eval.fixture` from its task and `eval.golden` with `true`; the
    // interpreter passes both on.
    let p = support::prepared(
        "pub fn main() -> Bool {\n  let f = eval.fixture(\"model\")\n  eval.golden(\"out\", json.stringify(f))\n}\n",
    );
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.load(&p)
        .op("eval.fixture", Ok(Value::none()))
        .op("eval.golden", Ok(Value::bool(true)));
    let session = host.session();
    let entry = p.find("main.ratio", "main").unwrap();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let f = ratio_eval::block_on(eval);
    let Outcome::Returned(v) = &f.outcome else {
        panic!("{:?}", f.outcome);
    };
    assert_eq!(v.as_bool(), Some(true));
    let seen: Vec<String> = host.ops_seen().into_iter().map(|(b, _)| b).collect();
    assert_eq!(seen, ["eval.fixture", "eval.golden"]);
}

/// A scratch folder for the file tests.
fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("ratio-testing-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

const GOLDEN: &str = r#"
test "golden" {
  eval.expect(eval.golden("out", "line one\nline two\n"), "matches")
}

test "fixture" {
  let f = eval.fixture("input")
  eval.expect(json.equal(f, json.encode({ a: 1 })), "the fixture")
}
"#;

#[test]
fn goldens_mismatch_update_and_fixtures_read() {
    let dir = scratch("golden");
    std::fs::create_dir_all(dir.join("fixtures")).unwrap();
    std::fs::write(dir.join("fixtures/input.json"), "{\"a\": 1}").unwrap();
    let files = TestFiles::folder(&dir);
    let opts = TestOptions {
        files: files.clone(),
        ..TestOptions::default()
    };
    let r = run_with(&[("main.ratio", GOLDEN)], &opts);
    passes(&r, "fixture");
    let m = fails(&r, "golden", "golden");
    assert!(m.contains("no golden file"), "{m}");
    let r = run_with(
        &[("main.ratio", GOLDEN)],
        &TestOptions {
            update_golden: true,
            ..opts.clone()
        },
    );
    passes(&r, "golden");
    assert_eq!(
        std::fs::read_to_string(dir.join("golden/out.txt")).unwrap(),
        "line one\nline two\n"
    );
    passes(&run_with(&[("main.ratio", GOLDEN)], &opts), "golden");
    // CRLF in the file compares equal.
    std::fs::write(dir.join("golden/out.txt"), "line one\r\nline two\r\n").unwrap();
    passes(&run_with(&[("main.ratio", GOLDEN)], &opts), "golden");
    std::fs::write(dir.join("golden/out.txt"), "line one\nline 2\n").unwrap();
    let m = fails(
        &run_with(&[("main.ratio", GOLDEN)], &opts),
        "golden",
        "golden",
    );
    assert!(m.contains("-line 2") && m.contains("+line two"), "{m}");
    // No temporary file is left behind.
    let left: Vec<_> = std::fs::read_dir(dir.join("golden"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 1, "{left:?}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn embedded_files_are_read_only() {
    let files = TestFiles::Embedded {
        fixtures: vec![("input".into(), "{\"a\":1}".into())],
        goldens: vec![("out".into(), "line one\nline two\n".into())],
    };
    let opts = TestOptions {
        files,
        ..TestOptions::default()
    };
    let r = run_with(&[("main.ratio", GOLDEN)], &opts);
    passes(&r, "golden");
    passes(&r, "fixture");
    let r = run_with(
        &[("main.ratio", GOLDEN)],
        &TestOptions {
            update_golden: true,
            ..opts
        },
    );
    let t = outcome(&r, "golden");
    assert_eq!(t.kind.as_deref(), Some("Invalid"), "{}", r.to_json());
    assert!(
        t.message
            .as_deref()
            .unwrap_or_default()
            .contains("update goldens from the source folder")
    );
}

#[test]
fn bad_fixture_names_are_refused() {
    let dir = scratch("names");
    let opts = TestOptions {
        files: TestFiles::folder(&dir),
        ..TestOptions::default()
    };
    let r = run_with(
        &[(
            "main.ratio",
            r#"
test "dots" { let _ = eval.fixture("../secret") }
test "separator" { let _ = eval.fixture("a/b") }
test "device" { let _ = eval.fixture("con") }
test "missing" { let _ = eval.fixture("absent") }
"#,
        )],
        &opts,
    );
    for name in ["dots", "separator", "device"] {
        assert_eq!(outcome(&r, name).kind.as_deref(), Some("Invalid"), "{name}");
    }
    assert_eq!(outcome(&r, "missing").kind.as_deref(), Some("NotFound"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn links_are_refused_on_every_component() {
    let dir = scratch("links");
    let outside = scratch("links-outside");
    std::fs::write(outside.join("input.json"), "{}").unwrap();
    std::fs::create_dir_all(dir.join("pkg")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("pkg/fixtures")).unwrap();
    let r = run_with(
        &[(
            "main.ratio",
            "test \"linked\" { let _ = eval.fixture(\"input\") }\n",
        )],
        &TestOptions {
            files: TestFiles::folder(&dir.join("pkg")),
            ..TestOptions::default()
        },
    );
    assert_eq!(outcome(&r, "linked").kind.as_deref(), Some("Invalid"));
    // A link at a golden's target is replaced by the rename, never written through.
    std::fs::create_dir_all(dir.join("pkg2/golden")).unwrap();
    std::fs::write(outside.join("victim.txt"), "keep").unwrap();
    std::os::unix::fs::symlink(outside.join("victim.txt"), dir.join("pkg2/golden/out.txt"))
        .unwrap();
    let r = run_with(
        &[("main.ratio", GOLDEN)],
        &TestOptions {
            files: TestFiles::folder(&dir.join("pkg2")),
            update_golden: true,
            ..TestOptions::default()
        },
    );
    passes(&r, "golden");
    assert_eq!(
        std::fs::read_to_string(outside.join("victim.txt")).unwrap(),
        "keep"
    );
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&outside).unwrap();
}

#[test]
fn strict_script_fails_unused_replies() {
    let source = "test \"leftover\" { eval.script_model([{ text: \"unused\" }]) }\n";
    passes(&run(source), "leftover");
    let r = run_with(
        &[("main.ratio", source)],
        &TestOptions {
            strict_script: true,
            ..TestOptions::default()
        },
    );
    fails(&r, "leftover", "script");
}

#[test]
fn the_clock_resets_per_test_and_timers_are_instant() {
    let r = run(r#"
test "first" {
  let t = time.now()
  eval.expect(t.micros >= 1767225600000000 and t.micros < 1767225601000000, "the start")
}

test "second" {
  let t = time.now()
  time.sleep(3600s)
  eval.expect(t.micros >= 1767225600000000 and t.micros < 1767225601000000, "the start again")
}
"#);
    passes(&r, "first");
    passes(&r, "second");
}

/// Runs `main` of `source` on `host` (an evaluation without the test flag).
fn run_on(source: &str, host: Arc<dyn Host>, session: &ratio_eval::frame::Session) -> String {
    let p = support::prepared(source);
    let entry = p.find("main.ratio", "main").unwrap();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        session,
        host,
    )
    .unwrap();
    match ratio_eval::block_on(eval).outcome {
        Outcome::Returned(v) => format!("returned {}", ratio_eval::to_json_text(&p, &v)),
        Outcome::Raised(e) => format!(
            "raised {} {}",
            e.denied_by(&p).unwrap_or_else(|| e.kind(&p)),
            e.message().unwrap_or_default()
        ),
    }
}

#[test]
fn a_labelled_value_never_reaches_a_golden_or_a_testing_hosts_model() {
    // A frame that sees secrets: the scripted reply is labelled, and `eval.golden` (a secrecy
    // sink) refuses it before any host is asked.
    let host = Arc::new(ScriptedHost::new("turn", Scope::session()));
    host.reply("the key", ratio_eval::testing::TEST_LABEL)
        .card(ratio_eval::host::ModelCard {
            name: Arc::from("default"),
            location: ratio_eval::frame::Location::Local,
            card: ratio_eval::frame::Card {
                max_output: None,
                window: None,
                prices: None,
                local: true,
                ..ratio_eval::frame::Card::default()
            },
        });
    let session = host.session();
    let got = run_on(
        "pub fn main() -> Bool {\n  let s = model.generate(prompt { task \"a secret\" })\n  eval.golden(\"leak\", s)\n}\n",
        Arc::clone(&host) as Arc<dyn Host>,
        &session,
    );
    assert!(got.starts_with("raised secrecy"), "{got}");
    assert!(host.ops_seen().is_empty());
    // The testing host's models are hosted: a labelled prompt is refused at the call.
    let p = support::prepared("pub fn main() -> () {}\n");
    let testing = Arc::new(ratio_eval::testing::TestingHost::new(
        &p,
        "turn",
        Scope::session(),
        [9; 32],
        TestFiles::None,
        false,
    ));
    testing
        .scripted()
        .reply("s3cret", ratio_eval::testing::TEST_LABEL)
        .reply("never", ratio_eval::Labels::NONE);
    let session = testing.session();
    let got = run_on(
        "pub fn main() -> () {\n  let s = model.generate(prompt { task \"a secret\" })\n  let _ = model.generate(prompt { data s as \"secret\" })\n}\n",
        Arc::clone(&testing) as Arc<dyn Host>,
        &session,
    );
    assert!(got.starts_with("raised secrecy"), "{got}");
}

#[test]
fn a_test_holds_a_labelled_value_and_only_a_local_model_takes_it() {
    let r = run(r#"
test "hosted" {
  eval.script_model([{ text: "s3cret", secret: true }, { text: "never" }])
  let s = model.generate(prompt { task "a secret" })
  let _ = model.generate(prompt { data s as "secret" })
}

test "local" {
  eval.script_model([{ text: "s3cret", secret: true }, { text: "kept" }])
  let s = model.generate(prompt { task "a secret" })
  let r = model.generate(prompt { data s as "secret" }, opts: { model: "local" })
  assert_eq(trust(r, "scripted"), "kept")
}
"#);
    let hosted = outcome(&r, "hosted");
    assert_eq!(hosted.kind.as_deref(), Some("Denied"), "{}", r.to_json());
    assert!(
        hosted
            .message
            .as_deref()
            .unwrap_or_default()
            .contains("secret"),
        "{}",
        r.to_json()
    );
    passes(&r, "local");
}

#[test]
fn fixtures_are_bounded_per_test() {
    let dir = scratch("fixture-total");
    std::fs::create_dir_all(dir.join("fixtures")).unwrap();
    // 15 MiB of JSON text, read five times: past the 64 MiB a test may read in all.
    let big = format!("\"{}\"", "x".repeat(15 * 1024 * 1024));
    std::fs::write(dir.join("fixtures/big.json"), big).unwrap();
    let r = run_with(
        &[(
            "main.ratio",
            "test \"many reads\" {\n  let a = eval.fixture(\"big\")\n  let b = eval.fixture(\"big\")\n  let c = eval.fixture(\"big\")\n  let d = eval.fixture(\"big\")\n  let e = eval.fixture(\"big\")\n}\n",
        )],
        &TestOptions {
            files: TestFiles::folder(&dir),
            ..TestOptions::default()
        },
    );
    let t = outcome(&r, "many reads");
    assert_eq!(t.kind.as_deref(), Some("Invalid"), "{}", r.to_json());
    assert!(t.message.as_deref().unwrap_or_default().contains("in all"));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_hard_linked_fixture_is_refused() {
    let dir = scratch("hardlink");
    let outside = scratch("hardlink-outside");
    std::fs::write(outside.join("secret.json"), "{}").unwrap();
    std::fs::create_dir_all(dir.join("fixtures")).unwrap();
    std::fs::hard_link(outside.join("secret.json"), dir.join("fixtures/input.json")).unwrap();
    let r = run_with(
        &[(
            "main.ratio",
            "test \"linked\" { let _ = eval.fixture(\"input\") }\n",
        )],
        &TestOptions {
            files: TestFiles::folder(&dir),
            ..TestOptions::default()
        },
    );
    let t = outcome(&r, "linked");
    assert_eq!(t.kind.as_deref(), Some("Invalid"), "{}", r.to_json());
    assert!(
        t.message
            .as_deref()
            .unwrap_or_default()
            .contains("hard link")
    );
    std::fs::remove_dir_all(&dir).unwrap();
    std::fs::remove_dir_all(&outside).unwrap();
}

#[test]
fn a_labelled_reply_never_reaches_the_scorer_or_the_report() {
    let harness = support::program_of(&[(
        "main.ratio",
        "@turn\npub harness turn(turn: Turn) -> Reply {\n  let text = model.generate(prompt { task turn.message })\n  { text: text, status: done }\n}\n",
    )]);
    let harness = ratio_eval::prepare(&harness).unwrap();
    let scorer = support::prepared(
        "pub fn score(task: EvalTask, run: RunRecord) -> Float { if run.ok { 1.0 } else { 0.0 } }\n",
    );
    let scorer = ratio_eval::suite::Scorer {
        entry: scorer.find("main.ratio", "score").unwrap(),
        program: scorer,
        path: "scorer.ratio".into(),
        function: "score".into(),
        hash: [3; 32],
    };
    let suite = ratio_eval::suite::Suite::parse(
        r#"{ "suite": "s", "entry": "turn", "tasks": "t.jsonl", "runs": 1, "scorer": "scorer.ratio#score", "pass_at": 1.0 }"#,
    )
    .unwrap();
    let tasks = concat!(
        r#"{"id": "plain", "text": "q", "ratio_fixtures": {"model": [{"text": "visible"}]}}"#,
        "\n",
        r#"{"id": "secret", "text": "q", "ratio_fixtures": {"model": [{"text": "s3cret", "secret": true}]}}"#,
        "\n"
    );
    let report = ratio_eval::suite::run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        Some(&scorer),
        &ratio_eval::suite::RunHost::Scripted { keep: false },
    )
    .unwrap();
    let json = report.to_json(false);
    let plain = &report.tasks[0].runs[0];
    assert!(plain.pass && plain.reply == "visible", "{json}");
    let secret = &report.tasks[1].runs[0];
    assert!(!secret.pass && secret.score.is_none(), "{json}");
    assert!(
        secret.error.as_deref().unwrap_or_default().contains("sees"),
        "{json}"
    );
    assert!(secret.reply.starts_with("[secret: "), "{json}");
    assert!(!json.contains("s3cret"), "{json}");
}

/// The live seam: a run with a host of the caller's own gives the report the scripted path gives
/// for the same replies, tapes kept included.
#[test]
fn a_live_host_gives_the_scripted_report() {
    use ratio_eval::suite::{LiveHost, LiveRun, RunHost, Suite, run, run_seed};
    use ratio_eval::testing::{HeadlessTask, TestFiles, TestingHost};
    use std::sync::{Arc, Mutex};

    let harness = support::program_of(&[(
        "main.ratio",
        "@turn\npub harness turn(turn: Turn) -> Reply {\n  let text = model.generate(prompt { task turn.message })\n  eval.score(\"len\", 0.5)\n  { text: text, status: done }\n}\n",
    )]);
    let harness = ratio_eval::prepare(&harness).unwrap();
    let suite = Suite::parse(
        r#"{ "suite": "live", "entry": "turn", "tasks": "t.jsonl", "runs": 2, "scorer": "self", "pass_at": 0.5 }"#,
    )
    .unwrap();
    let tasks = concat!(
        r#"{"id": "a", "text": "q", "ratio_fixtures": {"model": [{"text": "one"}]}}"#,
        "\n",
        r#"{"id": "b", "text": "r", "ratio_fixtures": {"model": [{"text": "two"}]}}"#,
        "\n"
    );
    let scripted = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        None,
        &RunHost::Scripted { keep: true },
    )
    .unwrap();

    // The caller's host: here the testing host, answering from the task's fixture as a live
    // engine would from its model. It sees the seeds the run gives it.
    let seeds = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&seeds);
    let p = Arc::clone(&harness);
    let make = Arc::new(move |r: &LiveRun<'_>| {
        seen.lock()
            .unwrap()
            .push((r.task.id.clone(), r.index, r.seed));
        let testing = Arc::new(
            TestingHost::new(&p, "turn", r.scope.clone(), r.seed, TestFiles::None, false).headless(
                HeadlessTask {
                    id: r.task.id.clone(),
                    text: r.task.text.clone(),
                    raw: r.task.raw.clone(),
                    fixtures: r.task.fixtures.clone(),
                },
            ),
        );
        testing.scripted().start_entry(r.origin.clone());
        let (_, model) = r.task.fixtures.iter().find(|(n, _)| n == "model").unwrap();
        testing.script_json(model).map_err(|e| format!("{e:?}"))?;
        Ok(LiveHost::new(testing as Arc<dyn ratio_eval::host::Host>))
    });
    let live = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        None,
        &RunHost::Live { make, keep: true },
    )
    .unwrap();
    assert_eq!(live.to_json(false), scripted.to_json(false));
    assert_eq!(
        live.to_text(false, &|s| s.to_owned()),
        scripted.to_text(false, &|s| s.to_owned())
    );
    assert!(live.tasks[0].runs[0].tape.is_some());
    assert_eq!(live.tasks[0].runs[0].tape, scripted.tasks[0].runs[0].tape);
    let seeds = seeds.lock().unwrap();
    let order: Vec<_> = seeds.iter().map(|(t, i, _)| (t.as_str(), *i)).collect();
    assert_eq!(order, [("a", 0), ("a", 1), ("b", 0), ("b", 1)]);
    for (t, i, s) in seeds.iter() {
        assert_eq!(*s, run_seed("live", t, *i));
    }

    // Replaying the tapes keeps the `eval.score`s a `"self"` scorer reads.
    let tapes: std::collections::HashMap<(String, u32), String> = live
        .tasks
        .iter()
        .flat_map(|t| {
            t.runs
                .iter()
                .map(|r| ((t.id.clone(), r.index), r.tape.clone().unwrap()))
        })
        .collect();
    let replayed = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        None,
        &RunHost::Replay(Arc::new(move |id: &str, i: u32| {
            tapes.get(&(id.to_owned(), i)).cloned()
        })),
    )
    .unwrap();
    assert!(
        replayed.tasks[0].runs[0].pass,
        "{}",
        replayed.to_json(false)
    );
    assert_eq!(replayed.to_json(false), live.to_json(false));
}

/// A live host that cannot be made stops the suite, naming the run.
#[test]
fn a_live_host_that_fails_stops_the_suite() {
    use ratio_eval::suite::{RunHost, Suite, run};
    use std::sync::Arc;

    let harness = support::program_of(&[(
        "main.ratio",
        "@turn\npub harness turn(turn: Turn) -> Reply { { text: \"x\", status: done } }\n",
    )]);
    let harness = ratio_eval::prepare(&harness).unwrap();
    let suite = Suite::parse(
        r#"{ "suite": "s", "entry": "turn", "tasks": "t.jsonl", "runs": 1, "scorer": "self", "pass_at": 0.5 }"#,
    )
    .unwrap();
    let make = Arc::new(|_: &ratio_eval::suite::LiveRun<'_>| Err("no model".to_owned()));
    let err = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        "{\"id\":\"a\",\"text\":\"q\"}\n",
        None,
        &RunHost::Live { make, keep: false },
    )
    .unwrap_err();
    assert!(
        err.contains("task `a` run 0") && err.contains("no model"),
        "{err}"
    );
}

/// A live host cannot widen the scope or budget Ratio gives the run: here the host's own record
/// is unlimited, and the suite's budget still stops the run, as it does a scripted one.
#[test]
fn a_live_host_cannot_widen_the_scope_or_budget() {
    use ratio_eval::frame::Scope;
    use ratio_eval::suite::{LiveHost, LiveRun, RunHost, Suite, run};
    use ratio_eval::testing::{HeadlessTask, TestFiles, TestingHost};
    use std::sync::Arc;

    let harness = support::program_of(&[(
        "main.ratio",
        "@turn
pub harness turn(turn: Turn) -> Reply {
  let text = model.generate(prompt { task turn.message })
  { text: text, status: done }
}
",
    )]);
    let harness = ratio_eval::prepare(&harness).unwrap();
    let suite = Suite::parse(
        r#"{ "suite": "w", "entry": "turn", "tasks": "t.jsonl", "runs": 1, "scorer": "self", "pass_at": 0.5, "budget": { "tokens": 1 } }"#,
    )
    .unwrap();
    let tasks = concat!(
        r#"{"id": "a", "text": "q", "ratio_fixtures": {"model": [{"text": "one", "usage": {"input": 40, "output": 40}}]}}"#,
        "
"
    );
    let scripted = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        None,
        &RunHost::Scripted { keep: false },
    )
    .unwrap();
    assert!(
        scripted.tasks[0].runs[0].error.is_some(),
        "{}",
        scripted.to_json(false)
    );
    let p = Arc::clone(&harness);
    let make = Arc::new(move |r: &LiveRun<'_>| {
        // The host's own scope: wider than the run's, with no cap.
        let testing = Arc::new(
            TestingHost::new(&p, "turn", Scope::session(), r.seed, TestFiles::None, false)
                .headless(HeadlessTask {
                    id: r.task.id.clone(),
                    text: r.task.text.clone(),
                    raw: r.task.raw.clone(),
                    fixtures: r.task.fixtures.clone(),
                }),
        );
        testing.scripted().start_entry(r.origin.clone());
        let (_, model) = r.task.fixtures.iter().find(|(n, _)| n == "model").unwrap();
        testing.script_json(model).map_err(|e| format!("{e:?}"))?;
        Ok(LiveHost::new(testing as Arc<dyn ratio_eval::host::Host>))
    });
    let live = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        None,
        &RunHost::Live { make, keep: false },
    )
    .unwrap();
    assert_eq!(live.to_json(false), scripted.to_json(false));
}

/// The tapes of a live run replay, with no host of the caller's, to the same report, here
/// with a scorer package.
#[test]
fn live_tapes_replay_to_the_same_report() {
    use ratio_eval::suite::{LiveHost, LiveRun, RunHost, Scorer, Suite, run};
    use ratio_eval::testing::{HeadlessTask, TestFiles, TestingHost};
    use std::sync::Arc;

    let harness = support::program_of(&[(
        "main.ratio",
        "@turn
pub harness turn(turn: Turn) -> Reply {
  let text = model.generate(prompt { task turn.message })
  { text: text, status: done }
}
",
    )]);
    let harness = ratio_eval::prepare(&harness).unwrap();
    let scorer = support::prepared(
        "pub fn score(task: EvalTask, run: RunRecord) -> Float { if run.ok { 0.75 } else { 0.0 } }
",
    );
    let scorer = Scorer {
        entry: scorer.find("main.ratio", "score").unwrap(),
        program: scorer,
        path: "scorer.ratio".into(),
        function: "score".into(),
        hash: [3; 32],
    };
    let suite = Suite::parse(
        r#"{ "suite": "r", "entry": "turn", "tasks": "t.jsonl", "runs": 2, "scorer": "scorer.ratio#score", "pass_at": 0.5 }"#,
    )
    .unwrap();
    let tasks = concat!(
        r#"{"id": "a", "text": "q", "ratio_fixtures": {"model": [{"text": "one"}]}}"#,
        "
"
    );
    let p = Arc::clone(&harness);
    let make = Arc::new(move |r: &LiveRun<'_>| {
        let testing = Arc::new(
            TestingHost::new(&p, "turn", r.scope.clone(), r.seed, TestFiles::None, false).headless(
                HeadlessTask {
                    id: r.task.id.clone(),
                    text: r.task.text.clone(),
                    raw: r.task.raw.clone(),
                    fixtures: r.task.fixtures.clone(),
                },
            ),
        );
        testing.scripted().start_entry(r.origin.clone());
        let (_, model) = r.task.fixtures.iter().find(|(n, _)| n == "model").unwrap();
        testing.script_json(model).map_err(|e| format!("{e:?}"))?;
        Ok(LiveHost::new(testing as Arc<dyn ratio_eval::host::Host>))
    });
    let live = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        Some(&scorer),
        &RunHost::Live { make, keep: true },
    )
    .unwrap();
    let tapes: std::collections::HashMap<(String, u32), String> = live
        .tasks
        .iter()
        .flat_map(|t| {
            t.runs
                .iter()
                .map(|r| ((t.id.clone(), r.index), r.tape.clone().unwrap()))
        })
        .collect();
    let replayed = run(
        &harness,
        "user:app",
        [0; 32],
        &suite,
        tasks,
        Some(&scorer),
        &RunHost::Replay(Arc::new(move |id: &str, i: u32| {
            tapes.get(&(id.to_owned(), i)).cloned()
        })),
    )
    .unwrap();
    assert!(live.tasks[0].runs[0].pass, "{}", live.to_json(false));
    assert_eq!(replayed.to_json(false), live.to_json(false));
}

#[test]
fn tools_has_answers_from_the_scripted_tools() {
    let r = run(r#"
test "a scripted tool is there, the rest are not" {
  eval.script_tool("web_search", [])
  eval.script_tool("read_file", [{ ok: true, text: "x" }])
  eval.expect(tools.has("web_search"), "scripted with no results")
  eval.expect(tools.has("read_file"), "scripted with a result")
  eval.expect(not tools.has("run_command"), "never scripted")
}

test "a failed call does not make a tool present" {
  let _ = tools.has("run_command")
  eval.expect(not tools.has("run_command"), "still absent")
}

test "a consumed script keeps the tool present" {
  eval.script_tool("read_file", [{ ok: true, text: "x" }])
  let _ = tools.read_file("a.txt")
  eval.expect(tools.has("read_file"), "present after its result is used")
}
"#);
    passes(&r, "a scripted tool is there, the rest are not");
    passes(&r, "a failed call does not make a tool present");
    passes(&r, "a consumed script keeps the tool present");
}

#[test]
fn a_headless_run_keeps_tools_has_unanswered() {
    use ratio_eval::testing::{HeadlessTask, TestingHost};
    let p = support::prepared("pub fn main() -> Bool { tools.has(\"web_search\") }\n");
    let host = Arc::new(
        TestingHost::new(
            &p,
            "turn",
            Scope::session(),
            [0; 32],
            TestFiles::None,
            false,
        )
        .headless(HeadlessTask {
            id: "t".into(),
            text: "t".into(),
            raw: "{}".into(),
            fixtures: Vec::new(),
        }),
    );
    let session = host.session();
    let entry = p.find("main.ratio", "main").unwrap();
    let eval = ratio_eval::evaluate_with(
        Arc::clone(&p),
        entry,
        Vec::new(),
        Limits::default(),
        CancelToken::new(),
        &session,
        Arc::clone(&host) as Arc<dyn Host>,
    )
    .unwrap();
    let f = ratio_eval::block_on(eval);
    let Outcome::Raised(e) = &f.outcome else {
        panic!("a headless run answers no `tools.has`: {:?}", f.outcome);
    };
    assert_eq!(e.kind(&p), "Unsupported");
}
