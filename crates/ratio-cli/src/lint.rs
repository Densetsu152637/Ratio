//! `ratio lint`: runs the check front end, prints its diagnostics unchanged (except that the
//! checker warnings with a lint name take the level lint gives them), then the lint findings of
//! every package that checks clean; with `--fix`, applies fixes.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use ratio::lint::{self as rl, Applicability, Config, Level, Options, registry};
use ratio::{
    Loader, PackageId, PackageName, QualifiedName, Registry, RegistryError, RelPath, Source,
    StdRegistry,
};

use crate::check::{self, Finding, Severity, Target};
use crate::render;
use crate::{CLEAN, ERRORS, USAGE, plural, say};

pub const LINT_TEXT: &str = "\
Usage: ratio lint [--json] [--std] [--config <file> | --no-config]
                  [--allow <name|code>]... [--warn <name|code>]... [--deny <name|code>]...
                  [--max-warnings <n>] [--fix [--dry-run] [--fix-suggested]] <path>...
       ratio lint --list [--json]
       ratio lint --explain <name|code>

Checks each path as `ratio check` does and prints its diagnostics, then, for each package that
checks clean, the lint findings: advice about style, unused names, suspicious patterns and trust
hygiene. Lint never changes what `ratio check` accepts. A package with any error gets nothing more.

Levels are allow, info, warn and deny. A finding is silenced by `@allow(lint_name)` on its item.
`ratio-lint.json` at the package root sets levels per lint and per path; the command line beats
it and `@allow`.

Options:
  --std            Check each folder as the built-in package `std:<folder name>` (as `ratio check`).
  --json           One JSON object per finding and line, then one `summary` object.
  --config <file>  Use this configuration instead of the package's `ratio-lint.json`.
  --no-config      Ignore `ratio-lint.json`.
  --allow, --warn, --deny <name|code>
                   Set a lint's level (a lint name such as `unused_item`, or a code such as `W0013`).
  --max-warnings <n>
                   Exit 1 when there are more than n `warn` findings.
  --fix            Apply the `safe` fixes (needs a clean check; never on `--std`), in rounds until
                   none applies (at most 8), then write all of a package's changed files or
                   none. Files whose package IR hash changed are listed: approvals pinned to a
                   hash must be renewed.
  --dry-run        With --fix, print the changes as a diff (on standard error with --json) and
                   write nothing.
  --fix-suggested  With --fix, apply `suggested` fixes too.
  --list           Print every rule and exit.
  --explain <x>    Print one rule's documentation and exit.
  --               Every later argument is a path.

Exit status: 0 when there is no check error, no `deny` finding and warnings are within
--max-warnings; 1 for a check error, a `deny` finding, too many warnings or a fix abandoned;
2 for a usage error, a bad configuration, an unreadable path or an unknown name to --explain.
";

const MAX_CONFIG_READ: u64 = rl::MAX_CONFIG_BYTES as u64;

#[derive(Default)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent command-line flags"
)]
struct Args {
    json: bool,
    std: bool,
    config: Option<String>,
    no_config: bool,
    levels: Vec<(Level, String)>,
    max_warnings: Option<usize>,
    fix: bool,
    dry_run: bool,
    fix_suggested: bool,
    list: bool,
    explain: Option<String>,
    paths: Vec<String>,
}

fn parse(args: &[String]) -> Result<Option<Args>, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    let mut only_paths = false;
    while let Some(arg) = it.next() {
        let mut value = |flag: &str| {
            it.next()
                .cloned()
                .ok_or_else(|| format!("`{flag}` needs a value"))
        };
        match arg.as_str() {
            _ if only_paths => a.paths.push(arg.clone()),
            "--" => only_paths = true,
            "--json" => a.json = true,
            "--std" => a.std = true,
            "--no-config" => a.no_config = true,
            "--fix" => a.fix = true,
            "--dry-run" => a.dry_run = true,
            "--fix-suggested" => a.fix_suggested = true,
            "--list" => a.list = true,
            "--config" => a.config = Some(value("--config")?),
            "--explain" => a.explain = Some(value("--explain")?),
            "--allow" => a.levels.push((Level::Allow, value("--allow")?)),
            "--warn" => a.levels.push((Level::Warn, value("--warn")?)),
            "--deny" => a.levels.push((Level::Deny, value("--deny")?)),
            "--max-warnings" => {
                let text = value("--max-warnings")?;
                a.max_warnings = Some(
                    text.parse()
                        .map_err(|_| format!("`{text}` is not a number"))?,
                );
            }
            "-h" | "--help" => return Ok(None),
            flag if flag.starts_with('-') && flag.len() > 1 => {
                return Err(format!("unknown option `{}`", render::clean(flag)));
            }
            path => a.paths.push(path.to_owned()),
        }
    }
    if a.no_config && a.config.is_some() {
        return Err("`--config` and `--no-config` cannot be used together".to_owned());
    }
    if (a.dry_run || a.fix_suggested) && !a.fix {
        return Err("`--dry-run` and `--fix-suggested` need `--fix`".to_owned());
    }
    if a.fix && a.std {
        return Err("`--fix` never runs on `std:` packages".to_owned());
    }
    Ok(Some(a))
}

