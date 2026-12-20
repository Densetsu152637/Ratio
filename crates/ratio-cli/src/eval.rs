//! `ratio eval` (slice T): runs a scored suite of a package against the testing
//! host (each task answered from its `ratio_fixtures.model`) or against recorded tapes, prints
//! the report, and compares it with a baseline report.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ratio::suite::{RunHost, ScorerSpec, Suite, Summary};

use crate::check::{self, Severity};
use crate::render;

pub const EVAL_TEXT: &str = "\
Usage: ratio eval <suite.json> [--harness <path>] [--host scripted | --replay <dir>]
                  [--baseline <report>] [--keep-tapes <dir>] [--json] [--no-wall]

Runs a scored suite: every task of the suite's task file (JSON Lines: id, text,
ratio_fixtures, expected) `runs` times through the package's `@turn` or `@task` entry, each
run scored by the suite's scorer, a public `fn(task: EvalTask, run: RunRecord) -> Float` of a
separate package (`\"<path>#<function>\"`, the path relative to the suite file, pinned in the
report by its hash), or by the run's own `eval.score`s (`\"self\"`). Live scoring is the
engine's (`imperium run --suite`); this command answers every model call from a script or a
tape.

Options:
  --harness <path>   The package under test (default: the folder holding the suite's `evals/`).
  --host scripted    Answer each task from its `ratio_fixtures.model`, a list of scripted
                     replies (the default).
  --replay <dir>     Replay `<dir>/<task id>.<run>.jsonl` strictly instead.
  --keep-tapes <dir> Write each run's tape there, named as `--replay` reads them.
  --baseline <file>  Compare with an earlier report: tasks improved, regressed and unchanged,
                     the exact sign test, and the ratios of mean cost and tokens with a
                     bootstrap interval. Two reports compare only when their task set,
                     scorer, runs, pass_at, limits and budget are equal.
  --json             The report (and the comparison) as JSON, one object per line.
  --no-wall          Leave wall times out (the same tapes then give the same report).

Exit status: 0 when the suite ran, 1 when the package or scorer has errors or a baseline does
not compare, 2 for a usage error or a file that cannot be read.
";

#[derive(Default)]
struct Args {
    suite: Option<String>,
    harness: Option<String>,
    replay: Option<String>,
    baseline: Option<String>,
    keep: Option<String>,
    json: bool,
    walls: bool,
}

fn usage(problem: &str) -> u8 {
    eprintln!("ratio eval: {problem}\n");
    eprint!("{EVAL_TEXT}");
    crate::USAGE
}

fn parse(args: &[String]) -> Result<Args, u8> {
    let mut a = Args {
        walls: true,
        ..Args::default()
    };
    let mut it = args.iter();
    let value = |it: &mut std::slice::Iter<'_, String>, flag: &str| {
        it.next()
            .cloned()
            .ok_or_else(|| usage(&format!("`{flag}` needs a value")))
    };
    while let Some(x) = it.next() {
        match x.as_str() {
            "--json" => a.json = true,
            "--no-wall" => a.walls = false,
            "--harness" => a.harness = Some(value(&mut it, "--harness")?),
            "--replay" => a.replay = Some(value(&mut it, "--replay")?),
            "--baseline" => a.baseline = Some(value(&mut it, "--baseline")?),
            "--keep-tapes" => a.keep = Some(value(&mut it, "--keep-tapes")?),
            "--host" => {
                if value(&mut it, "--host")? != "scripted" {
                    return Err(usage(
                        "`--host` takes `scripted`: live hosts are the engine's (`imperium run --suite`)",
                    ));
                }
            }
            "-h" | "--help" => {
                crate::say(EVAL_TEXT);
                return Err(crate::CLEAN);
            }
            flag if flag.starts_with('-') && flag.len() > 1 => {
                return Err(usage(&format!("unknown option `{}`", render::clean(flag))));
            }
            path => {
                if a.suite.replace(path.to_owned()).is_some() {
                    return Err(usage("give one suite file"));
                }
            }
        }
    }
    if a.suite.is_none() {
        return Err(usage("no suite file given"));
    }
    if a.replay.is_some() && a.keep.is_some() {
        return Err(usage("`--replay` and `--keep-tapes` do not go together"));
    }
    Ok(a)
}

