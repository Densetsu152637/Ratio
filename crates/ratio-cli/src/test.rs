//! `ratio test` (slice T): checks a package as `ratio check` does, then runs its `test`
//! blocks through the library's runner ([`ratio::test::run`]), each recorded and replayed
//! against the testing host, and prints one line per test (or the JSON report).

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use ratio::test::{TestFiles, TestOptions, TestOutcome, TestReport};

use crate::check::{self, Severity, Target};
use crate::render;

pub const TEST_TEXT: &str = "\
Usage: ratio test <path> | --std <folder or name> [--filter <text>] [--update-golden] [--json]
                  [--keep-tapes <dir>] [--strict-script] [--jobs <n>]
                  [--with <path>]...

Checks the package as `ratio check` does, then runs its `test \"name\" { … }` blocks against
the testing host: model calls answer from `eval.script_model`, tools from `eval.script_tool`,
typed subagents from `eval.script_agent` (no tool and no agent ever runs), and fixtures and
goldens come from the package's folders
(`<dir>/fixtures/<name>.json` and `<dir>/golden/<name>.txt` for a folder package,
`<stem>.fixtures/` and `<stem>.golden/` beside a one-file package). Every test runs twice:
recorded, then replayed from its own tape under a permuted completion order; the two must
agree. Tests of a module other than the entry are named `<module path>::<name>`.

Options:
  --std <arg>       A folder: check and test it as the built-in package `std:<folder name>`,
                    as `ratio check --std` does. Otherwise the name of an embedded built-in
                    package, tested with the library's read-only copies of its fixtures and
                    goldens (`--update-golden` is refused for it).
  --filter <text>   Only the tests whose name contains <text>.
  --update-golden   `eval.golden` writes its file instead of comparing.
  --json            The report as one JSON object: package, build_hash, tests (name, outcome,
                    kind, steps, model_calls, tool_calls, tokens, message, site), passed,
                    failed.
  --keep-tapes <dir> Write each test's recorded tape to <dir>/test@<index>.jsonl, and the
                    test build's hash to <dir>/build_hash.
  --strict-script   A test also fails when a scripted reply or tool result was not used.
  --with <path>     Another package (a folder or file, as <path> is) registered beside the
                    one under test, so its `import user:<name>` resolves (`--std`: as a built-in
                    package). It is checked too; its own tests do not run. May be repeated.
  --jobs <n>        Run n tests at once (default 1); the report is the same for any n.
  --                Every later argument is the path.

Exit status: 0 when every selected test passed, 1 when a test failed or the package has check
errors, 2 for a usage error or a path that cannot be read.
";

struct Args {
    path: Option<String>,
    std: Option<String>,
    opts: TestOptions,
    json: bool,
    keep: Option<String>,
    with: Vec<String>,
}

fn usage(problem: &str) -> u8 {
    eprintln!("ratio test: {problem}\n");
    eprint!("{TEST_TEXT}");
    crate::USAGE
}

