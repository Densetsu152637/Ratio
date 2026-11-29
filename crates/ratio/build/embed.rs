//! The scan of a `std/` tree and the Rust table generated from it.
//!
//! The build script (`build.rs`) generates the facade's built-in package table from it, and the
//! facade's `std` test includes the same file, so the mechanism is tested on a fixture tree
//! as it runs on the real `std/`. Only the standard library is used.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// The entry file every package has.
pub const ENTRY: &str = "main.ratio";

/// A package found on disk: its folder's name and its `.ratio` files, by path in the package
/// (always `/`-separated), in byte order.
#[derive(Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub files: Vec<(String, PathBuf)>,
}

/// The packages under `root`, in name order. A missing `root`, or one with no package folder
/// in it (files such as `README.md` are not packages), gives none.
///
/// # Errors
///
/// A package folder with a name that cannot name a package, a link anywhere in the tree, a
/// package without `main.ratio`, or a file that cannot be read.
pub fn scan(root: &Path) -> Result<Vec<Package>, String> {
    let Ok(listing) = fs::read_dir(root) else {
        return Ok(Vec::new());
    };
    let mut folders = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|e| format!("{}: {e}", root.display()))?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| format!("{}: {} is not UTF-8", root.display(), n.display()))?;
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| format!("{}: {e}", entry.path().display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{}: a link, which std may not hold",
                entry.path().display()
            ));
        }
        if meta.is_dir() && !name.starts_with('.') {
            folders.push((name, entry.path()));
        }
    }
    folders.sort();
    let mut packages = Vec::new();
    for (name, path) in folders {
        if !is_package_name(&name) {
            return Err(format!(
                "{}: `{name}` is not a package name (ASCII identifiers joined by `.`)",
                path.display()
            ));
        }
        let mut files = Vec::new();
        collect(&path, "", &mut files)?;
        files.sort();
        if !files.iter().any(|(rel, _)| rel == ENTRY) {
            return Err(format!("{}: no {ENTRY}", path.display()));
        }
        packages.push(Package { name, files });
    }
    Ok(packages)
}

/// Adds every `.ratio` file under `dir` (shown as `prefix` in the package) to `files`.
fn collect(dir: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) -> Result<(), String> {
    let listing = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in listing {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = entry.path();
        let name = entry
            .file_name()
            .into_string()
            .map_err(|n| format!("{}: {} is not UTF-8", dir.display(), n.display()))?;
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{}: a link, which std may not hold",
                path.display()
            ));
        }
        let rel = format!("{prefix}{name}");
        if meta.is_dir() {
            collect(&path, &format!("{rel}/"), files)?;
        } else if meta.is_file() && Path::new(&name).extension().is_some_and(|e| e == "ratio") {
            files.push((rel, path));
        }
    }
    Ok(())
}

/// ASCII identifiers (letters, digits, `_`, not starting with a digit) joined by `.`.
fn is_package_name(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|word| {
            let mut bytes = word.bytes();
            bytes
                .next()
                .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
}

/// The Rust source of the table: `pub static <name>: &[StdPackage] = &[...]`, each file's text
/// embedded with `include_str!` (so editing a file rebuilds the library).
#[must_use]
pub fn render(table: &str, packages: &[Package]) -> String {
    let mut out = format!("pub static {table}: &[StdPackage] = &[\n");
    for package in packages {
        let _ = write!(
            out,
            "    StdPackage {{\n        name: {:?},\n        files: &[\n",
            package.name
        );
        for (rel, path) in &package.files {
            let _ = writeln!(
                out,
                "            StdFile {{ path: {rel:?}, source: include_str!({:?}) }},\n",
                path.display().to_string()
            );
        }
        out.push_str("        ],\n    },\n");
    }
    out.push_str("];\n");
    out
}