fn read(path: &Path) -> Result<String, u8> {
    std::fs::read_to_string(path).map_err(|e| {
        eprintln!(
            "ratio eval: {}: {}",
            render::clean(&path.display().to_string()),
            render::clean(&e.to_string())
        );
        crate::USAGE
    })
}

/// Reads the task file at `path`; one that does not parse, or holds no task, is refused here,
/// naming the file.
fn read_tasks(path: &Path) -> Result<String, u8> {
    let text = read(path)?;
    if let Err(e) = ratio::suite::parse_tasks(&text) {
        eprintln!(
            "ratio eval: {}: {}",
            render::clean(&path.display().to_string()),
            render::clean_text(&e)
        );
        return Err(crate::ERRORS);
    }
    Ok(text)
}

/// Loads and checks the package at `path`, printing its errors; with the folder its sources
/// are read from, as the file system names it (two paths to one package give one folder).
fn load(path: &str) -> Result<(ratio::Loaded, PathBuf), u8> {
    let target = check::target(path).map_err(|p| {
        eprintln!(
            "ratio eval: {}: {}",
            render::clean(&p.path),
            render::clean(&p.reason)
        );
        crate::USAGE
    })?;
    let (findings, internal) = check::check_all(std::slice::from_ref(&target), false);
    let errors: Vec<_> = findings
        .iter()
        .filter(|f| f.severity == Severity::Error)
        .collect();
    if !errors.is_empty() || !internal.is_empty() {
        for f in &errors {
            eprint!("{}", render::human(f));
        }
        eprintln!(
            "ratio eval: {}: the package has errors",
            render::clean(path)
        );
        return Err(crate::ERRORS);
    }
    let root = std::fs::canonicalize(&target.root).unwrap_or_else(|_| target.root.clone());
    let loaded = check::load(&target, false).ok_or(crate::USAGE)?;
    Ok((loaded, root))
}

/// Runs `ratio eval`.
pub fn command(args: &[String]) -> u8 {
    match run(args) {
        Ok(()) => crate::CLEAN,
        Err(status) => status,
    }
}

/// The package under test: the `--harness` given, else the folder holding the suite's `evals/`.
fn harness_path(a: &Args, dir: &Path, in_evals: bool) -> Result<String, u8> {
    match &a.harness {
        Some(h) => Ok(h.clone()),
        None if in_evals => Ok(dir.join("..").display().to_string()),
        None => Err(usage(
            "no `--harness`, and the suite is not in a package's `evals/`",
        )),
    }
}

/// Loads the suite's scorer package, or `None` when the runs score themselves.
fn scorer_of(
    spec: &ScorerSpec,
    dir: &Path,
    harness_root: &Path,
) -> Result<Option<ratio::suite::Scorer>, u8> {
    let ScorerSpec::Package { path, function } = spec else {
        return Ok(None);
    };
    let full = dir.join(path).display().to_string();
    let (loaded, scorer_root) = load(&full)?;
    // The package under test must not grade itself: its own folder is not a scorer.
    if scorer_root == harness_root {
        eprintln!(
            "ratio eval: the scorer `{}` has the same source folder as the package under test; a scorer is a separate package (or use `\"self\"`)",
            render::clean(path)
        );
        return Err(crate::USAGE);
    }
    ratio::suite::scorer(&loaded, path, function)
        .map(Some)
        .map_err(|e| {
            eprintln!("ratio eval: the scorer: {}", render::clean(&e.to_string()));
            crate::ERRORS
        })
}

