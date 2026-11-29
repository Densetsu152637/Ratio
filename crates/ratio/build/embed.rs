//! The scan of a `std/` tree and the Rust table generated from it.
//!
//! The build script (`build.rs`) generates the facade's built-in package table from it, and the
//! facade's `std` test includes the same file, so the mechanism is tested on a fixture tree
//! as it runs on the real `std/`. Only the standard library is used.

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use ratio_names::PackageName;

/// The entry file every package has.
pub const ENTRY: &str = "main.ratio";

/// A package found on disk: its folder's name and its `.ratio` files, by path in the package
/// (always `/`-separated), in byte order; and its test data (slice T): the `fixtures/*.json`
/// and `golden/*.txt` files directly in those folders, by name without the extension.
#[derive(Debug, PartialEq, Eq)]
pub struct Package {
    pub name: String,
    pub files: Vec<(String, PathBuf)>,
    pub fixtures: Vec<(String, PathBuf)>,
    pub goldens: Vec<(String, PathBuf)>,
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
        if let Err(why) = PackageName::parse(&name) {
            return Err(format!("{}: not a package name: {why}", path.display()));
        }
        let mut files = Vec::new();
        collect(&path, "", &mut files)?;
        files.sort();
        if !files.iter().any(|(rel, _)| rel == ENTRY) {
            return Err(format!("{}: no {ENTRY}", path.display()));
        }
        let fixtures = data(&path.join("fixtures"), "json")?;
        let goldens = data(&path.join("golden"), "txt")?;
        packages.push(Package {
            name,
            files,
            fixtures,
            goldens,
        });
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

/// Whether `name` may name a fixture or a golden: the rule `ratio test` reads them by
/// (`[a-z0-9][a-z0-9_.-]{0,63}`, no `..`, no final `.`, no Windows device name as its stem).
#[must_use]
pub fn data_name(name: &str) -> bool {
    let b = name.as_bytes();
    let stem = name.split('.').next().unwrap_or("");
    let reserved = matches!(stem, "con" | "prn" | "aux" | "nul")
        || ((stem.starts_with("com") || stem.starts_with("lpt"))
            && stem.len() == 4
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    b.first()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
        && b.len() <= 64
        && !name.contains("..")
        && !name.ends_with('.')
        && !reserved
}

/// The `*.<ext>` files directly in `dir` (a package's `fixtures/` or `golden/`), by name
/// without the extension, in byte order; none when `dir` does not exist.
fn data(dir: &Path, ext: &str) -> Result<Vec<(String, PathBuf)>, String> {
    match fs::symlink_metadata(dir) {
        Err(_) => return Ok(Vec::new()),
        Ok(m) if m.file_type().is_symlink() => {
            return Err(format!("{}: a link, which std may not hold", dir.display()));
        }
        Ok(m) if !m.is_dir() => return Ok(Vec::new()),
        Ok(_) => {}
    }
    let listing = fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut found = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.file_type().is_symlink() {
            return Err(format!(
                "{}: a link, which std may not hold",
                path.display()
            ));
        }
        let Some(file) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(format!("{}: a name that is not UTF-8", path.display()));
        };
        let Some(name) = file.strip_suffix(&format!(".{ext}")) else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if !data_name(name) {
            return Err(format!(
                "{}: `{name}` cannot name a fixture or a golden",
                path.display()
            ));
        }
        found.push((name.to_owned(), path));
    }
    found.sort();
    Ok(found)
}

/// The Rust source of the test data table (slice T): `pub static <name>: &[StdData] = &[...]`,
/// one entry per package with its fixtures and goldens embedded with `include_str!`, read-only.
#[must_use]
pub fn render_data(table: &str, packages: &[Package]) -> String {
    let mut out = format!("pub static {table}: &[StdData] = &[\n");
    let list = |out: &mut String, field: &str, files: &[(String, PathBuf)]| {
        let _ = writeln!(out, "        {field}: &[");
        for (name, path) in files {
            let _ = writeln!(
                out,
                "            StdFile {{ path: {name:?}, source: include_str!({:?}) }},",
                path.display().to_string()
            );
        }
        out.push_str("        ],\n");
    };
    for package in packages {
        let _ = writeln!(out, "    StdData {{\n        package: {:?},", package.name);
        list(&mut out, "fixtures", &package.fixtures);
        list(&mut out, "goldens", &package.goldens);
        out.push_str("    },\n");
    }
    out.push_str("];\n");
    out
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