pub fn command(args: &[String]) -> u8 {
    let a = match parse(args) {
        Ok(Some(a)) => a,
        Ok(None) => {
            say(LINT_TEXT);
            return CLEAN;
        }
        Err(problem) => {
            eprintln!("ratio lint: {problem}\n");
            eprint!("{LINT_TEXT}");
            return USAGE;
        }
    };
    if let Some(name) = &a.explain {
        return explain(name);
    }
    if a.list {
        list(a.json);
        return CLEAN;
    }
    if a.paths.is_empty() {
        eprintln!("ratio lint: no path given\n");
        eprint!("{LINT_TEXT}");
        return USAGE;
    }
    run(&a)
}

fn lint_name_of(text: &str) -> Option<&'static str> {
    registry::rule(text)
        .map(|r| r.name)
        .or_else(|| registry::checker_lint(text).map(|c| c.name))
}

fn explain(name: &str) -> u8 {
    if let Some(r) = registry::rule(name) {
        let mut out = format!(
            "{} {}  (default {}, needs {}, fix {})\n\n{}\n\n{}\n",
            r.code,
            r.name,
            r.level.as_str(),
            r.needs.as_str(),
            r.fix.as_str(),
            r.summary,
            r.docs
        );
        if !r.example.is_empty() {
            let _ = write!(
                out,
                "\nExample:\n    {}\n",
                r.example.replace('\n', "\n    ")
            );
        }
        if let Some(c) = r.nearest_c {
            let _ = writeln!(out, "\nNearest checker code: {c}");
        }
        let _ = writeln!(out, "\nSilence it with `@allow({})` on the item.", r.name);
        say(&out);
        return CLEAN;
    }
    if let Some(c) = registry::checker_lint(name) {
        say(&format!(
            "{} {}  (a checker warning; configurable here)\n\n{}\n\nThe checker reports it; at the level lint gives it, lint's line replaces the checker's.\n",
            c.code, c.name, c.summary
        ));
        return CLEAN;
    }
    eprintln!("ratio lint: no lint `{}`", render::clean(name));
    USAGE
}

fn list(json: bool) {
    let mut out = String::new();
    for r in registry::RULES {
        if json {
            let _ = writeln!(
                out,
                "{{\"code\":{},\"lint\":{},\"kind\":\"rule\",\"default_level\":{},\"needs\":{},\"fix\":{},\"nearest_c\":{},\"summary\":{}}}",
                render::string(r.code),
                render::string(r.name),
                render::string(r.level.as_str()),
                render::string(r.needs.as_str()),
                render::string(r.fix.as_str()),
                r.nearest_c
                    .map_or_else(|| "null".to_owned(), render::string),
                render::string(r.summary)
            );
        } else {
            let _ = writeln!(
                out,
                "{}  {:<30} {:<5} {:<7} {:<9} {}",
                r.code,
                r.name,
                r.level.as_str(),
                r.needs.as_str(),
                r.fix.as_str(),
                r.summary
            );
        }
    }
    for c in registry::CHECKER_LINTS {
        if json {
            let _ = writeln!(
                out,
                "{{\"code\":{},\"lint\":{},\"kind\":\"checker\",\"default_level\":\"warn\",\"needs\":\"derived\",\"fix\":\"none\",\"nearest_c\":{},\"summary\":{}}}",
                render::string(c.code),
                render::string(c.name),
                render::string(c.code),
                render::string(c.summary)
            );
        } else {
            let _ = writeln!(
                out,
                "{}  {:<30} warn  checker none      {}",
                c.code, c.name, c.summary
            );
        }
    }
    say(&out);
}

