//! The `examples` conformance category (chapter 10, "The conformance suite"): the example
//! packages of chapters 08 and 09 as programs under `conformance/examples/`, one folder per
//! example with its entry `main.ratio`.
//!
//! A file starts with header lines and a blank line, then the example exactly as the
//! specification prints it:
//!
//! ```text
//! // expect: check-ok                       (or `check-error C0004 at 7:13`, `check-warning …`)
//! // source: 09-examples.md 2               (the chapter and which of its `ratio` blocks)
//! ```
//!
//! Positions count the header's lines. An example named `std:<name>` is checked as the built-in
//! package of that name (so a `std` package's import rule applies); any other is a `user:`
//! package. Examples are checked, not run: running needs a host and models.
//!
//! Two agreement checks keep the specification and the corpus together: the program of each file
//! equals the block it names, and every `ratio` block of chapter 09 (and chapter 08's
//! `std:default`) is named by a file.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use ratio::{
    Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source, StdRegistry,
};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The ` ```ratio ` blocks of a chapter, each as the text between the fences.
fn blocks(chapter: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut current: Option<String> = None;
    for line in chapter.lines() {
        match &mut current {
            None if line.starts_with("```ratio") => current = Some(String::new()),
            Some(text) if line.starts_with("```") => {
                found.push(std::mem::take(text));
                current = None;
            }
            Some(text) => {
                text.push_str(line);
                text.push('\n');
            }
            None => {}
        }
    }
    found
}

struct Example {
    dir: String,
    header: Vec<String>,
    program: String,
}

fn examples() -> Vec<Example> {
    let root = repo().join("conformance/examples");
    let mut folders: Vec<PathBuf> = fs::read_dir(&root)
        .expect("conformance/examples/")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    folders.sort();
    folders
        .into_iter()
        .map(|folder| {
            let dir = folder.file_name().unwrap().to_string_lossy().into_owned();
            let text = fs::read_to_string(folder.join("main.ratio"))
                .unwrap_or_else(|e| panic!("{dir}/main.ratio: {e}"));
            let mut header = Vec::new();
            let mut rest = text.as_str();
            while let Some(line_end) = rest.find('\n') {
                let line = &rest[..line_end];
                if !(line.starts_with("// expect:") || line.starts_with("// source:")) {
                    break;
                }
                header.push(line.to_owned());
                rest = &rest[line_end + 1..];
            }
            let program = rest.strip_prefix('\n').unwrap_or(rest).to_owned();
            Example {
                dir,
                header,
                program,
            }
        })
        .collect()
}

/// The `check-*` expectations of a header, as `(severity word, code, line, column)`.
fn expectations(example: &Example) -> Vec<(String, String, u32, u32)> {
    let mut found = Vec::new();
    for line in &example.header {
        let Some(expect) = line.strip_prefix("// expect: ") else {
            continue;
        };
        let words: Vec<&str> = expect.split_whitespace().collect();
        match words.as_slice() {
            ["check-ok"] => {}
            [kind @ ("check-error" | "check-warning"), code, "at", at] => {
                let (l, c) = at.split_once(':').expect("line:column");
                found.push((
                    (*kind).to_owned(),
                    (*code).to_owned(),
                    l.parse().expect("a line"),
                    c.parse().expect("a column"),
                ));
            }
            _ => panic!("{}: bad expectation `{expect}`", example.dir),
        }
    }
    found.sort();
    found
}

/// The `name` of the example's `meta`, as written.
fn meta_name(program: &str) -> String {
    let at = program.find("name:").expect("a meta name");
    let rest = &program[at + "name:".len()..];
    let start = rest.find('"').expect("a quoted name") + 1;
    let len = rest[start..].find('"').expect("a closing quote");
    rest[start..start + len].to_owned()
}

