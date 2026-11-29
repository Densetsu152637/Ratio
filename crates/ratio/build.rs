//! Generates the built-in package table: every package folder of `std/` at the root of the
//! repository, embedded with `include_str!` (chapter 10, "Crates"). A change to a file, a
//! package added or one removed reruns this script and rebuilds the library. An empty `std/`
//! gives an empty table. The same generator makes the table of the test fixture tree.

#[path = "build/embed.rs"]
mod embed;

use std::path::{Path, PathBuf};

fn main() {
    let manifest =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=build/embed.rs");
    for (root, table, file) in [
        (manifest.join("../../std"), "STD_TABLE", "std_table.rs"),
        (
            manifest.join("tests/fixtures/std"),
            "FIXTURE_TABLE",
            "fixture_table.rs",
        ),
    ] {
        generate(&root, table, &out.join(file));
    }
    // The built-in packages' test data (slice T): their fixtures and goldens, read-only.
    let std = manifest.join("../../std");
    let packages = embed::scan(&std).unwrap_or_else(|problem| {
        eprintln!("error: {problem}");
        std::process::exit(1);
    });
    let target = out.join("std_data.rs");
    if let Err(e) = std::fs::write(&target, embed::render_data("STD_DATA", &packages)) {
        eprintln!("error: {}: {e}", target.display());
        std::process::exit(1);
    }
}

/// Writes the table of the packages under `root` to `target`, and tells cargo what to watch.
fn generate(root: &Path, table: &str, target: &Path) {
    // A directory is watched recursively: a file added, removed or changed anywhere in it.
    println!("cargo:rerun-if-changed={}", root.display());
    let packages = match embed::scan(root) {
        Ok(packages) => packages,
        Err(problem) => {
            eprintln!("error: {problem}");
            std::process::exit(1);
        }
    };
    if let Err(e) = std::fs::write(target, embed::render(table, &packages)) {
        eprintln!("error: {}: {e}", target.display());
        std::process::exit(1);
    }
}