/// The options for one package: its `ratio-lint.json` (or the one given), then the command line.
fn options_for(a: &Args, root: &Path) -> Result<Options, String> {
    let config = if a.no_config {
        Config::default()
    } else {
        let path = match &a.config {
            Some(given) => Path::new(given).to_path_buf(),
            None => root.join("ratio-lint.json"),
        };
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() => {
                if meta.len() > MAX_CONFIG_READ {
                    return Err(format!(
                        "{}: the configuration is over {} bytes",
                        render::clean(&path.display().to_string()),
                        rl::MAX_CONFIG_BYTES
                    ));
                }
                let text = std::fs::read_to_string(&path)
                    .map_err(|e| format!("{}: {e}", render::clean(&path.display().to_string())))?;
                Config::parse(&text).map_err(|e| {
                    format!(
                        "{}: {}",
                        render::clean(&path.display().to_string()),
                        render::clean(&e.to_string())
                    )
                })?
            }
            Ok(_) => {
                return Err(format!(
                    "{}: the configuration is not a plain file",
                    render::clean(&path.display().to_string())
                ));
            }
            Err(e) if a.config.is_none() && e.kind() == std::io::ErrorKind::NotFound => {
                Config::default()
            }
            Err(e) => {
                return Err(format!(
                    "{}: {e}",
                    render::clean(&path.display().to_string())
                ));
            }
        }
    };
    let overrides = a
        .levels
        .iter()
        .map(|(level, text)| {
            lint_name_of(text)
                .map(|name| (name.to_owned(), *level))
                .ok_or_else(|| format!("no lint `{}`", render::clean(text)))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(Options { config, overrides })
}

fn word(level: Level) -> &'static str {
    match level {
        Level::Info => "info",
        Level::Deny => "error",
        Level::Allow | Level::Warn => "warning",
    }
}

#[derive(Default)]
struct Counts {
    files: usize,
    info: usize,
    warn: usize,
    deny: usize,
    silenced: usize,
    fixed: usize,
    check_errors: usize,
    hash_changed: Vec<String>,
}

fn edits_json(fix: &rl::Fix) -> String {
    let edits: Vec<String> = fix
        .edits
        .iter()
        .map(|e| {
            format!(
                "{{\"start\":{},\"end\":{},\"replacement\":{}}}",
                e.start,
                e.end,
                render::string(&e.replacement)
            )
        })
        .collect();
    format!(
        "{{\"applicability\":{},\"edits\":[{}]}}",
        render::string(fix.applicability.as_str()),
        edits.join(",")
    )
}

/// Standard output, which stops taking text after the first failed write (a closed pipe).
struct Sink {
    out: std::io::StdoutLock<'static>,
    open: bool,
}

impl Sink {
    fn new() -> Self {
        Sink {
            out: std::io::stdout().lock(),
            open: true,
        }
    }

    /// Writes the text `make` builds, unless an earlier write failed.
    fn emit(&mut self, make: impl FnOnce() -> String) {
        if self.open {
            self.open = self.out.write_all(make().as_bytes()).is_ok();
        }
    }
}

/// The target a printed file name belongs to: the longest root that prefixes it (the first of
/// equally long ones).
fn target_of(targets: &[Target], file: &str) -> Option<usize> {
    targets
        .iter()
        .enumerate()
        .filter(|(_, t)| t.root_shown.is_empty() || file.starts_with(&format!("{}/", t.root_shown)))
        .min_by_key(|(_, t)| std::cmp::Reverse(t.root_shown.len()))
        .map(|(i, _)| i)
}

/// The packages the paths name; a path that names none is reported and sets `status`.
fn targets_named(a: &Args, status: &mut u8) -> Vec<Target> {
    a.paths
        .iter()
        .filter_map(|p| match check::target(p) {
            Ok(t) => Some(t),
            Err(problem) => {
                eprintln!(
                    "ratio lint: {}: {}",
                    render::clean(&problem.path),
                    render::clean(&problem.reason)
                );
                *status = USAGE;
                None
            }
        })
        .collect()
}

/// How one checker finding is shown, counting it: the severity word and the lint name its
/// warning carries. `None` when the person's levels silence it.
fn restyle(
    f: &Finding,
    targets: &[Target],
    options: &[Options],
    counts: &mut Counts,
) -> Option<(&'static str, Option<&'static str>)> {
    if f.severity == Severity::Warning
        && let Some(c) = registry::checker_lint(&f.code)
    {
        let t = target_of(targets, &f.file);
        let rel = t.map_or(f.file.as_str(), |i| {
            f.file
                .strip_prefix(&format!("{}/", targets[i].root_shown))
                .unwrap_or(&f.file)
        });
        let (level, _) = t.map_or((Level::Warn, false), |i| {
            options[i].level(c.name, Level::Warn, rel)
        });
        match level {
            Level::Allow => {
                counts.silenced += 1;
                return None;
            }
            Level::Info => counts.info += 1,
            Level::Deny => counts.deny += 1,
            Level::Warn => counts.warn += 1,
        }
        return Some((word(level), Some(c.name)));
    }
    if f.severity == Severity::Error {
        counts.check_errors += 1;
    } else {
        counts.warn += 1;
    }
    Some((f.severity.word(), None))
}

