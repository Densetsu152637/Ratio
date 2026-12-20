//! `ratio`, the command-line tool for Ratio sources.
//!
//! `ratio check` parses, resolves, type-checks and taint-checks packages and prints their
//! diagnostics; `ratio lint` (stage L) adds advice about style and suspicious patterns and can
//! apply fixes; `ratio test` (slice T) runs a package's `test` blocks against the testing host;
//! `ratio --version` and `ratio help` describe the tool. `ratio run` is reserved for a later
//! stage. The arguments are parsed by hand: the tool has
//! no dependency beyond the `ratio` library.

mod check;
mod eval;
mod fsreg;
mod lint;
mod render;
mod test;

use std::io::Write as _;
use std::process::ExitCode;

/// Clean, or only warnings.
const CLEAN: u8 = 0;
/// At least one error diagnostic.
const ERRORS: u8 = 1;
/// A usage error, or a path that names no package (I/O).
const USAGE: u8 = 2;

const USAGE_TEXT: &str = "\
ratio: the Ratio language tool

Usage:
  ratio check [--json] [--std] <path>...
                                  Check .ratio packages: parse, names, types and taint
  ratio lint [options] <path>...  Advice on style, unused names and suspicious patterns
                                  (see `ratio help lint`)
  ratio test [options] <path> | --std <folder or name>
                                  Run a package's `test` blocks against the testing host
  ratio eval [options] <suite.json>
                                  Run a scored suite against scripted replies or tapes
  ratio doc --dialect lite        Print the Lite dialect's reference (at most 2,000 tokens)
  ratio help [<command>]          Show this help, or a command's
  ratio --version                 Show the ratio-lang version, spec draft and stage

Exit status: 0 when clean (warnings allowed), 1 when there are errors, 2 for a usage error
or a path that cannot be read.

Planned: `ratio run` (a later stage).
";

const CHECK_TEXT: &str = "\
Usage: ratio check [--json] [--std] <path>...

Checks each path as a `user:` package (with --std, a built-in `std:` package) and prints its diagnostics (syntax P, names N, types and
taint C) as `file:line:col: severity CODE: message` with the source line and a caret.

A path is a .ratio file, whose folder is the package's source root, or a folder holding a
package, whose entry is main.ratio, else the only .ratio file there with a `meta` block.
Imports by path stay inside the source root; links are refused. Packages named together may
import one another as `user:<name>` (a folder's name, or a file's name without `.ratio`).
A `std:` import finds the packages embedded in the library (the `std/` folder of the repository).

Options:
  --std    Check each folder as the built-in package `std:<folder name>`, as `std/<name>` is
           embedded: the entry is main.ratio, the package may import only `std:` packages (the
           others named with it, and the embedded ones; a folder shadows the embedded package
           of its name), and its `meta` must be `name: \"std:<folder name>\"`, a `version`
           (MAJOR.MINOR.PATCH) and a `description`. Layout and manifest problems print as
           `std-layout` and `std-manifest` errors. Only folders are accepted.
  --json   One JSON object per diagnostic and line: file, line, column, end_line,
           end_column, severity, code, message.
  --       Every later argument is a path.

Exit status: 0 when clean (warnings allowed), 1 when there are errors, 2 for a usage error
or a path that cannot be read.
";

const DOC_TEXT: &str = "Usage: ratio doc --dialect lite

