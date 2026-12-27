//! Every checker diagnostic (code, level, position and message, in the order the checker
//! reports them) over every conformance program, against a snapshot: the conformance
//! corpora pin each diagnostic's code and position in any order, so this pins the order and
//! the text, which a refactor of the checker's walks must not change.
//!
//! Each `.ratio` file under `conformance/` is checked as a package of one file, and each folder
//! with a `main.ratio` (and no `std/` or `authored/` folder) as a package of its files; programs
//! that do not load cleanly are skipped. `RATIO_BLESS=1` rewrites the snapshot (only for a
//! deliberate change to a diagnostic, reviewed with its diff).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance")
}

fn sorted(dir: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

/// Every program under `dir`: single files, and folders that are packages.
fn programs(dir: &Path, out: &mut Vec<PathBuf>) {
    for path in sorted(dir) {
        if path.is_dir() {
            let package = path.join("main.ratio").is_file()
                && !path.join("std").exists()
                && !path.join("authored").exists();
            if package {
                out.push(path);
            } else {
                programs(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "ratio") {
            out.push(path);
        }
    }
}

/// The diagnostics of one program in report order, or `None` when it does not load cleanly.
fn diagnostics(path: &Path) -> Option<Vec<String>> {
    let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
    let mut registry = MemoryRegistry::new();
    let files: Vec<PathBuf> = if path.is_dir() {
        sorted(path)
            .into_iter()
            .filter(|p| p.extension().is_some_and(|e| e == "ratio"))
            .collect()
    } else {
        vec![path.to_path_buf()]
    };
    for file in &files {
        let name = if path.is_dir() {
            file.file_name()?.to_string_lossy().into_owned()
        } else {
            "main.ratio".to_owned()
        };
        let rel = RelPath::parse(&name).ok()?;
        if name == "main.ratio" {
            registry.set_entry(&package, rel.clone());
        }
        registry.add_file(&package, rel, fs::read(file).ok()?);
    }
    let builtin = MemoryRegistry::new();
    let name = QualifiedName {
        lookup: ratio_names::Lookup::In(Source::User),
        name: PackageName::parse("app").unwrap(),
        range: None,
    };
    let loaded = Loader::new(&registry, &builtin).load(&name);
    if !loaded.is_clean() {
        return None;
    }
    let checked = ratio_check::check(&loaded);
    let found = checked
        .diagnostics
        .iter()
        .map(|d| {
            let file = loaded.module(d.module).unwrap().path.to_string();
            format!(
                "{file} {} {}:{} {}",
                d.code,
                d.span.line,
                d.span.col,
                d.message.replace('\n', "\\n")
            )
        })
        .collect();
    Some(found)
}

#[test]
fn the_checker_diagnostics_are_unchanged_on_every_conformance_program() {
    let base = root();
    let mut all = Vec::new();
    programs(&base, &mut all);
    let mut text = String::new();
    let mut checked = 0usize;
    for path in &all {
        let Some(found) = diagnostics(path) else {
            continue;
        };
        checked += 1;
        let rel = path
            .strip_prefix(&base)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for line in found {
            let _ = writeln!(text, "{rel} {line}");
        }
    }
    assert!(checked > 100, "only {checked} programs loaded");
    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/diagnostics_snapshot.txt");
    if std::env::var_os("RATIO_BLESS").is_some() {
        fs::write(&snapshot, &text).unwrap();
        return;
    }
    let want = fs::read_to_string(&snapshot)
        .unwrap_or_default()
        .replace("\r\n", "\n");
    if want != text
        && let Some(dir) = std::env::var_os("RATIO_SNAPSHOT_DIR").filter(|dir| !dir.is_empty())
    {
        let candidate = Path::new(&dir).join("diagnostics_snapshot.txt");
        if let Err(err) = fs::write(candidate, &text) {
            eprintln!("could not save diagnostics snapshot candidate: {err}");
        }
        panic!("the diagnostics snapshot differs from the checked-in baseline");
    }
    assert!(
        want == text,
        "the checker's diagnostics changed\n--- snapshot\n{want}\n--- now\n{text}"
    );
}
