//! Public runner behavior when passing test recordings are checked across restarts.

mod support;

use std::fs;
use std::path::PathBuf;

use ratio_eval::tape::TAPE_VERSION;
use ratio_eval::testing::{self, TestFiles, TestOptions, TestOutcome, TestReport};

fn run(source: &str, options: &TestOptions) -> TestReport {
    let loaded = support::load_files(&[("main.ratio", source)]);
    assert!(loaded.is_clean(), "{:?}", loaded.diagnostics);
    let checked = ratio_check::check(&loaded);
    assert!(checked.is_clean(), "{:?}", checked.diagnostics);
    let program = ratio_ir::lower_tests(&loaded, &checked).expect("lower test overlay");
    testing::run(&program, "user:app", options).expect("run tests")
}

#[test]
fn scripted_effects_preserve_recording_counters_and_tape() {
    let source = r#"
test "scripted effects" {
  eval.script_tool("read_file", [
    { when: json.encode({ path: "second" }), ok: false, text: "fixture failure" },
    { when: json.encode({ path: "first" }), ok: true, text: "A" },
  ])
  eval.script_model([{ text: "fixture", usage: { input: 10, output: 5 } }])
  let _ = tools.read_file("first")
  eval.label("phase", "between calls")
  let reply = model.generate(prompt { task "fixture" })
  assert_eq(trust(reply, "synthetic test model"), "fixture")
  let failed = try { tools.read_file("second"); false } catch e { e.kind is ToolFailed }
  assert(failed, "the second read had the scripted failure")
  eval.label("phase", "done")
}

test "independent" { assert(true) }
"#;
    let options = TestOptions {
        strict_script: true,
        ..TestOptions::default()
    };
    let plain = run(source, &options);
    let kept = run(
        source,
        &TestOptions {
            keep_tapes: true,
            jobs: 2,
            ..options
        },
    );

    assert_eq!((kept.passed, kept.failed), (2, 0), "{}", kept.to_json());
    assert_eq!(plain.to_json(), kept.to_json());
    assert!(plain.tests.iter().all(|test| test.tape.is_none()));

    let test = &kept.tests[0];
    assert_eq!(test.name, "scripted effects");
    assert_eq!((test.model_calls, test.tool_calls, test.tokens), (1, 2, 15));
    assert!(test.steps > 0);
    for test in &kept.tests {
        let tape = test.tape.as_deref().expect("recording retained");
        assert!(tape.starts_with(&format!(r#"{{"tape":{TAPE_VERSION},"#)));
        assert!(tape.lines().last().unwrap().starts_with(r#"{"end":"#));
        assert!(!tape.contains(r#""ev":"resume""#));
        assert!(!tape.contains(r#""ev":"interrupted""#));
    }
}

struct GoldenFolder(PathBuf);

impl Drop for GoldenFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn update_golden_probes_accept_the_value_at_each_call() {
    let source = r#"
test "rewrite one golden" {
  assert(eval.golden("output", "first\n"))
  eval.label("phase", "updated once")
  assert(eval.golden("output", "final\n"))
}
"#;
    let dir = std::env::temp_dir().join(format!("ratio-resume-test-golden-{}", std::process::id()));
    fs::create_dir(&dir).expect("create scratch directory");
    let dir = GoldenFolder(dir);

    // The original recording leaves only "final". A restart before the earlier call
    // must simulate its successful update rather than compare it with that final file.
    let report = run(
        source,
        &TestOptions {
            files: TestFiles::folder(&dir.0),
            update_golden: true,
            ..TestOptions::default()
        },
    );
    assert_eq!(
        (report.passed, report.failed),
        (1, 0),
        "{}",
        report.to_json()
    );
    let golden = dir.0.join("golden");
    assert_eq!(
        fs::read_to_string(golden.join("output.txt")).unwrap(),
        "final\n"
    );
    assert_eq!(fs::read_dir(golden).unwrap().count(), 1);
}

#[test]
fn original_failures_keep_their_priority() {
    let report = run(
        r#"
test "missing tool script" {
  eval.golden("output", "changed")
  eval.expect(false, "lower priority")
  let _ = tools.read_file("unscripted")
}
test "raised assertion" {
  eval.golden("output", "changed")
  eval.expect(false, "lower priority")
  assert(false, "original assertion")
}
test "golden mismatch" {
  eval.script_model([{ text: "unused" }])
  eval.expect(false, "lower priority")
  let _ = eval.golden("output", "changed")
}
test "failed expectation" {
  eval.script_model([{ text: "unused" }])
  eval.expect(false, "original expectation")
}
test "unused scripts" {
  eval.script_model([{ text: "unused" }])
  eval.script_tool("read_file", [{ ok: true, text: "unused" }])
}
"#,
        &TestOptions {
            files: TestFiles::Embedded {
                fixtures: vec![],
                goldens: vec![("output".into(), "expected".into())],
            },
            strict_script: true,
            ..TestOptions::default()
        },
    );
    let expected = [
        (
            "missing tool script",
            TestOutcome::Failed,
            "script",
            "no scripted result for",
        ),
        (
            "raised assertion",
            TestOutcome::Error,
            "Assertion",
            "original assertion",
        ),
        (
            "golden mismatch",
            TestOutcome::Failed,
            "golden",
            "golden `output` differs",
        ),
        (
            "failed expectation",
            TestOutcome::Failed,
            "expectation",
            "original expectation",
        ),
        (
            "unused scripts",
            TestOutcome::Failed,
            "script",
            "2 scripted replies or tool results were not used",
        ),
    ];
    assert_eq!((report.passed, report.failed), (0, expected.len()));
    for (test, (name, outcome, kind, message)) in report.tests.iter().zip(expected) {
        assert_eq!(test.name, name);
        assert_eq!(test.outcome, outcome, "{name}");
        assert_eq!(test.kind.as_deref(), Some(kind), "{}", report.to_json());
        assert!(
            test.message.as_deref().is_some_and(|m| m.contains(message)),
            "{}",
            report.to_json()
        );
    }
    assert!(report.tests[1].site.is_some());
}