Prints the reference of the Lite dialect (`meta { dialect: lite }`, chapter 02, \"Dialects\"): every
built-in the dialect admits with its signature, generated from the checker's own tables, so it
cannot drift from them. A model writing a Lite harness is shown this instead of the chapters.

Exit status: 0, or 2 for a usage error.
";

fn main() -> ExitCode {
    let mut args = Vec::new();
    for arg in std::env::args_os().skip(1) {
        match arg.into_string() {
            Ok(text) => args.push(text),
            Err(raw) => {
                // An argument the tool cannot name in its output: refused, shown as best it can.
                eprintln!(
                    "ratio: an argument is not valid UTF-8: {}",
                    render::clean(&raw.to_string_lossy())
                );
                return ExitCode::from(USAGE);
            }
        }
    }
    ExitCode::from(run(&args))
}

fn run(args: &[String]) -> u8 {
    let Some(first) = args.first() else {
        eprint!("{USAGE_TEXT}");
        return USAGE;
    };
    match first.as_str() {
        "check" => check_command(&args[1..]),
        "test" => test::command(&args[1..]),
        "eval" => eval::command(&args[1..]),
        "help" | "--help" | "-h" => help(args.get(1).map(String::as_str)),
        "--version" | "-V" | "version" => {
            say(&format!(
                "ratio {} (spec draft {}, stage {})\n",
                ratio::VERSION,
                ratio::SPEC_DRAFT,
                ratio::STAGE
            ));
            CLEAN
        }
        "lint" => lint::command(&args[1..]),
        "doc" => doc_command(&args[1..]),
        "run" => not_yet("run", "a later stage"),
        other => {
            eprintln!("ratio: unknown command `{}`\n", render::clean(other));
            eprint!("{USAGE_TEXT}");
            USAGE
        }
    }
}

fn help(topic: Option<&str>) -> u8 {
    match topic {
        None => {
            say(USAGE_TEXT);
            CLEAN
        }
        Some("check") => {
            say(CHECK_TEXT);
            CLEAN
        }
        Some("test") => {
            say(test::TEST_TEXT);
            CLEAN
        }
        Some("eval") => {
            say(eval::EVAL_TEXT);
            CLEAN
        }
        Some("doc") => {
            say(DOC_TEXT);
            CLEAN
        }
        Some("lint") => {
            say(lint::LINT_TEXT);
            CLEAN
        }
        Some("run") => {
            say("`ratio run` is not implemented yet (a later stage).\n");
            CLEAN
        }
        Some(other) => {
            eprintln!("ratio: no help for `{}`\n", render::clean(other));
            eprint!("{USAGE_TEXT}");
            USAGE
        }
    }
}

fn not_yet(cmd: &str, when: &str) -> u8 {
    eprintln!("ratio: `ratio {cmd}` is not implemented yet ({when})");
    USAGE
}

fn check_command(args: &[String]) -> u8 {
    let mut json = false;
    let mut std = false;
    let mut paths: Vec<&str> = Vec::new();
    let mut only_paths = false;
    for a in args {
        match a.as_str() {
            _ if only_paths => paths.push(a),
            "--" => only_paths = true,
            "--json" => json = true,
            "--std" => std = true,
            "-h" | "--help" => {
                say(CHECK_TEXT);
                return CLEAN;
            }
            flag if flag.starts_with('-') && flag.len() > 1 => {
                eprintln!("ratio check: unknown option `{}`\n", render::clean(flag));
                eprint!("{CHECK_TEXT}");
                return USAGE;
            }
            path => paths.push(path),
        }
    }
    if paths.is_empty() {
        eprintln!("ratio check: no path given\n");
        eprint!("{CHECK_TEXT}");
        return USAGE;
    }
    let mut status = CLEAN;
    let mut targets = Vec::new();
    for p in paths {
        match check::target(p) {
            Ok(t) => targets.push(t),
            Err(problem) => {
                eprintln!(
                    "ratio check: {}: {}",
                    render::clean(&problem.path),
                    render::clean(&problem.reason)
                );
                status = USAGE;
            }
        }
    }
    let (findings, internal) = check::check_all(&targets, std);
    let mut out = std::io::stdout().lock();
    let mut errors = 0usize;
    let mut warnings = 0usize;
    for f in &findings {
        match f.severity {
            check::Severity::Error => errors += 1,
            check::Severity::Warning => warnings += 1,
        }
        let text = if json {
            format!("{}\n", render::json(f))
        } else {
            render::human(f)
        };
        if out.write_all(text.as_bytes()).is_err() {
            // The reader went away (a closed pipe): the status still says what was found.
            break;
        }
    }
    let _ = out.flush();
    for problem in &internal {
        eprintln!(
            "ratio check: internal error in the checker's built-in table: {}",
            render::clean(problem)
        );
    }
    if !json && !targets.is_empty() {
        eprintln!(
            "ratio check: {} package{}: {errors} error{}, {warnings} warning{}",
            targets.len(),
            plural(targets.len()),
            plural(errors),
            plural(warnings)
        );
    }
    if !internal.is_empty() {
        status = USAGE;
    } else if errors > 0 && status == CLEAN {
        status = ERRORS;
    }
    status
}

/// `ratio doc --dialect lite`: the Lite reference, generated from the checker's tables.
fn doc_command(args: &[String]) -> u8 {
    match args {
        [flag, value] if flag == "--dialect" && value == "lite" => {
            say(&ratio::checker::dialect::lite_reference());
            CLEAN
        }
        [flag] if flag == "-h" || flag == "--help" => {
            say(DOC_TEXT);
            CLEAN
        }
        _ => {
            eprintln!(
                "ratio doc: expected `--dialect lite`
"
            );
            eprint!("{DOC_TEXT}");
            USAGE
        }
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// Prints to standard output, ignoring a closed pipe.
fn say(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    let _ = out.flush();
}
