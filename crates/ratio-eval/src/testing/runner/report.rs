use std::fmt::Write as _;

/// How a test ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestOutcome {
    Passed,
    /// An expectation, a golden, the script or the replay failed it.
    Failed,
    /// It raised an error it did not catch.
    Error,
}

impl TestOutcome {
    /// The outcome as reports write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            TestOutcome::Passed => "passed",
            TestOutcome::Failed => "failed",
            TestOutcome::Error => "error",
        }
    }
}

/// One test's result.
#[derive(Clone, Debug)]
pub struct TestResult {
    /// `name`, or `<module path>::<name>` for a test of a module other than the entry.
    pub name: String,
    pub outcome: TestOutcome,
    /// Why it did not pass: an `ErrorKind` name for an error, else `expectation`, `golden`,
    /// `script` or `nondeterministic`.
    pub kind: Option<String>,
    pub steps: u64,
    pub model_calls: u64,
    pub tool_calls: u64,
    pub tokens: u64,
    pub message: Option<String>,
    /// `file:line:column` of an uncaught error.
    pub site: Option<String>,
    /// The recorded tape, when kept.
    pub tape: Option<String>,
}

impl TestResult {
    pub(super) fn new(name: String) -> Self {
        Self {
            name,
            outcome: TestOutcome::Passed,
            kind: None,
            steps: 0,
            model_calls: 0,
            tool_calls: 0,
            tokens: 0,
            message: None,
            site: None,
            tape: None,
        }
    }
}

/// What [`run`](crate::testing::run) reports.
#[derive(Clone, Debug)]
pub struct TestReport {
    pub package: String,
    /// The test build's hash: `sha256` over the package's IR hash and its overlay's digest, in
    /// hexadecimal.
    pub build_hash: String,
    /// In module order (modules by path), then source order.
    pub tests: Vec<TestResult>,
    pub passed: usize,
    /// Tests that failed or raised.
    pub failed: usize,
}

/// Why [`run`](crate::testing::run) ran nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestError {
    /// The program holds no package of that name.
    NoPackage(String),
    /// The program could not be prepared.
    Prepare(String),
}

impl std::fmt::Display for TestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestError::NoPackage(p) => write!(f, "the program holds no package `{p}`"),
            TestError::Prepare(m) => write!(f, "the program could not be prepared: {m}"),
        }
    }
}

impl std::error::Error for TestError {}

fn quote(s: &str) -> String {
    let mut out = String::new();
    crate::json::quote(s, &mut out);
    out
}

impl TestReport {
    /// The report as JSON: `{ package, build_hash, tests: [{ name, outcome, kind?, steps,
    /// model_calls, tool_calls, tokens, message?, site? }], passed, failed }`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = format!(
            "{{\"package\":{},\"build_hash\":{},\"tests\":[",
            quote(&self.package),
            quote(&self.build_hash)
        );
        for (i, t) in self.tests.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"name\":{},\"outcome\":{}",
                quote(&t.name),
                quote(t.outcome.name())
            );
            if let Some(k) = &t.kind {
                let _ = write!(out, ",\"kind\":{}", quote(k));
            }
            let _ = write!(
                out,
                ",\"steps\":{},\"model_calls\":{},\"tool_calls\":{},\"tokens\":{}",
                t.steps, t.model_calls, t.tool_calls, t.tokens
            );
            if let Some(m) = &t.message {
                let _ = write!(out, ",\"message\":{}", quote(m));
            }
            if let Some(s) = &t.site {
                let _ = write!(out, ",\"site\":{}", quote(s));
            }
            out.push('}');
        }
        let _ = write!(
            out,
            "],\"passed\":{},\"failed\":{}}}",
            self.passed, self.failed
        );
        out
    }
}
