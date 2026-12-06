//! The lint corpus (chapter 10, "Lint rules"): `conformance/lint/<group>/`.
//!
//! Each `.ratio` file directly in a group is a package of one file; each folder is a package
//! whose `main.ratio` is the entry and the others are imported by path. A file named
//! `*.fixed.ratio` is the golden output of a fix, not a case. The entry's header says what lint
//! must report (all of the findings, in any order, unless `only:` narrows the comparison):
//!
//! ```text
//! // expect: lint-ok                          (no finding)
//! // expect: lint W0004 at 7:13               (a finding; one line each)
//! // expect: lint W0010 at 3:1 level deny     (and the level it fired at)
//! // expect: lint-fix W0004 -> name.fixed.ratio   (the safe fixes of W0004 give this text)
//! // expect: lint-blocked C0004               (the package has this check error; lint says nothing)
//! // config: {"levels": {"unused_item": "deny"}}
//! // flags: --deny missing_doc
//! // only: W0004 W0010                        (compare findings of these codes only)
//! // near-miss: W0004                         (the file must NOT fire these; it counts as the
//! //                                           rule's negative file)
//! ```
//!
//! `lint-hidden`, `lint-hash` and `lint-exit` lines belong to the command-line tests and are
//! ignored here. Every registered rule needs a file that fires it and a near miss, and every
//! rule with a `safe` fix needs a golden (`W0902` and `W0903` fire only on hostile input and are
//! covered by unit and hostile-corpus tests).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_lint::{Blocked, Config, FixKind, Level, Options, RULES, apply, lint_package, registry};
use ratio_names::{
    Loader, Lookup, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

#[derive(Debug)]
struct Want {
    file: String,
    code: String,
    line: u32,
    col: u32,
    level: Option<String>,
}

#[derive(Default)]
struct Case {
    ok: bool,
    wants: Vec<Want>,
    fixes: Vec<(String, String)>,
    blocked: Option<String>,
    config: Option<String>,
    flags: Vec<String>,
    only: Vec<String>,
    near_miss: Vec<String>,
    has_lint_line: bool,
}

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance/lint")
}

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

fn header(text: &str, label: &str) -> Result<Case, String> {
    let mut case = Case::default();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("// ") else {
            break;
        };
        if let Some(expect) = rest.strip_prefix("expect: ") {
            let words: Vec<&str> = expect.split_whitespace().collect();
            match words.as_slice() {
                ["lint-ok"] => {
                    case.ok = true;
                    case.has_lint_line = true;
                }
                ["lint", code, "at", at, tail @ ..] => {
                    let (l, c) = at
                        .split_once(':')
                        .ok_or_else(|| format!("{label}: bad position {at}"))?;
                    let mut want = Want {
                        file: "main.ratio".to_owned(),
                        code: (*code).to_owned(),
                        line: l.parse().map_err(|_| format!("{label}: bad line {l}"))?,
                        col: c.parse().map_err(|_| format!("{label}: bad column {c}"))?,
                        level: None,
                    };
                    let mut rest = tail.iter();
                    while let Some(word) = rest.next() {
                        match (*word, rest.next()) {
                            ("level", Some(level)) => want.level = Some((*level).to_owned()),
                            ("in", Some(file)) => (*file).clone_into(&mut want.file),
                            _ => return Err(format!("{label}: bad expectation `{expect}`")),
                        }
                    }
                    case.wants.push(want);
                    case.has_lint_line = true;
                }
                ["lint-fix", code, "->", golden] => {
                    case.fixes.push(((*code).to_owned(), (*golden).to_owned()));
                    case.has_lint_line = true;
                }
                ["lint-blocked", code] => {
                    case.blocked = Some((*code).to_owned());
                    case.has_lint_line = true;
                }
                [word, ..] if word.starts_with("lint") => case.has_lint_line = true,
                _ => {}
            }
        } else if let Some(json) = rest.strip_prefix("config: ") {
            case.config = Some(json.to_owned());
        } else if let Some(flags) = rest.strip_prefix("flags: ") {
            case.flags = flags.split_whitespace().map(str::to_owned).collect();
        } else if let Some(codes) = rest.strip_prefix("only: ") {
            case.only = codes.split_whitespace().map(str::to_owned).collect();
        } else if let Some(codes) = rest.strip_prefix("near-miss: ") {
            case.near_miss = codes.split_whitespace().map(str::to_owned).collect();
        }
    }
    Ok(case)
}