/// The check front end's findings, unchanged except for the checker warnings that carry a lint
/// name.
fn print_check_findings(
    a: &Args,
    targets: &[Target],
    options: &[Options],
    findings: &[Finding],
    counts: &mut Counts,
    sink: &mut Sink,
) {
    for f in findings {
        let Some((word_, lint)) = restyle(f, targets, options, counts) else {
            continue;
        };
        sink.emit(|| {
            if a.json {
                format!("{}\n", check_json(f, word_, lint))
            } else {
                render::human_as(f, word_, lint)
            }
        });
    }
}

/// One lint finding as printed: a JSON line, or the human text with the fix hint.
fn lint_text(a: &Args, wrapped: &Finding, f: &rl::Finding) -> String {
    if a.json {
        return format!("{}\n", lint_json(wrapped, f));
    }
    let mut rendered = render::human_as(wrapped, word(f.level), Some(f.rule.name));
    if let Some(fix) = &f.fix {
        let _ = writeln!(
            rendered,
            "  help: a {} fix is available (`--fix{}`)",
            fix.applicability.as_str(),
            if fix.applicability == Applicability::Suggested {
                " --fix-suggested"
            } else {
                ""
            }
        );
    }
    rendered
}

/// Counts and prints the findings of a package's lint report.
fn print_report(
    a: &Args,
    t: &Target,
    loaded: &ratio::Loaded,
    report: &rl::Report,
    counts: &mut Counts,
    sink: &mut Sink,
) {
    for file in &report.files {
        counts.files += 1;
        counts.silenced += file.silenced;
        let shown = check::display_file(&t.root_shown, &file.path);
        let source = loaded.module(file.module).map(|m| m.source.clone());
        for f in &file.findings {
            match f.level {
                Level::Info => counts.info += 1,
                Level::Warn => counts.warn += 1,
                Level::Deny => counts.deny += 1,
                Level::Allow => {}
            }
            sink.emit(|| {
                let wrapped = Finding {
                    file: shown.clone(),
                    span: Some(f.span),
                    severity: if f.level == Level::Deny {
                        Severity::Error
                    } else {
                        Severity::Warning
                    },
                    code: f.rule.code.to_owned(),
                    message: f.message.clone(),
                    source: source.clone(),
                };
                lint_text(a, &wrapped, f)
            });
        }
    }
}

/// Lints one package that checks clean, printing its findings and, with `--fix`, fixing it.
/// Returns whether a fix was abandoned.
fn lint_target(
    a: &Args,
    t: &Target,
    options: &Options,
    counts: &mut Counts,
    sink: &mut Sink,
) -> bool {
    let Some(loaded) = check::load(t, a.std) else {
        return false;
    };
    let checked = ratio::check(&loaded);
    let Ok(report) = rl::lint_package(&loaded, &checked, options) else {
        return false;
    };
    print_report(a, t, &loaded, &report, counts, sink);
    if !a.fix {
        return false;
    }
    match fix_package(a, t, options, &loaded, &checked, &report, counts) {
        Ok(()) => false,
        Err(problem) => {
            eprintln!("ratio lint: {problem}");
            true
        }
    }
}

/// The closing summary: a JSON line, or the count line on standard error.
fn print_summary(a: &Args, targets: &[Target], counts: &Counts) {
    let check_errors = counts.check_errors;
    if a.json {
        let changed: Vec<String> = counts
            .hash_changed
            .iter()
            .map(String::as_str)
            .map(render::string)
            .collect();
        say(&format!(
            "{{\"summary\":{{\"files\":{},\"findings\":{},\"info\":{},\"warn\":{},\"deny\":{},\"silenced\":{},\"fixed\":{},\"hash_changed\":[{}]}}}}\n",
            counts.files,
            counts.info + counts.warn + counts.deny,
            counts.info,
            counts.warn,
            counts.deny,
            counts.silenced,
            counts.fixed,
            changed.join(",")
        ));
    } else if !targets.is_empty() {
        eprintln!(
            "ratio lint: {} package{}: {check_errors} check error{}, {} denied, {} warning{}, {} info, {} silenced",
            targets.len(),
            plural(targets.len()),
            plural(check_errors),
            counts.deny,
            counts.warn,
            plural(counts.warn),
            counts.info,
            counts.silenced
        );
    }
}