#[test]
fn every_example_checks_as_it_expects() {
    let all = examples();
    assert_eq!(
        all.len(),
        9,
        "chapters 08 and 09 hold nine example packages"
    );
    let mut failures = Vec::new();
    for example in &all {
        let name = meta_name(&example.program);
        let (source, package) = match name.strip_prefix("std:") {
            Some(bare) => (Source::Std, bare.to_owned()),
            None => (Source::User, name.clone()),
        };
        let id = PackageId::new(source.clone(), PackageName::parse(&package).unwrap());
        let mut registry = MemoryRegistry::new();
        let mut builtin = MemoryRegistry::new();
        // The text the loader reads has the header too, so positions are the file's.
        let header = example.header.join(
            "
",
        );
        let full = format!(
            "{header}
{}",
            example.program
        );
        let target = if source == Source::Std {
            &mut builtin
        } else {
            &mut registry
        };
        let entry = RelPath::parse("main.ratio").unwrap();
        target.set_entry(&id, entry.clone());
        target.add_file(&id, entry, full.into_bytes());
        let embedded = StdRegistry::embedded();
        let loaded = if source == Source::Std {
            Loader::new(&registry, &builtin).load(&QualifiedName::parse(&name).unwrap())
        } else {
            Loader::new(&registry, &embedded).load(&QualifiedName::parse(&name).unwrap())
        };
        if !loaded.is_clean() {
            failures.push(format!(
                "{}: does not load cleanly: {:?}",
                example.dir,
                loaded
                    .diagnostics
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
            ));
            continue;
        }
        let checked = ratio::check(&loaded);
        failures.extend(
            checked
                .internal_errors()
                .iter()
                .map(|e| format!("{}: internal: {e}", example.dir)),
        );
        let mut got: Vec<(String, String, u32, u32)> = checked
            .diagnostics
            .iter()
            .map(|d| {
                let kind = if d.code.is_warning() {
                    "check-warning"
                } else {
                    "check-error"
                };
                (kind.to_owned(), d.code.to_string(), d.span.line, d.span.col)
            })
            .collect();
        got.sort();
        let want = expectations(example);
        if got != want {
            failures.push(format!(
                "{}: diagnostics differ\n  expected {want:?}\n  got      {got:?}",
                example.dir
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn the_examples_equal_the_blocks_of_the_specification() {
    let mut named = BTreeSet::new();
    let mut failures = Vec::new();
    for example in examples() {
        let Some(source) = example
            .header
            .iter()
            .find_map(|l| l.strip_prefix("// source: "))
        else {
            failures.push(format!("{}: no `// source:` header line", example.dir));
            continue;
        };
        let Some((chapter, number)) = source.split_once(' ') else {
            failures.push(format!("{}: bad source `{source}`", example.dir));
            continue;
        };
        let Ok(index) = number.parse::<usize>() else {
            failures.push(format!("{}: bad block number `{number}`", example.dir));
            continue;
        };
        let text = fs::read_to_string(repo().join("spec").join(chapter))
            .unwrap_or_else(|e| panic!("spec/{chapter}: {e}"));
        match index
            .checked_sub(1)
            .and_then(|i| blocks(&text).into_iter().nth(i))
        {
            Some(block) if block == example.program => {}
            Some(_) => failures.push(format!(
                "{}: differs from block {index} of spec/{chapter}",
                example.dir
            )),
            None => failures.push(format!(
                "{}: spec/{chapter} has no block {index}",
                example.dir
            )),
        }
        named.insert((chapter.to_owned(), index));
    }
    // Every example block of chapter 09, and `std:default` in chapter 08, is a conformance file.
    let ch9 = fs::read_to_string(repo().join("spec/09-examples.md")).unwrap();
    for i in 1..=blocks(&ch9).len() {
        if !named.contains(&("09-examples.md".to_owned(), i)) {
            failures.push(format!(
                "block {i} of spec/09-examples.md has no conformance file"
            ));
        }
    }
    if !named.contains(&("08-imperium.md".to_owned(), 1)) {
        failures
            .push("`std:default` (spec/08-imperium.md block 1) has no conformance file".to_owned());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
