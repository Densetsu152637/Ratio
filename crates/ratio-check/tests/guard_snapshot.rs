//! The guarded-effect lint's warnings (`C0039`, `C0053`) over every conformance program, against
//! a snapshot taken before the checker gained its "stated" analysis (`C0058`): that analysis
//! shares the lint's walk, and must not change a single one of its warnings.
//!
//! Each `.ratio` file under `conformance/` is checked as a package of one file, and each folder
//! with a `main.ratio` (and no `std/` or `authored/` folder) as a package of its files; programs
//! that do not load cleanly are skipped. The snapshot lists every `C0039` and `C0053` as
//! `<path> <code> <line>:<col>`. `RATIO_BLESS=1` rewrites it (only for a deliberate change to the
//! lint, reviewed with its diff).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_check::Code;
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

/// The `C0039` and `C0053` of one program, or `None` when it does not load cleanly.
fn warnings(path: &Path) -> Option<Vec<(String, u32, u32, String)>> {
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
    let mut found: Vec<(String, u32, u32, String)> = checked
        .diagnostics
        .iter()
        .filter(|d| matches!(d.code, Code::ModelGuard | Code::ModelTrust))
        .map(|d| {
            let file = loaded.module(d.module).unwrap().path.to_string();
            (file, d.span.line, d.span.col, d.code.to_string())
        })
        .collect();
    found.sort();
    Some(found)
}

#[test]
fn the_guarded_effect_lint_is_unchanged_on_every_conformance_program() {
    let base = root();
    let mut all = Vec::new();
    programs(&base, &mut all);
    let mut text = String::new();
    let mut checked = 0usize;
    for path in &all {
        let Some(found) = warnings(path) else {
            continue;
        };
        checked += 1;
        let rel = path
            .strip_prefix(&base)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        for (file, line, col, code) in found {
            let _ = writeln!(text, "{rel} {file} {code} {line}:{col}");
        }
    }
    assert!(checked > 100, "only {checked} programs loaded");
    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guard_snapshot.txt");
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
        let candidate = Path::new(&dir).join("guard_snapshot.txt");
        if let Err(err) = fs::write(candidate, &text) {
            eprintln!("could not save guard snapshot candidate: {err}");
        }
        panic!("the guard snapshot differs from the checked-in baseline");
    }
    assert!(
        want == text,
        "the lint's warnings changed\n--- snapshot\n{want}\n--- now\n{text}"
    );
}
