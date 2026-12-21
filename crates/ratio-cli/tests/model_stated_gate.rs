//! Exercise the model-stated gate lint through the CLI's level and suppression controls.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};

const SOURCE: &str = r#"type Reply = { confidence: Float }

fn open_gate(p: Prompt) -> Cascaded<Reply> {
  model.cascade::<Reply>(p, tiers: ["local:small", "local:large"],
    accept: |r| r.value.confidence >= 0.8)
}

@allow(model_stated_gate)
fn reviewed_gate(p: Prompt) -> Cascaded<Reply> {
  model.cascade::<Reply>(p, tiers: ["local:small", "local:large"],
    accept: |r| r.value.confidence >= 0.8)
}

@allow(model_guard)
fn reviewed_guard(p: Prompt) -> Cascaded<Reply> {
  model.cascade::<Reply>(p, tiers: ["local:small", "local:large"],
    accept: |r| r.value.confidence >= 0.8)
}

@allow(model_stated_gate, model_guard)
fn no_gate() -> Int {
  1
}
"#;

struct Package(PathBuf);

impl Package {
    fn new(name: &str) -> Self {
        let name = format!("{name}-{}", process::id());
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        fs::create_dir(&dir).expect("create lint package directory");
        Self(dir)
    }

    fn lint(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_ratio"))
            .current_dir(&self.0)
            .args(["lint", "--json"])
            .args(args)
            .arg(".")
            .output()
            .expect("the ratio binary runs")
    }
}

impl Drop for Package {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("main.ratio"));
        let _ = fs::remove_file(self.0.join("ratio-lint.json"));
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn gate_levels_respect_cli_config_and_item_allows() {
    let package = Package::new("model-stated-gate-precedence");
    fs::write(package.0.join("main.ratio"), SOURCE).expect("write lint fixture");
    fs::write(
        package.0.join("ratio-lint.json"),
        r#"{"levels":{"model_stated_gate":"deny"}}"#,
    )
    .expect("write lint configuration");

    // Package levels apply to the open gate. CLI levels also apply to both reviewed gates.
    for (args, exit, level, expected_lines) in [
        (&["--no-config"][..], 0, "warn", &[5][..]),
        (&[][..], 1, "deny", &[5][..]),
        (&["--warn", "W0201"][..], 0, "warn", &[5, 11, 17][..]),
        (&["--allow", "model_stated_gate"][..], 0, "allow", &[][..]),
    ] {
        let output = package.lint(args);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(
            output.status.code(),
            Some(exit),
            "{args:?}: {stdout}{stderr}"
        );
        assert!(stderr.is_empty(), "{args:?}: {stderr}");

        let gates: Vec<_> = stdout
            .lines()
            .filter(|line| line.contains(r#""code":"W0201""#))
            .collect();
        assert_eq!(gates.len(), expected_lines.len(), "{args:?}: {stdout}");
        for (gate, line) in gates.iter().zip(expected_lines) {
            assert!(
                gate.contains(&format!("\"line\":{line},")),
                "{args:?}: {gate}"
            );
            assert!(
                gate.contains(&format!("\"level\":\"{level}\"")),
                "{args:?}: {gate}"
            );
        }

        let unused: Vec<_> = stdout
            .lines()
            .filter(|line| line.contains(r#""code":"W0901""#))
            .collect();
        assert_eq!(unused.len(), 1, "{args:?}: {stdout}");
        assert!(unused[0].contains(r#""line":20,"#), "{args:?}: {unused:?}");
        assert!(
            unused[0].contains(r#""level":"warn""#),
            "{args:?}: {unused:?}"
        );
        assert!(
            unused[0].contains("`@allow(model_stated_gate)` silenced nothing here"),
            "{args:?}: {unused:?}"
        );
    }
}

fn callback_budget_source() -> String {
    let mut source = String::from(
        r#"fn check_many() -> CheckReport {
  let clean: Check<Int> = { name: "passes", run: |n: Int| n > 0 }
  think.check(1, [
"#,
    );
    // Exceed the 4,096 shared callback visits plus 32 extra visits without a large fixture.
    source.push_str(&"    clean,\n".repeat(4_200));
    source.push_str("    clean\n  ])\n}\n");
    source
}

#[test]
fn gate_callback_budget_exhaustion_is_reported_once() {
    let package = Package::new("model-stated-gate-budget");
    fs::write(package.0.join("main.ratio"), callback_budget_source())
        .expect("write lint budget fixture");

    let output = package.lint(&["--deny", "model_stated_gate"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(0), "{stdout}{stderr}");
    assert!(stderr.is_empty(), "{stderr}");
    assert!(!stdout.contains(r#""code":"W0201""#), "{stdout}");
    let budget_diagnostics = stdout.matches(r#""code":"W0903""#).count();
    assert_eq!(budget_diagnostics, 1, "{stdout}");
}

#[test]
fn independent_stated_gate_still_fails_when_callback_budget_runs_out() {
    let package = Package::new("model-stated-gate-budget-with-decision");
    let mut source = callback_budget_source();
    source.push_str(
        r#"
type Reply = { pass: Bool }
enum Attempt { Accept, Retry }

fn choose(p: Prompt) -> Attempt {
  let r = model.generate_as::<Reply>(p)
  if r.pass { Attempt.Accept } else { Attempt.Retry }
}
"#,
    );
    let decision_line = source
        .lines()
        .position(|line| line.trim_start().starts_with("if r.pass"))
        .expect("locate the independent decision")
        + 1;
    fs::write(package.0.join("main.ratio"), source).expect("write mixed lint budget fixture");

    let output = package.lint(&["--deny", "model_stated_gate"]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}{stderr}");
    assert!(stderr.is_empty(), "{stderr}");

    let gates: Vec<_> = stdout
        .lines()
        .filter(|line| line.contains(r#""code":"W0201""#))
        .collect();
    assert_eq!(gates.len(), 1, "{stdout}");
    assert!(gates[0].contains(r#""level":"deny""#), "{stdout}");
    assert!(
        gates[0].contains(&format!("\"line\":{decision_line},")),
        "{stdout}"
    );
    let budget_diagnostics = stdout.matches(r#""code":"W0903""#).count();
    assert_eq!(budget_diagnostics, 1, "{stdout}");
}
