use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use super::{TestFiles, lock};
use crate::{Entry, Limits, Prepared};

mod case;
mod report;

use case::run_one;
pub(super) use case::{Ran, evaluate, ran, test_scope};
pub use report::{TestError, TestOutcome, TestReport, TestResult};

/// How [`run`] runs a package's tests.
#[derive(Clone, Debug)]
pub struct TestOptions {
    /// Only the tests whose reported name contains this text.
    pub filter: Option<String>,
    /// `eval.golden` writes its file and returns `true`.
    pub update_golden: bool,
    /// A test also fails when a scripted reply or tool result was not used.
    pub strict_script: bool,
    /// Where the package's fixtures and goldens are.
    pub files: TestFiles,
    /// Each test's limits (chapter 07's defaults).
    pub limits: Limits,
    /// Keep each test's recorded tape in its result.
    pub keep_tapes: bool,
    /// How many tests run at once (at least 1); the report is the same for any number.
    pub jobs: usize,
}

impl Default for TestOptions {
    fn default() -> Self {
        TestOptions {
            filter: None,
            update_golden: false,
            strict_script: false,
            files: TestFiles::None,
            limits: Limits::default(),
            keep_tapes: false,
            jobs: 1,
        }
    }
}

/// One test to run.
pub(super) struct Case {
    pub(super) name: String,
    pub(super) entry: Entry,
}

/// Runs the tests of package `package` of `program` (lowered with [`ratio_ir::lower_tests`]).
///
/// # Errors
///
/// When the program holds no such package, or cannot be prepared.
pub fn run(
    program: &ratio_ir::Program,
    package: &str,
    opts: &TestOptions,
) -> Result<TestReport, TestError> {
    let pk = program
        .packages
        .iter()
        .find(|p| p.name == package)
        .ok_or_else(|| TestError::NoPackage(package.to_owned()))?;
    let mut build = Vec::with_capacity(64);
    build.extend_from_slice(&pk.hash);
    // The closure hash folds in every package the entry imports, so editing one (a `--with`
    // package, say) changes the build hash and with it every test's seed.
    build.extend_from_slice(&pk.closure_hash);
    build.extend_from_slice(&pk.overlay_hash);
    let build_hash = ratio_check::sha256(&build);
    let p = crate::prepare(program).map_err(|e| TestError::Prepare(e.to_string()))?;
    let cases = find_cases(program, &pk.modules, &p, opts);
    let tests = execute_cases(&p, &cases, &build_hash, opts);
    let passed = tests
        .iter()
        .filter(|t| t.outcome == TestOutcome::Passed)
        .count();
    Ok(TestReport {
        package: package.to_owned(),
        build_hash: ratio_check::hex(&build_hash),
        failed: tests.len() - passed,
        tests,
        passed,
    })
}

fn find_cases(
    program: &ratio_ir::Program,
    package_modules: &[u32],
    p: &Prepared,
    opts: &TestOptions,
) -> Vec<Case> {
    let entry_module = package_modules.first().copied();
    let mut modules = package_modules.to_vec();
    modules.sort_by(|a, b| {
        program.modules[*a as usize]
            .path
            .cmp(&program.modules[*b as usize].path)
    });
    let mut cases = Vec::new();
    for m in modules {
        let module = &program.modules[m as usize];
        for item in module.items.iter().flatten() {
            let Some(test) = &item.test else {
                continue;
            };
            let name = if Some(m) == entry_module {
                test.clone()
            } else {
                format!("{}::{test}", module.path)
            };
            if opts.filter.as_deref().is_some_and(|f| !name.contains(f)) {
                continue;
            }
            if let Some(entry) = p.find_in(&module.package, &module.path, &item.name) {
                cases.push(Case { name, entry });
            }
        }
    }
    cases
}

fn execute_cases(
    p: &Arc<Prepared>,
    cases: &[Case],
    build_hash: &[u8; 32],
    opts: &TestOptions,
) -> Vec<TestResult> {
    let results: Vec<Mutex<Option<TestResult>>> = cases.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let jobs = opts.jobs.clamp(1, cases.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(case) = cases.get(i) else {
                        break;
                    };
                    let r = run_one(p, i, case, build_hash, opts);
                    *lock(&results[i]) = Some(r);
                }
            });
        }
    });
    results
        .into_iter()
        .filter_map(|r| r.into_inner().unwrap_or_else(PoisonError::into_inner))
        .collect()
}