fn options(case: &Case, label: &str) -> Result<Options, String> {
    let config = match &case.config {
        Some(text) => Config::parse(text).map_err(|e| format!("{label}: config: {e}"))?,
        None => Config::default(),
    };
    let mut overrides = std::collections::BTreeMap::new();
    let mut it = case.flags.iter();
    while let Some(flag) = it.next() {
        let level = match flag.as_str() {
            "--allow" => Level::Allow,
            "--warn" => Level::Warn,
            "--deny" => Level::Deny,
            other => return Err(format!("{label}: unknown flag `{other}`")),
        };
        let name = it
            .next()
            .ok_or_else(|| format!("{label}: `{flag}` needs a name"))?;
        let lint = registry::rule(name)
            .map(|r| r.name)
            .or_else(|| registry::checker_lint(name).map(|c| c.name))
            .ok_or_else(|| format!("{label}: no lint `{name}`"))?;
        overrides.insert(lint.to_owned(), level);
    }
    Ok(Options { config, overrides })
}

fn package(source: &Source) -> PackageId {
    PackageId::new(source.clone(), PackageName::parse("app").unwrap())
}

/// Loads a package from `files` (`name`, text); `main.ratio` is the entry. `extra` are packages
/// of the `user:` source it may import (`user/<name>/` folders of the case).
fn load(
    files: &[(String, String)],
    extra: &[(String, Vec<(String, String)>)],
) -> ratio_names::Loaded {
    let id = package(&Source::User);
    let mut registry = MemoryRegistry::new();
    for (name, text) in files {
        let rel = RelPath::parse(name).unwrap();
        if name == "main.ratio" {
            registry.set_entry(&id, rel.clone());
        }
        registry.add_file(&id, rel, text.clone().into_bytes());
    }
    for (package_name, package_files) in extra {
        let other = PackageId::new(Source::User, PackageName::parse(package_name).unwrap());
        for (name, text) in package_files {
            let rel = RelPath::parse(name).unwrap();
            if name == "main.ratio" {
                registry.set_entry(&other, rel.clone());
            }
            registry.add_file(&other, rel, text.clone().into_bytes());
        }
    }
    let builtin = MemoryRegistry::new();
    let name = QualifiedName {
        lookup: Lookup::In(Source::User),
        name: PackageName::parse("app").unwrap(),
        range: None,
    };
    Loader::new(&registry, &builtin).load(&name)
}

/// The `user/<name>/` packages of a case folder.
fn extra_packages(path: &Path) -> Vec<(String, Vec<(String, String)>)> {
    let dir = path.join("user");
    if !path.is_dir() || !dir.is_dir() {
        return Vec::new();
    }
    entries(&dir)
        .into_iter()
        .filter(|p| p.is_dir())
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                files_of(&p),
            )
        })
        .collect()
}

fn files_of(path: &Path) -> Vec<(String, String)> {
    if path.is_dir() {
        entries(path)
            .into_iter()
            .filter(|p| p.is_file())
            .map(|p| {
                (
                    p.file_name().unwrap().to_string_lossy().into_owned(),
                    fs::read_to_string(&p).unwrap(),
                )
            })
            .collect()
    } else {
        vec![("main.ratio".to_owned(), fs::read_to_string(path).unwrap())]
    }
}

type Got = (String, String, u32, u32, String);