fn run(a: &Args) -> u8 {
    let mut status = CLEAN;
    let targets = targets_named(a, &mut status);
    let options = match targets
        .iter()
        .map(|t| options_for(a, &t.root))
        .collect::<Result<Vec<_>, _>>()
    {
        Ok(options) => options,
        Err(problem) => {
            eprintln!("ratio lint: {problem}");
            return USAGE;
        }
    };
    let mut counts = Counts::default();
    let mut sink = Sink::new();
    let (findings, internal) = check::check_all(&targets, a.std);
    print_check_findings(a, &targets, &options, &findings, &mut counts, &mut sink);
    for problem in &internal {
        eprintln!(
            "ratio lint: internal error in the checker's built-in table: {}",
            render::clean(problem)
        );
    }
    // The rules, for each package that checks clean.
    let abandoned = internal.is_empty()
        && targets
            .iter()
            .zip(&options)
            .fold(false, |abandoned, (t, o)| {
                lint_target(a, t, o, &mut counts, &mut sink) | abandoned
            });
    let _ = sink.out.flush();
    drop(sink);
    let over = a.max_warnings.is_some_and(|n| counts.warn > n);
    print_summary(a, &targets, &counts);
    if !internal.is_empty() {
        USAGE
    } else if status == CLEAN && (counts.check_errors > 0 || counts.deny > 0 || over || abandoned) {
        ERRORS
    } else {
        status
    }
}

fn check_json(f: &Finding, word_: &str, lint: Option<&str>) -> String {
    let mut o = render::json(f);
    // `render::json` ends with `}`; add the lint's own fields in front of it.
    o.pop();
    let _ = write!(
        o,
        ",\"lint\":{},\"level\":{}}}",
        lint.map_or_else(|| "null".to_owned(), render::string),
        render::string(word_)
    );
    o.replacen(
        &format!("\"severity\":{}", render::string(f.severity.word())),
        &format!("\"severity\":{}", render::string(word_)),
        1,
    )
}

fn lint_json(wrapped: &Finding, f: &rl::Finding) -> String {
    let mut o = render::json(wrapped);
    o.pop();
    let _ = write!(
        o,
        ",\"lint\":{},\"level\":{},\"fix\":{}}}",
        render::string(f.rule.name),
        render::string(f.level.as_str()),
        f.fix.as_ref().map_or_else(|| "null".to_owned(), edits_json)
    );
    o.replacen(
        &format!("\"severity\":{}", render::string(wrapped.severity.word())),
        &format!("\"severity\":{}", render::string(word(f.level))),
        1,
    )
}

/// A registry that answers one package's files from memory where they were changed.
struct Overlay<'a> {
    inner: &'a dyn Registry,
    package: PackageName,
    replaced: Vec<(RelPath, Vec<u8>)>,
}

impl Registry for Overlay<'_> {
    fn find(&self, source: &Source, name: &PackageName) -> Result<Option<RelPath>, RegistryError> {
        self.inner.find(source, name)
    }

    fn read(
        &self,
        package: &PackageId,
        path: &RelPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RegistryError> {
        if package.name == self.package
            && let Some((_, bytes)) = self.replaced.iter().find(|(p, _)| p == path)
        {
            return if bytes.len() > max_bytes {
                Err(RegistryError::TooLarge)
            } else {
                Ok(bytes.clone())
            };
        }
        self.inner.read(package, path, max_bytes)
    }
}

fn ir_hash(loaded: &ratio::Loaded, checked: &ratio::Checked) -> Option<String> {
    let program = ratio::lower(loaded, checked).ok()?;
    let package = program.packages.first()?;
    Some(package.hash_hex())
}

/// The most rounds `--fix` runs: one fix can uncover another (`return x == true` is `W0003`, then
/// `W0004`), and fixes that overlap wait for the next round.
const MAX_FIX_ROUNDS: usize = 8;

/// One file of a package as `--fix` sees it.
#[derive(Clone)]
struct Fixing {
    /// The text as it was read.
    old: String,
    /// The text with the fixes so far.
    now: String,
    /// How many fixes were applied to it.
    applied: usize,
}

/// The files of `report` that `loaded` holds, each as read.
fn fixings_of(loaded: &ratio::Loaded, report: &rl::Report) -> BTreeMap<String, Fixing> {
    report
        .files
        .iter()
        .filter_map(|file| {
            let module = loaded.module(file.module)?;
            Some((
                file.path.clone(),
                Fixing {
                    old: module.source.clone(),
                    now: module.source.clone(),
                    applied: 0,
                },
            ))
        })
        .collect()
}

