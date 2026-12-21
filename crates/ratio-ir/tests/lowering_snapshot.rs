//! Lowering over every conformance program that loads and checks cleanly, against a snapshot:
//! the IR hash, the closure hash, the overlay hash, a hash of the canonical text of each
//! package and of its test overlay, and a hash of the whole program's debug form (every node,
//! span and type), for the program lowered without and with its tests. Scorer and closure
//! hashes depend on lowering, so a restructuring of the lowering walkers must leave every line
//! unchanged. `RATIO_BLESS=1` rewrites the snapshot (only for a deliberate change).

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_ir::{Program, canon};
use ratio_names::{Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source};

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

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

fn describe(text: &mut String, label: &str, program: &Program) {
    let _ = writeln!(
        text,
        "  {label} program={:016x}",
        fnv(&format!("{program:?}"))
    );
    for (i, p) in program.packages.iter().enumerate() {
        let canonical = canon::canonical_text(program, i).map_or(0, |t| fnv(&t));
        let overlay = canon::overlay_text(program, i).map_or(0, |t| fnv(&t));
        let _ = writeln!(
            text,
            "  {label} {} hash={} closure={} overlay={} canon={canonical:016x} overlay-text={overlay:016x}",
            p.name,
            p.hash_hex(),
            p.closure_hash_hex(),
            ratio_check::hex(&p.overlay_hash),
        );
    }
}

fn lowered(path: &Path, text: &mut String, rel: &str) -> bool {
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
            file.file_name().unwrap().to_string_lossy().into_owned()
        } else {
            "main.ratio".to_owned()
        };
        let Ok(rel_path) = RelPath::parse(&name) else {
            return false;
        };
        if name == "main.ratio" {
            registry.set_entry(&package, rel_path.clone());
        }
        let Ok(bytes) = fs::read(file) else {
            return false;
        };
        registry.add_file(&package, rel_path, bytes);
    }
    let builtin = MemoryRegistry::new();
    let name = QualifiedName {
        lookup: ratio_names::Lookup::In(Source::User),
        name: PackageName::parse("app").unwrap(),
        range: None,
    };
    let loaded = Loader::new(&registry, &builtin).load(&name);
    if !loaded.is_clean() {
        return false;
    }
    let checked = ratio_check::check(&loaded);
    if !checked.is_clean() {
        return false;
    }
    let _ = writeln!(text, "{rel}");
    match ratio_ir::lower(&loaded, &checked) {
        Ok(p) => describe(text, "lower", &p),
        Err(e) => {
            let _ = writeln!(text, "  lower error {e:?}");
        }
    }
    match ratio_ir::lower_tests(&loaded, &checked) {
        Ok(p) => describe(text, "tests", &p),
        Err(e) => {
            let _ = writeln!(text, "  tests error {e:?}");
        }
    }
    true
}

#[test]
fn lowering_is_unchanged_on_every_conformance_program() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../conformance");
    let mut all = Vec::new();
    programs(&base, &mut all);
    let mut text = String::new();
    let mut done = 0usize;
    for path in &all {
        let rel = path
            .strip_prefix(&base)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        if lowered(path, &mut text, &rel) {
            done += 1;
        }
    }
    assert!(done > 50, "only {done} programs lowered");
    let snapshot = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/lowering_snapshot.txt");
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
        let candidate = Path::new(&dir).join("lowering_snapshot.txt");
        if let Err(err) = fs::write(candidate, &text) {
            eprintln!("could not save lowering snapshot candidate: {err}");
        }
        panic!("the lowering snapshot differs from the checked-in baseline");
    }
    assert!(
        want == text,
        "the lowering output changed (see the diff of the snapshot)"
    );
}