#[allow(clippy::too_many_lines, reason = "one case, start to finish")]
fn run(
    path: &Path,
    failures: &mut Vec<String>,
    positive: &mut BTreeSet<String>,
    negative: &mut BTreeSet<String>,
    fixed: &mut BTreeSet<String>,
) {
    let label = format!(
        "{}/{}",
        path.parent()
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy(),
        path.file_name().unwrap().to_string_lossy()
    );
    let files = files_of(path);
    let Some(main) = files.iter().find(|(n, _)| n == "main.ratio") else {
        failures.push(format!("{label}: no main.ratio"));
        return;
    };
    let case = match header(&main.1, &label) {
        Ok(c) => c,
        Err(e) => {
            failures.push(e);
            return;
        }
    };
    if case.ok && !case.wants.is_empty() {
        failures.push(format!("{label}: `lint-ok` and findings together"));
        return;
    }
    if !case.has_lint_line {
        failures.push(format!("{label}: no lint expectation in main.ratio"));
        return;
    }
    let opts = match options(&case, &label) {
        Ok(o) => o,
        Err(e) => {
            failures.push(e);
            return;
        }
    };
    let extra = extra_packages(path);
    let loaded = load(&files, &extra);
    if !loaded.is_clean() {
        failures.push(format!(
            "{label}: the package does not load cleanly: {:?}",
            loaded.diagnostics
        ));
        return;
    }
    let checked = ratio_check::check(&loaded);
    if let Some(code) = &case.blocked {
        if !checked.diagnostics.iter().any(|d| d.code.as_str() == code) {
            failures.push(format!("{label}: expected the check error {code}"));
        }
        if lint_package(&loaded, &checked, &opts).err() != Some(Blocked::Errors) {
            failures.push(format!(
                "{label}: lint must say nothing on a package with errors"
            ));
        }
        return;
    }
    if !checked.is_clean() {
        failures.push(format!(
            "{label}: the package does not check: {:?}",
            checked.diagnostics
        ));
        return;
    }
    let report = match lint_package(&loaded, &checked, &opts) {
        Ok(r) => r,
        Err(e) => {
            failures.push(format!("{label}: lint refused a clean package: {e:?}"));
            return;
        }
    };
    let mut focus: BTreeSet<&str> = case.only.iter().map(String::as_str).collect();
    focus.extend(case.near_miss.iter().map(String::as_str));
    let mut got: Vec<Got> = Vec::new();
    for file in &report.files {
        for f in &file.findings {
            if focus.is_empty() || focus.contains(f.rule.code) {
                got.push((
                    file.path.clone(),
                    f.rule.code.to_owned(),
                    f.span.line,
                    f.span.col,
                    f.level.as_str().to_owned(),
                ));
            }
        }
    }
    got.sort();
    let mut want: Vec<(String, String, u32, u32)> = case
        .wants
        .iter()
        .map(|w| (w.file.clone(), w.code.clone(), w.line, w.col))
        .collect();
    want.sort();
    let got_places: Vec<(String, String, u32, u32)> = got
        .iter()
        .map(|g| (g.0.clone(), g.1.clone(), g.2, g.3))
        .collect();
    if got_places == want {
        let mut with_levels: Vec<&Want> = case.wants.iter().collect();
        with_levels.sort_by_key(|w| (w.file.clone(), w.code.clone(), w.line, w.col));
        for (w, g) in with_levels.iter().zip(&got) {
            if let Some(level) = &w.level
                && *level != g.4
            {
                failures.push(format!(
                    "{label}: {} fired at {}, expected {level}",
                    w.code, g.4
                ));
            }
        }
    } else {
        failures.push(format!(
            "{label}: findings differ\n  expected {want:?}\n  got      {got:?}"
        ));
    }
    for w in &case.wants {
        positive.insert(w.code.clone());
    }
    for code in &case.near_miss {
        negative.insert(code.clone());
    }
    for (code, golden) in &case.fixes {
        fixed.insert(code.clone());
        let golden_path = path.parent().unwrap().join(golden);
        let expected = match fs::read_to_string(&golden_path) {
            Ok(t) => t,
            Err(e) => {
                failures.push(format!("{label}: the golden {golden}: {e}"));
                continue;
            }
        };
        let mut text = main.1.clone();
        for file in &report.files {
            if file.path != "main.ratio" {
                continue;
            }
            let to_apply: Vec<&ratio_lint::Fix> = file
                .findings
                .iter()
                .filter(|f| f.rule.code == code)
                .filter_map(|f| f.fix.as_ref())
                .collect();
            match apply(&main.1, &to_apply) {
                Some(done) => text = done.text,
                None => failures.push(format!("{label}: the fixes of {code} do not parse")),
            }
        }
        if text != expected {
            failures.push(format!("{label}: the fix of {code} differs from {golden}\n--- got\n{text}\n--- expected\n{expected}"));
            continue;
        }
        // The golden checks clean, and lint finds nothing of the fixed rule in it (so a second
        // `--fix` changes nothing).
        let mut gfiles = files.clone();
        for f in &mut gfiles {
            if f.0 == "main.ratio" {
                f.1.clone_from(&expected);
            }
        }
        let gloaded = load(&gfiles, &extra);
        let gchecked = ratio_check::check(&gloaded);
        match lint_package(&gloaded, &gchecked, &opts) {
            Ok(r) => {
                if r.files
                    .iter()
                    .flat_map(|f| &f.findings)
                    .any(|f| f.rule.code == code)
                {
                    failures.push(format!("{label}: {golden} still has a finding of {code}"));
                }
            }
            Err(_) => failures.push(format!("{label}: {golden} does not check")),
        }
    }
}

#[test]
fn the_lint_corpus_reports_what_it_expects() {
    let mut failures = Vec::new();
    let (mut positive, mut negative, mut fixed) =
        (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
    let mut count = 0;
    for group in entries(&corpus()).into_iter().filter(|p| p.is_dir()) {
        for path in entries(&group) {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let is_ratio = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("ratio"));
            let is_case = path.is_dir() || (is_ratio && !name.ends_with(".fixed.ratio"));
            if !is_case {
                continue;
            }
            count += 1;
            run(
                &path,
                &mut failures,
                &mut positive,
                &mut negative,
                &mut fixed,
            );
        }
    }
    assert!(count > 0, "no files in conformance/lint");
    for rule in RULES {
        if matches!(rule.code, "W0902" | "W0903") {
            continue;
        }
        if !positive.contains(rule.code) {
            failures.push(format!("no file expects {}", rule.code));
        }
        if !negative.contains(rule.code) {
            failures.push(format!("no near-miss file for {}", rule.code));
        }
        if rule.fix == FixKind::Safe && !fixed.contains(rule.code) {
            failures.push(format!("no golden for the safe fix of {}", rule.code));
        }
    }
    assert!(
        failures.is_empty(),
        "{} problem(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}
