//! The checker's corpora (chapter 10, "The conformance suite"): `conformance/types/` (stage 4)
//! and `conformance/taint/` (stage 5: one rejected program per sink, one accepted per allowed
//! flow, trust sites, static secrets, schema-ability and the guarded-effect lint).
//!
//! Each `.ratio` file directly in a corpus directory is a package of one file. Each folder
//! is a package of several files: its `main.ratio` is the entry and the others are imported by
//! path. The entry's header says what the checker must report:
//!
//! ```text
//! // expect: check-ok                              (no checker diagnostic at all)
//! // expect: check-error C0004 at 7:13             (an error, in this file)
//! // expect: check-error C0029 at 2:9 in lib.ratio (an error in another file of the package)
//! // expect: check-warning C0031 at 4:7            (a warning)
//! ```
//!
//! `conformance/effects/` holds the effect class `model` (R-RT/EFFECT, chapter 03 "Effect
//! classes"): one rejected program per excluded built-in, the reach of the rule, and the R-T5
//! case `T1-thought-output-is-model-derived`.
//!
//! `conformance/authored/` (stage 21) holds packages of the same shapes loaded as
//! `authored:session/app`, so the authored rules apply. A folder there may also hold `std/<name>/`
//! and `authored/<name>/` folders: packages of the built-in source and of the same authored area
//! that the package imports by name.
//!
//! The diagnostics listed are all of the checker's, in any order. The package must load and
//! resolve without an error (stage 3), and the checker's own built-in declarations must check
//! cleanly. Every code of [`ratio_check::Code`] has at least one file (in either corpus) that
//! expects it.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_check::Code;
use ratio_names::{
    Area, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
};

type Expected = (String, String, u32, u32);

fn corpus(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance")
        .join(name)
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

/// The `check-*` lines of a header, or `None` when it has none.
fn expectations(text: &str, file: &str) -> Result<Option<Vec<Expected>>, String> {
    let mut found = None;
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("// ") else {
            break;
        };
        let Some(expect) = rest.strip_prefix("expect: ") else {
            continue;
        };
        let words: Vec<&str> = expect.split_whitespace().collect();
        let (code, at, in_file) = match words.as_slice() {
            ["check-ok"] => {
                found.get_or_insert_with(Vec::new);
                continue;
            }
            ["check-error" | "check-warning", code, "at", at] => (*code, *at, file),
            ["check-error" | "check-warning", code, "at", at, "in", other] => (*code, *at, *other),
            [kind, ..] if kind.starts_with("check") => {
                return Err(format!("{file}: bad expectation `{expect}`"));
            }
            _ => continue,
        };
        let Some(parsed) = Code::from_code(code) else {
            return Err(format!("{file}: no code `{code}`"));
        };
        if parsed.is_warning() != words[0].ends_with("warning") {
            return Err(format!("{file}: `{code}` is listed with the wrong level"));
        }
        let (l, c) = at
            .split_once(':')
            .ok_or(format!("{file}: bad position {at}"))?;
        let number = |n: &str| {
            n.parse::<u32>()
                .map_err(|_| format!("{file}: bad position {at}"))
        };
        found.get_or_insert_with(Vec::new).push((
            in_file.to_owned(),
            code.to_owned(),
            number(l)?,
            number(c)?,
        ));
    }
    Ok(found)
}

/// Adds every package folder under `dir` (`<dir>/<name>/main.ratio` and its files) to
/// `registry` as packages of `source`.
fn add_packages(registry: &mut MemoryRegistry, dir: &Path, source: &Source) {
    for folder in entries(dir).into_iter().filter(|p| p.is_dir()) {
        let name = folder.file_name().unwrap().to_string_lossy().into_owned();
        let id = PackageId::new(source.clone(), PackageName::parse(&name).unwrap());
        for file in entries(&folder).into_iter().filter(|p| p.is_file()) {
            let file_name = file.file_name().unwrap().to_string_lossy().into_owned();
            let rel = RelPath::parse(&file_name).unwrap();
            if file_name == "main.ratio" {
                registry.set_entry(&id, rel.clone());
            }
            registry.add_file(&id, rel, fs::read(&file).unwrap());
        }
    }
}

