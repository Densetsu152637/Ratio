//! The Lite dialect's table and reference (chapter 02, "Dialects"; R-HL/S10A): the table is a
//! subset of the built-ins of chapter 06, the generated reference stays within 2,000 tokens and
//! follows the tables, and a program that checks under `dialect: lite` checks, with the same
//! diagnostics, without the field. The refusals per family are the corpus
//! `conformance/dialect/` (`tests/conformance.rs`).

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use ratio_check::dialect::{LITE_BUILTINS, is_declared_builtin, lite_reference, reference_of};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

/// The tokens of a text by the project's rule: one per four bytes, rounded up.
fn tokens(text: &str) -> usize {
    text.len().div_ceil(4)
}

fn conformance(file: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../conformance")
        .join(file)
}

#[test]
fn the_lite_table_is_a_small_subset_of_the_builtins() {
    assert!(
        LITE_BUILTINS.len() <= 40,
        "Lite admits about 40 built-ins, not {}",
        LITE_BUILTINS.len()
    );
    let unique: BTreeSet<&&str> = LITE_BUILTINS.iter().collect();
    assert_eq!(
        unique.len(),
        LITE_BUILTINS.len(),
        "a built-in is listed twice"
    );
    // Chapter 06's list (generated from the chapter): every Lite entry is one of its rows.
    let listing = fs::read_to_string(conformance("builtins.txt")).unwrap();
    let all: BTreeSet<&str> = listing
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| l.split('\t').next())
        .collect();
    for entry in LITE_BUILTINS {
        assert!(
            all.contains(entry),
            "`{entry}` is not a built-in of chapter 06"
        );
        assert!(
            is_declared_builtin(entry),
            "`{entry}` has no declaration in the checker's tables"
        );
    }
}

#[test]
fn the_lite_table_admits_no_trust_site_and_no_write_or_reach() {
    // The families Lite must never reach, by name: a table edit that admits one fails here as
    // well as in the corpus.
    let refused_modules = [
        "agents.", "session.", "memory.", "meta.", "state.", "rand.", "time.", "log.", "trace.",
        "json.", "re.", "math.", "hash.", "map.", "maybe.", "either.",
    ];
    let refused_names = [
        "trust",
        "as_task",
        "declassify",
        "par",
        "race",
        "par_map",
        "par_fold",
        "retry",
        "timeout",
        "cached",
        "memo",
        "once",
        "rate_limit",
        "tools.write_file",
        "tools.edit_file",
        "tools.run_command",
        "tools.run_background",
        "tools.web_fetch",
        "tools.web_search",
        "tools.mcp_call",
        "tools.call_tool",
        "tools.dispatch",
        "context.main",
    ];
    for entry in LITE_BUILTINS {
        assert!(
            !refused_modules.iter().any(|m| entry.starts_with(m)),
            "`{entry}` is in a module Lite must leave out"
        );
        assert!(
            !refused_names.contains(entry),
            "`{entry}` must stay out of Lite"
        );
    }
}

#[test]
fn the_reference_is_short_whole_and_generated_from_the_tables() {
    let reference = lite_reference();
    assert!(
        tokens(&reference) <= 2000,
        "the reference is {} tokens",
        tokens(&reference)
    );
    assert!(!reference.contains("no declaration"), "{reference}");
    for entry in LITE_BUILTINS {
        let name = entry.split_once('.').map_or(*entry, |(_, n)| n);
        assert!(
            reference.contains(&format!("fn {name}")),
            "the reference lacks `{entry}`:\n{reference}"
        );
    }
    // It follows its sources: change a signature in the table, and the reference changes;
    // drop an entry from the list, and the reference loses it.
    let tables = [("list", "@pure fn len<T>(xs: [T]) -> Int {}\n")];
    let before = reference_of(&["list.len"], &tables);
    let changed = [("list", "@pure fn len<T>(xs: [T], deep: Bool) -> Int {}\n")];
    let after = reference_of(&["list.len"], &changed);
    assert_ne!(before, after);
    assert!(after.contains("deep: Bool"));
    assert!(!reference_of(&[], &tables).contains("len"));
    // An entry with no declaration is shown as such (the shipped table has none).
    assert!(reference_of(&["list.len"], &[]).contains("no declaration"));
}

/// The diagnostics (code, line, column) of a one-file package.
fn diagnostics(source: &str) -> Vec<(String, u32, u32)> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let rel = RelPath::parse("main.ratio").unwrap();
    registry.set_entry(&package, rel.clone());
    registry.add_file(&package, rel, source.as_bytes().to_vec());
    let builtin = MemoryRegistry::new();
    let loaded = Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
    assert!(loaded.is_clean(), "does not load: {:?}", loaded.diagnostics);
    ratio_check::check(&loaded)
        .diagnostics
        .iter()
        .map(|d| (d.code.to_string(), d.span.line, d.span.col))
        .collect()
}

#[test]
fn a_program_clean_in_lite_is_clean_in_the_full_language_alike() {
    let mut seen = 0;
    let dir = conformance("dialect");
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let one_file = path.extension().is_some_and(|e| e == "ratio");
        if !one_file || !(name.starts_with("ok-lite-") || name.starts_with("run-lite-")) {
            continue;
        }
        let lite = fs::read_to_string(&path).unwrap();
        let full = lite.replace(", dialect: lite", "");
        assert_ne!(lite, full, "{name}: no `dialect: lite` to remove");
        assert_eq!(diagnostics(&lite), Vec::new(), "{name} under Lite");
        assert_eq!(
            diagnostics(&full),
            Vec::new(),
            "{name} in the full language"
        );
        seen += 1;
    }
    assert!(
        seen >= 5,
        "expected the Lite corpus, found {seen} program(s)"
    );
}

#[test]
fn a_refusal_is_the_only_difference_the_dialect_makes() {
    // Every refused program is clean in the full language apart from its own errors: remove the
    // field and the `C0065` findings go, and nothing else appears.
    let dir = conformance("dialect");
    let mut seen = 0;
    for entry in fs::read_dir(&dir).unwrap().flatten() {
        let path = entry.path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !path.is_file() || !(name.starts_with("err-lite-") && name != "err-lite-dialect.ratio") {
            continue;
        }
        let lite = fs::read_to_string(&path).unwrap();
        let full = lite.replace(", dialect: lite", "");
        assert_ne!(lite, full, "{name}: no `dialect: lite` to remove");
        let under_lite = diagnostics(&lite);
        assert!(
            under_lite.iter().all(|(code, _, _)| code == "C0065"),
            "{name}"
        );
        assert!(!under_lite.is_empty(), "{name}: nothing refused");
        let in_full: Vec<_> = diagnostics(&full)
            .into_iter()
            .filter(|(code, _, _)| code != "C0065")
            .collect();
        // The full language may refuse a program for its own reasons (a trust site in the
        // authored area, say), never because of the dialect.
        assert!(
            in_full.is_empty(),
            "{name}: full-language errors {in_full:?}"
        );
        seen += 1;
    }
    assert!(
        seen >= 10,
        "expected the refusal corpus, found {seen} program(s)"
    );
}