/// What answers the model calls: the tapes of `--replay`, else the scripted replies.
fn host_of(a: &Args) -> RunHost {
    match &a.replay {
        Some(r) => {
            let root = PathBuf::from(r);
            RunHost::Replay(Arc::new(move |id: &str, run: u32| {
                if !ratio::test::valid_name(id) {
                    return None;
                }
                std::fs::read_to_string(root.join(format!("{id}.{run}.jsonl"))).ok()
            }))
        }
        None => RunHost::Scripted {
            keep: a.keep.is_some(),
        },
    }
}

fn run(args: &[String]) -> Result<(), u8> {
    let a = parse(args)?;
    let suite_path = PathBuf::from(a.suite.as_deref().unwrap_or_default());
    let suite = Suite::parse(&read(&suite_path)?).map_err(|e| {
        eprintln!("ratio eval: the suite: {}", render::clean(&e));
        crate::USAGE
    })?;
    let dir = suite_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let in_evals = std::fs::canonicalize(&dir)
        .ok()
        .and_then(|d| d.file_name().map(|n| n == "evals"))
        .unwrap_or(false);
    let tasks_text = read_tasks(&dir.join(&suite.tasks))?;
    let harness = harness_path(&a, &dir, in_evals)?;
    let (loaded, harness_root) = load(&harness)?;
    let (program, package, hash) = ratio::suite::prepare_loaded(&loaded).map_err(|e| {
        eprintln!(
            "ratio eval: {}: {}",
            render::clean(&harness),
            render::clean(&e.to_string())
        );
        crate::ERRORS
    })?;
    let scorer = scorer_of(&suite.scorer, &dir, &harness_root)?;
    let host = host_of(&a);
    let report = ratio::suite::run(
        &program,
        &package,
        hash,
        &suite,
        &tasks_text,
        scorer.as_ref(),
        &host,
    )
    .map_err(|e| {
        eprintln!("ratio eval: {}", render::clean_text(&e));
        crate::ERRORS
    })?;
    if let Some(k) = &a.keep {
        keep(Path::new(k), &report).map_err(|e| {
            eprintln!("ratio eval: --keep-tapes {}: {e}", render::clean(k));
            crate::USAGE
        })?;
    }
    let text = report.to_json(a.walls);
    if a.json {
        crate::say(&format!("{text}\n"));
    } else {
        print_human(&report, a.walls);
    }
    match &a.baseline {
        Some(b) => compare_with(b, &text, a.json),
        None => Ok(()),
    }
}

/// Compares the report `text` with the baseline report in the file `baseline`, and prints it.
fn compare_with(baseline: &str, text: &str, json: bool) -> Result<(), u8> {
    let base = Summary::parse(&read(Path::new(baseline))?).map_err(|e| {
        eprintln!("ratio eval: the baseline: {}", render::clean(&e));
        crate::USAGE
    })?;
    let new = Summary::parse(text).map_err(|e| {
        eprintln!("ratio eval: internal error: {}", render::clean(&e));
        crate::USAGE
    })?;
    let cmp = ratio::suite::compare(&base, &new).map_err(|e| {
        eprintln!("ratio eval: {}", render::clean(&e));
        crate::ERRORS
    })?;
    if json {
        crate::say(&format!("{}\n", cmp.to_json()));
    } else {
        crate::say(&cmp.to_text(&render::clean_text));
    }
    Ok(())
}

fn keep(dir: &Path, report: &ratio::suite::SuiteReport) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    report.tasks.iter().try_for_each(|t| {
        if !ratio::test::valid_name(&t.id) {
            return Err(std::io::Error::other(format!(
                "the task id `{}` cannot name a file",
                render::clean_text(&t.id)
            )));
        }
        t.runs
            .iter()
            .filter_map(|r| Some((r.index, r.tape.as_ref()?)))
            .try_for_each(|(index, tape)| {
                std::fs::write(dir.join(format!("{}.{index}.jsonl", t.id)), tape)
            })
    })
}

fn print_human(report: &ratio::suite::SuiteReport, walls: bool) {
    crate::say(&report.to_text(walls, &render::clean_text));
}