/// Checks one package (a file, or a folder of files) of `source`; returns the codes it
/// expects.
fn run(path: &Path, source: &Source, failures: &mut Vec<String>) -> Vec<String> {
    let label = path.file_name().unwrap().to_string_lossy().into_owned();
    let package = PackageId::new(source.clone(), PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let mut builtin = MemoryRegistry::new();
    let mut expected = None;
    let files: Vec<(String, PathBuf)> = if path.is_dir() {
        let std = path.join("std");
        if std.is_dir() {
            add_packages(&mut builtin, &std, &Source::Std);
        }
        let authored = path.join("authored");
        if authored.is_dir() {
            add_packages(&mut registry, &authored, source);
        }
        entries(path)
            .into_iter()
            .filter(|p| p.is_file())
            .map(|p| (p.file_name().unwrap().to_string_lossy().into_owned(), p))
            .collect()
    } else {
        vec![("main.ratio".to_owned(), path.to_path_buf())]
    };
    for (file, source) in &files {
        let bytes = fs::read(source).unwrap();
        let rel = RelPath::parse(file).unwrap_or_else(|e| panic!("{label}/{file}: {e}"));
        if file == "main.ratio" {
            registry.set_entry(&package, rel.clone());
            match expectations(&String::from_utf8_lossy(&bytes), file) {
                Ok(found) => expected = found,
                Err(problem) => failures.push(format!("{label}: {problem}")),
            }
        }
        registry.add_file(&package, rel, bytes);
    }
    let Some(mut expected) = expected else {
        failures.push(format!("{label}: no check expectation in main.ratio"));
        return Vec::new();
    };
    let name = QualifiedName {
        lookup: ratio_names::Lookup::In(source.clone()),
        name: PackageName::parse("app").unwrap(),
        range: None,
    };
    let loaded = Loader::new(&registry, &builtin).load(&name);
    if !loaded.is_clean() {
        let syntax: Vec<String> = loaded
            .modules
            .iter()
            .flat_map(|m| m.syntax.iter().map(|d| format!("{}: {d:?}", m.path)))
            .collect();
        let names: Vec<String> = loaded.diagnostics.iter().map(ToString::to_string).collect();
        failures.push(format!(
            "{label}: the package does not load cleanly: {names:?} {syntax:?}"
        ));
        return Vec::new();
    }
    let checked = ratio_check::check(&loaded);
    if !checked.internal_errors().is_empty() {
        failures.push(format!(
            "{label}: the built-in declarations do not check: {:?}",
            checked.internal_errors()
        ));
    }
    let mut got: Vec<Expected> = checked
        .diagnostics
        .iter()
        .map(|d| {
            let file = loaded.module(d.module).unwrap().path.to_string();
            (file, d.code.to_string(), d.span.line, d.span.col)
        })
        .collect();
    got.sort();
    expected.sort();
    if got != expected {
        let messages: Vec<String> = checked
            .diagnostics
            .iter()
            .map(ToString::to_string)
            .collect();
        failures.push(format!(
            "{label}: diagnostics differ\n  expected {expected:?}\n  got      {got:?}\n  messages {messages:#?}"
        ));
    }
    expected.into_iter().map(|(_, code, _, _)| code).collect()
}

#[test]
fn the_type_taint_and_authored_corpora_check_as_expected() {
    let mut failures = Vec::new();
    let mut seen = BTreeSet::new();
    for (dir, source) in [
        ("types", Source::User),
        ("taint", Source::User),
        ("tools", Source::User),
        ("obligations", Source::User),
        ("effects", Source::User),
        ("dialect", Source::User),
        ("authored", Source::Authored(Area::Session)),
    ] {
        let mut count = 0;
        for path in entries(&corpus(dir)) {
            let is_ratio = path.extension().is_some_and(|e| e == "ratio");
            if !(path.is_dir() || is_ratio) {
                continue;
            }
            count += 1;
            seen.extend(run(&path, &source, &mut failures));
        }
        assert!(count > 0, "no files in conformance/{dir}");
    }
    for code in Code::ALL {
        if !seen.contains(code.as_str()) {
            failures.push(format!("no file expects {code}"));
        }
    }
    assert!(
        failures.is_empty(),
        "{} problem(s):\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Mutation acceptance as standing conformance (R-HL/R6): every positive obligation case
/// `ok-<name>.ratio` of `conformance/obligations/` ships with at least one mutant
/// `mut-<name>-<how>.ratio` (the check deleted, an argument swapped, the check wrapped in a
/// handler, the guard constant-folded), and every mutant expects a checker error, which
/// [`the_type_taint_and_authored_corpora_check_as_expected`] then requires.
#[test]
fn every_obligation_case_ships_with_a_rejected_mutant() {
    let files: Vec<String> = entries(&corpus("obligations"))
        .into_iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    let mut failures = Vec::new();
    for file in &files {
        let stem = file.strip_suffix(".ratio").unwrap_or(file);
        let Some(name) = stem.strip_prefix("ok-") else {
            continue;
        };
        let prefix = format!("mut-{name}-");
        let mutants: Vec<&String> = files.iter().filter(|f| f.starts_with(&prefix)).collect();
        if mutants.is_empty() {
            failures.push(format!("{file}: no mutant `{prefix}*`"));
        }
        for m in mutants {
            let path = corpus("obligations").join(m);
            let main = if path.is_dir() {
                path.join("main.ratio")
            } else {
                path
            };
            let text = fs::read_to_string(&main).unwrap();
            if !text
                .lines()
                .any(|l| l.starts_with("// expect: check-error"))
            {
                failures.push(format!("{m}: a mutant must expect a checker error"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