/// The changed texts of `files`, by path, for an [`Overlay`].
fn replaced_texts(files: &BTreeMap<String, Fixing>) -> Result<Vec<(RelPath, Vec<u8>)>, String> {
    files
        .iter()
        .filter(|(_, fixing)| fixing.now != fixing.old)
        .map(|(path, fixing)| {
            let rel = RelPath::parse(path).map_err(|e| format!("{}: {e}", render::clean(path)))?;
            Ok((rel, fixing.now.clone().into_bytes()))
        })
        .collect()
}

/// Applies the fixes of one package in memory, in rounds: apply, re-check and re-lint the whole
/// package, and again until no fix applies (at most [`MAX_FIX_ROUNDS`]). Then it writes every
/// changed file or none. Any failure leaves the whole package as it was.
fn fix_package(
    a: &Args,
    t: &Target,
    options: &Options,
    loaded: &ratio::Loaded,
    checked: &ratio::Checked,
    report: &rl::Report,
    counts: &mut Counts,
) -> Result<(), String> {
    let mut files = fixings_of(loaded, report);
    let mut ignored = Vec::new();
    let (registry, names) = check::register(std::slice::from_ref(t), false, &mut ignored);
    let Some(Some(name)) = names.into_iter().next() else {
        return Err("the package cannot be registered".to_owned());
    };
    let embedded = StdRegistry::embedded();
    let qualified = QualifiedName::parse(&format!("user:{}", name.as_str()))?;
    let mut report = report.clone();
    let mut last = None;
    let mut rounds = 0;
    for round in 1..=MAX_FIX_ROUNDS {
        if !apply_round(a, t, &report, &mut files)? {
            break;
        }
        rounds = round;
        // The whole package, re-checked and re-linted with the new texts.
        let replaced = replaced_texts(&files)?;
        let overlay = Overlay {
            inner: &registry,
            package: name.clone(),
            replaced,
        };
        let after = Loader::new(&overlay, &embedded).load(&qualified);
        let after_checked = ratio::check(&after);
        if !after.is_clean() || !after_checked.is_clean() {
            return Err(
                "the fixed package would not check; no file of the package was changed".to_owned(),
            );
        }
        report = rl::lint_package(&after, &after_checked, options).map_err(|_| {
            "the fixed package could not be linted; no file of the package was changed".to_owned()
        })?;
        last = Some((after, after_checked));
    }
    let Some((after, after_checked)) = last else {
        return Ok(());
    };
    // Every round was used: say so if another would still change something.
    if rounds == MAX_FIX_ROUNDS
        && matches!(apply_round(a, t, &report, &mut files.clone()), Ok(true))
    {
        eprintln!(
            "ratio lint: {}: fixes still apply after {MAX_FIX_ROUNDS} rounds, so the result is not a fixed point: run `--fix` again",
            render::clean(&t.root_shown)
        );
    }
    let hash_changed = ir_hash(loaded, checked) != ir_hash(&after, &after_checked);
    finish_fixes(a, t, &files, hash_changed, counts)
}

/// Prints (`--dry-run`) or writes the fixed files of one package, and counts them.
fn finish_fixes(
    a: &Args,
    t: &Target,
    files: &BTreeMap<String, Fixing>,
    hash_changed: bool,
    counts: &mut Counts,
) -> Result<(), String> {
    let changes: Vec<Replace<'_>> = files
        .iter()
        .filter(|(_, f)| f.now != f.old)
        .map(|(path, f)| Replace {
            shown: check::display_file(&t.root_shown, path),
            path: t.root.join(path),
            fixing: f,
        })
        .collect();
    if a.dry_run {
        for Replace {
            shown, fixing: f, ..
        } in &changes
        {
            let text = diff(shown, &f.old, &f.now);
            // With `--json`, standard output holds only JSON lines.
            if a.json {
                eprint!("{text}");
            } else {
                say(&text);
            }
        }
    } else {
        write_package(&changes)?;
        for Replace {
            shown, fixing: f, ..
        } in &changes
        {
            eprintln!(
                "ratio lint: fixed {} ({} fix{})",
                render::clean(shown),
                f.applied,
                if f.applied == 1 { "" } else { "es" }
            );
            counts.fixed += f.applied;
        }
    }
    if hash_changed {
        counts
            .hash_changed
            .extend(changes.iter().map(|c| c.shown.clone()));
        if !a.dry_run && !a.json {
            eprintln!(
                "ratio lint: the IR hash of this package changed: an approval pinned to the old hash must be renewed"
            );
        }
    }
    Ok(())
}