fn parse(args: &[String]) -> Result<Args, u8> {
    let mut out = Args {
        path: None,
        std: None,
        opts: TestOptions::default(),
        json: false,
        keep: None,
        with: Vec::new(),
    };
    let mut it = args.iter();
    let mut only_paths = false;
    let value = |it: &mut std::slice::Iter<'_, String>, flag: &str| {
        it.next()
            .cloned()
            .ok_or_else(|| usage(&format!("`{flag}` needs a value")))
    };
    while let Some(a) = it.next() {
        match a.as_str() {
            _ if only_paths => {
                if out.path.replace(a.clone()).is_some() {
                    return Err(usage("give one path"));
                }
            }
            "--" => only_paths = true,
            "--json" => out.json = true,
            "--update-golden" => out.opts.update_golden = true,
            "--strict-script" => out.opts.strict_script = true,
            "--filter" => out.opts.filter = Some(value(&mut it, "--filter")?),
            "--keep-tapes" => {
                out.keep = Some(value(&mut it, "--keep-tapes")?);
                out.opts.keep_tapes = true;
            }
            "--with" => out.with.push(value(&mut it, "--with")?),
            "--std" => out.std = Some(value(&mut it, "--std")?),
            "--jobs" => {
                let n = value(&mut it, "--jobs")?;
                out.opts.jobs = match n.parse::<usize>() {
                    Ok(n) if (1..=64).contains(&n) => n,
                    _ => return Err(usage("`--jobs` takes a number from 1 to 64")),
                };
            }
            "-h" | "--help" => {
                crate::say(TEST_TEXT);
                return Err(crate::CLEAN);
            }
            flag if flag.starts_with('-') && flag.len() > 1 => {
                return Err(usage(&format!("unknown option `{}`", render::clean(flag))));
            }
            path => {
                if out.path.replace(path.to_owned()).is_some() {
                    return Err(usage("give one path"));
                }
            }
        }
    }
    match (&out.path, &out.std) {
        (None, None) => Err(usage("no path given")),
        (Some(_), Some(_)) => Err(usage("give a path or `--std`, not both")),
        _ => Ok(out),
    }
}

/// Runs `ratio test`.
pub fn command(args: &[String]) -> u8 {
    let mut a = match parse(args) {
        Ok(a) => a,
        Err(status) => return status,
    };
    let (report, built) = match select(&mut a) {
        Ok(r) => r,
        Err(status) => return status,
    };
    if let Some(dir) = &a.keep
        && let Err(e) = keep_tapes(Path::new(dir), &report)
    {
        eprintln!("ratio test: --keep-tapes {}: {e}", render::clean(dir));
        return crate::USAGE;
    }
    print(&report, &built, a.json);
    if report.failed > 0 {
        crate::ERRORS
    } else {
        crate::CLEAN
    }
}

/// Runs the tests the arguments select: a package on disk, or a built-in one by name.
fn select(a: &mut Args) -> Result<(TestReport, String), u8> {
    match (&a.path, &a.std) {
        (Some(path), None) => on_disk(path, &a.with, false, &mut a.opts),
        (None, Some(arg)) if Path::new(arg).is_dir() => on_disk(arg, &a.with, true, &mut a.opts),
        (None, Some(name)) => {
            if !a.with.is_empty() {
                return Err(usage("`--with` needs a folder or file package under test"));
            }
            builtin(name, &a.opts)
        }
        _ => Err(usage("give a path or `--std`")),
    }
}

/// Runs the tests of the built-in package `name`.
fn builtin(name: &str, opts: &TestOptions) -> Result<(TestReport, String), u8> {
    if !ratio::std_packages().iter().any(|p| p.name == name) {
        eprintln!(
            "ratio test: `{}` is neither a folder nor a built-in package",
            render::clean(name)
        );
        return Err(crate::USAGE);
    }
    ratio::test::run_std(name, opts)
        .map(|r| (r, name.to_owned()))
        .map_err(|e| {
            eprintln!(
                "ratio test: std:{}: {}",
                render::clean(name),
                render::clean(&e.to_string())
            );
            crate::ERRORS
        })
}

/// The package at `path` and the `--with` packages beside it, in that order.
fn targets_of(path: &str, with: &[String]) -> Result<Vec<Target>, u8> {
    let first = check::target(path).map_err(|problem| {
        eprintln!(
            "ratio test: {}: {}",
            render::clean(&problem.path),
            render::clean(&problem.reason)
        );
        crate::USAGE
    })?;
    let others = with.iter().map(|w| {
        check::target(w).map_err(|problem| {
            eprintln!(
                "ratio test: --with {}: {}",
                render::clean(&problem.path),
                render::clean(&problem.reason)
            );
            crate::USAGE
        })
    });
    std::iter::once(Ok(first)).chain(others).collect()
}