/// One round of fixes over the files of `report`, applied to the texts in `files`. Returns
/// whether any text changed.
fn apply_round(
    a: &Args,
    t: &Target,
    report: &rl::Report,
    files: &mut BTreeMap<String, Fixing>,
) -> Result<bool, String> {
    let mut changed = false;
    for file in &report.files {
        let Some(fixing) = files.get_mut(&file.path) else {
            continue;
        };
        let to_apply: Vec<&rl::Fix> = file
            .findings
            .iter()
            .filter_map(|f| f.fix.as_ref())
            .filter(|f| f.applicability == Applicability::Safe || a.fix_suggested)
            .collect();
        if to_apply.is_empty() {
            continue;
        }
        let Some(done) = rl::apply(&fixing.now, &to_apply) else {
            return Err(format!(
                "{}: the fixes would not parse; no file of the package was changed",
                render::clean(&check::display_file(&t.root_shown, &file.path))
            ));
        };
        if done.applied > 0 && done.text != fixing.now {
            fixing.now = done.text;
            fixing.applied += done.applied;
            changed = true;
        }
    }
    Ok(changed)
}

/// One file `--fix` replaces.
struct Replace<'a> {
    /// The name printed for it.
    shown: String,
    path: PathBuf,
    fixing: &'a Fixing,
}