/// Prints the errors that stop the tests from running; the status they end with.
fn refuse(errors: &[&check::Finding], internal: &[String]) -> u8 {
    let mut out = std::io::stderr().lock();
    for f in errors {
        let _ = out.write_all(render::human(f).as_bytes());
    }
    for problem in internal {
        let _ = writeln!(
            out,
            "ratio test: internal error: {}",
            render::clean(problem)
        );
    }
    let _ = writeln!(
        out,
        "ratio test: the package has {} error{}; no test ran",
        errors.len(),
        if errors.len() == 1 { "" } else { "s" }
    );
    if internal.is_empty() {
        crate::ERRORS
    } else {
        crate::USAGE
    }
}

/// Checks the package at `path`, printing its diagnostics, then runs its tests.
fn on_disk(
    path: &str,
    with: &[String],
    std: bool,
    opts: &mut TestOptions,
) -> Result<(TestReport, String), u8> {
    let targets = targets_of(path, with)?;
    let (findings, internal) = check::check_all(&targets, std);
    let errors: Vec<_> = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .collect();
    if !errors.is_empty() || !internal.is_empty() {
        return Err(refuse(&errors, &internal));
    }
    let target = &targets[0];
    opts.files = files_of(target);
    let Some(loaded) = check::load_with(&targets, std) else {
        eprintln!("ratio test: {}: not a package folder", render::clean(path));
        return Err(crate::USAGE);
    };
    match ratio::test::run(&loaded, opts) {
        Ok(r) => Ok((r, target.given.clone())),
        Err(e) => {
            eprintln!(
                "ratio test: {}: {}",
                render::clean(path),
                render::clean(&e.to_string())
            );
            Err(crate::ERRORS)
        }
    }
}

/// Where a target's fixtures and goldens are: in its folder for a folder package, beside it
/// for a one-file package.
fn files_of(t: &Target) -> TestFiles {
    if t.folder {
        TestFiles::folder(&t.root)
    } else {
        TestFiles::one_file(&t.root, t.entry.stem())
    }
}

fn keep_tapes(dir: &Path, report: &TestReport) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("build_hash"), format!("{}\n", report.build_hash))?;
    report
        .tests
        .iter()
        .enumerate()
        .filter_map(|(i, t)| Some((i, t.tape.as_ref()?)))
        .try_for_each(|(i, tape)| std::fs::write(dir.join(format!("test@{i}.jsonl")), tape))
}

/// One test's lines of the human report.
fn test_text(t: &ratio::test::TestResult) -> String {
    let mut text = String::new();
    match t.outcome {
        TestOutcome::Passed => {
            let _ = writeln!(text, "ok    {}", render::clean_text(&t.name));
        }
        outcome => {
            // The message is the package's (and may hold a model's text): each line cleaned.
            let message = t.message.as_deref().unwrap_or_default();
            let mut lines = message.lines();
            let _ = writeln!(
                text,
                "{} {}: {}{}",
                if outcome == TestOutcome::Error {
                    "error"
                } else {
                    "FAIL "
                },
                render::clean_text(&t.name),
                t.kind
                    .as_deref()
                    .map_or(String::new(), |k| format!("{k}: ")),
                render::clean_text(lines.next().unwrap_or_default()),
            );
            text.extend(lines.map(|line| {
                format!(
                    "      {}
",
                    render::clean_text(line)
                )
            }));
            if let Some(site) = &t.site {
                let _ = writeln!(text, "      at {}", render::clean(site));
            }
        }
    }
    text
}

fn print(report: &TestReport, shown: &str, json: bool) {
    if json {
        crate::say(&format!("{}\n", report.to_json()));
        return;
    }
    let text: String = report.tests.iter().map(test_text).collect();
    crate::say(&text);
    eprintln!(
        "ratio test: {}: {} passed, {} failed (build {})",
        render::clean(shown),
        report.passed,
        report.failed,
        &report.build_hash[..12.min(report.build_hash.len())]
    );
}