/// Replaces the files of one package, all or none. Every file must still be a plain file holding
/// its old text; then each new text goes to a synced temp file in the same folder, and only when
/// all are written are they renamed over the files. When a rename fails, the files already
/// renamed get their old text back.
fn write_package(writes: &[Replace<'_>]) -> Result<(), String> {
    for w in writes {
        let shown = render::clean(&w.shown);
        let meta = std::fs::symlink_metadata(&w.path)
            .map_err(|e| format!("{shown}: {e}; no file was changed"))?;
        if !meta.file_type().is_file() {
            return Err(format!("{shown}: is not a plain file; no file was changed"));
        }
        let current =
            std::fs::read(&w.path).map_err(|e| format!("{shown}: {e}; no file was changed"))?;
        if current != w.fixing.old.as_bytes() {
            return Err(format!(
                "{shown}: changed since it was read; no file was changed"
            ));
        }
    }
    let mut staged: Vec<(PathBuf, &Path, &str)> = Vec::new();
    for w in writes {
        match stage(&w.path, &w.fixing.now) {
            Ok(temp) => staged.push((temp, w.path.as_path(), w.fixing.old.as_str())),
            Err(e) => {
                for (temp, _, _) in &staged {
                    let _ = std::fs::remove_file(temp);
                }
                return Err(format!(
                    "{}: {}; no file was changed",
                    render::clean(&w.shown),
                    render::clean(&e)
                ));
            }
        }
    }
    commit(&staged)
}

/// Writes `text` to `.<name>.lintfix` beside `path`, syncs it to disk and gives it the
/// permissions `path` has, so the rename keeps them. A temp file an earlier run left behind is
/// replaced; anything else in the way is refused.
fn stage(path: &Path, text: &str) -> Result<PathBuf, String> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or_else(|| "has no file name".to_owned())?;
    let temp = path.with_file_name(format!(".{name}.lintfix"));
    match std::fs::symlink_metadata(&temp) {
        Ok(meta) if meta.file_type().is_file() => {
            std::fs::remove_file(&temp).map_err(|e| e.to_string())?;
        }
        Ok(_) => {
            return Err(format!(
                ".{name}.lintfix is in the way and is not a plain file"
            ));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.to_string()),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)
        .map_err(|e| e.to_string())?;
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    let kept = written.and_then(|()| match std::fs::symlink_metadata(path) {
        Ok(meta) => std::fs::set_permissions(&temp, meta.permissions()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    });
    if let Err(e) = kept {
        let _ = std::fs::remove_file(&temp);
        return Err(e.to_string());
    }
    Ok(temp)
}

/// Renames each staged `(temp, file, old text)` over its file, after reading the file once more:
/// if it no longer holds the old text, or the rename fails, the rest of the temp files are
/// removed and the files renamed before it get their old text back.
fn commit(staged: &[(PathBuf, &Path, &str)]) -> Result<(), String> {
    for (i, (temp, path, old)) in staged.iter().enumerate() {
        // Read again just before the rename: an edit made since the check is never overwritten.
        let failed = match std::fs::read(path) {
            Ok(now) if now == old.as_bytes() => {
                std::fs::rename(temp, path).err().map(|e| e.to_string())
            }
            Ok(_) => Some("changed after it was checked; not overwritten".to_owned()),
            Err(e) => Some(e.to_string()),
        };
        let Some(e) = failed else {
            continue;
        };
        for (temp, _, _) in &staged[i..] {
            let _ = std::fs::remove_file(temp);
        }
        let mut lost = Vec::new();
        for (_, path, old) in &staged[..i] {
            let back = stage(path, old).and_then(|temp| {
                std::fs::rename(&temp, path).map_err(|e| {
                    let _ = std::fs::remove_file(&temp);
                    e.to_string()
                })
            });
            if back.is_err() && std::fs::write(path, old).is_err() {
                lost.push(render::clean(&path.display().to_string()));
            }
        }
        let shown = render::clean(&path.display().to_string());
        return Err(if lost.is_empty() {
            format!(
                "{shown}: {}; the files already replaced were restored",
                render::clean(&e)
            )
        } else {
            format!(
                "{shown}: {}; these files could not be restored: {}",
                render::clean(&e),
                lost.join(", ")
            )
        });
    }
    Ok(())
}

/// A unified diff of the one region that differs.
fn diff(file: &str, old: &str, new: &str) -> String {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    let removed = &a[prefix..a.len() - suffix];
    let added = &b[prefix..b.len() - suffix];
    let file = render::clean(file);
    let mut out = format!(
        "--- {file}\n+++ {file}\n@@ -{},{} +{},{} @@\n",
        prefix + 1,
        removed.len(),
        prefix + 1,
        added.len()
    );
    out.extend(removed.iter().map(|l| {
        format!(
            "-{}
",
            render::clean_text(l)
        )
    }));
    out.extend(added.iter().map(|l| {
        format!(
            "+{}
",
            render::clean_text(l)
        )
    }));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ratio-lint-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_stale_temp_file_is_replaced() {
        let dir = scratch("stale");
        let file = dir.join("main.ratio");
        std::fs::write(
            dir.join(".main.ratio.lintfix"),
            "left by a run that stopped",
        )
        .unwrap();
        let temp = stage(&file, "new").unwrap();
        assert_eq!(temp, dir.join(".main.ratio.lintfix"));
        assert_eq!(std::fs::read_to_string(&temp).unwrap(), "new");
        // A folder in the way is refused, not removed.
        std::fs::remove_file(&temp).unwrap();
        std::fs::create_dir(&temp).unwrap();
        assert!(stage(&file, "new").is_err());
        assert!(temp.is_dir());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failed_rename_restores_the_files_already_replaced() {
        let dir = scratch("restore");
        let first = dir.join("a.ratio");
        std::fs::write(&first, "old a").unwrap();
        // A folder that is not empty where the second file goes: renaming onto it fails.
        let second = dir.join("b.ratio");
        std::fs::create_dir_all(second.join("inside")).unwrap();
        let staged = [
            (stage(&first, "new a").unwrap(), first.as_path(), "old a"),
            (stage(&second, "new b").unwrap(), second.as_path(), "old b"),
        ];
        let left_over: Vec<PathBuf> = staged.iter().map(|s| s.0.clone()).collect();
        assert!(commit(&staged).is_err());
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "old a");
        assert!(second.is_dir());
        for temp in left_over {
            assert!(!temp.exists(), "{}", temp.display());
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_edit_made_after_the_check_is_never_overwritten() {
        let dir = scratch("edited");
        let first = dir.join("a.ratio");
        let second = dir.join("b.ratio");
        std::fs::write(&first, "old a").unwrap();
        std::fs::write(&second, "old b").unwrap();
        let staged = [
            (stage(&first, "new a").unwrap(), first.as_path(), "old a"),
            (stage(&second, "new b").unwrap(), second.as_path(), "old b"),
        ];
        // Someone edits the second file between the check and its rename.
        std::fs::write(&second, "edited b").unwrap();
        let problem = commit(&staged).unwrap_err();
        assert!(
            problem.contains("changed after it was checked"),
            "{problem}"
        );
        assert_eq!(std::fs::read_to_string(&second).unwrap(), "edited b");
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "old a");
        assert!(!staged[1].0.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_replaced_file_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = scratch("mode");
        let file = dir.join("main.ratio");
        std::fs::write(&file, "old").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let staged = [(stage(&file, "new").unwrap(), file.as_path(), "old")];
        commit(&staged).unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
