//! `ratio check`: finds the package each path names, loads it through the file-system
//! registry, and gathers the diagnostics of every stage that ran (syntax `P`, names `N`, the
//! checker's `C`).

use std::path::{Path, PathBuf};

use ratio::{
    Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, Registry, RegistryError,
    RelPath, Source, Span, StdRegistry,
};

use crate::fsreg::{self, FsRegistry};

/// How bad a diagnostic is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Warning,
    Error,
}

impl Severity {
    pub fn word(self) -> &'static str {
        match self {
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

/// One diagnostic, ready to print.
#[derive(Clone, Debug)]
pub struct Finding {
    /// The file as the person named it (the package root they gave, then the module's path).
    pub file: String,
    pub span: Option<Span>,
    pub severity: Severity,
    pub code: String,
    pub message: String,
    /// The file's text, for the caret line.
    pub source: Option<String>,
}

/// A package to check: where it is and how to name it.
#[derive(Clone, Debug)]
pub struct Target {
    /// The path as given.
    pub given: String,
    /// The folder the entry is in, as the person would write it (`""` for the current one).
    pub root_shown: String,
    pub root: PathBuf,
    pub entry: RelPath,
    /// Whether the path named a folder (the package is named after it) or a file (after it).
    pub folder: bool,
}

/// Why a path names no package.
#[derive(Clone, Debug)]
pub struct PathProblem {
    pub path: String,
    pub reason: String,
}

/// The package a path names: a `.ratio` file (its folder is the source root), or a folder whose
/// entry is `main.ratio`, else the only `.ratio` file in it with a `meta` block.
pub fn target(given: &str) -> Result<Target, PathProblem> {
    let problem = |reason: String| PathProblem {
        path: given.to_owned(),
        reason,
    };
    let path = Path::new(given);
    let meta = std::fs::symlink_metadata(path).map_err(|e| {
        problem(match e.kind() {
            std::io::ErrorKind::NotFound => "no such file or folder".to_owned(),
            _ => format!("cannot be read ({e})"),
        })
    })?;
    if meta.file_type().is_symlink() {
        return Err(problem("is a link, which a package may not be".to_owned()));
    }
    if meta.is_dir() {
        fsreg::check_root(path).map_err(|e| problem(registry_reason(e)))?;
        let entry = folder_entry(path).map_err(problem)?;
        let shown = given.trim_end_matches(['/', '\\']).to_owned();
        return Ok(Target {
            given: given.to_owned(),
            root_shown: shown,
            root: path.to_path_buf(),
            entry,
            folder: true,
        });
    }
    if !meta.is_file() {
        return Err(problem("is neither a file nor a folder".to_owned()));
    }
    if path.extension().and_then(|e| e.to_str()) != Some("ratio") {
        return Err(problem("is not a `.ratio` file".to_owned()));
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| problem("has a file name that is not UTF-8".to_owned()))?;
    let entry =
        RelPath::parse(name).map_err(|e| problem(format!("cannot be a module path: {e}")))?;
    let parent = path.parent().unwrap_or(Path::new(""));
    let (root, shown) = if parent.as_os_str().is_empty() {
        (PathBuf::from("."), String::new())
    } else {
        (
            parent.to_path_buf(),
            given[..given.len() - name.len()]
                .trim_end_matches(['/', '\\'])
                .to_owned(),
        )
    };
    fsreg::check_root(&root).map_err(|e| problem(format!("its folder {}", registry_reason(e))))?;
    Ok(Target {
        given: given.to_owned(),
        root_shown: shown,
        root,
        entry,
        folder: false,
    })
}

fn registry_reason(e: ratio::RegistryError) -> String {
    match e {
        ratio::RegistryError::NotFound => "is not a folder".to_owned(),
        ratio::RegistryError::Link => "is a link, which a package root may not be".to_owned(),
        ratio::RegistryError::TooLarge => "is too large".to_owned(),
        ratio::RegistryError::Other => "cannot be read".to_owned(),
    }
}

/// A folder's entry: `main.ratio`, else the only `.ratio` file directly in it that declares
/// `meta`. Candidates are read through the registry's rules (no links, size first).
fn folder_entry(dir: &Path) -> Result<RelPath, String> {
    let max = ratio::names::Limits::default().max_file_bytes;
    let main = RelPath::parse("main.ratio").map_err(|e| e.to_string())?;
    match fsreg::read_under(dir, &main, max) {
        Ok(_) => return Ok(main),
        Err(ratio::RegistryError::NotFound) => {}
        Err(e) => return Err(format!("main.ratio {}", registry_reason(e))),
    }
    let listing = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    for entry in listing {
        let entry = entry.map_err(|e| e.to_string())?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if Path::new(&name).extension().and_then(|e| e.to_str()) != Some("ratio") {
            continue;
        }
        let Ok(rel) = RelPath::parse(&name) else {
            continue;
        };
        let Ok(bytes) = fsreg::read_under(dir, &rel, max) else {
            continue;
        };
        let parsed = ratio::parse(&String::from_utf8_lossy(&bytes));
        if parsed.module.meta.is_some() {
            found.push(rel);
        }
    }
    found.sort();
    match found.len() {
        1 => Ok(found.remove(0)),
        0 => Err("has no main.ratio and no .ratio file with a `meta` block".to_owned()),
        _ => Err(format!(
            "has no main.ratio and several .ratio files with a `meta` block ({}); name one",
            found
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// The built-in registry of a `--std` run: the folders named on the command line, over the
/// packages embedded in the library, so a package under test shadows the embedded one of its
/// name and may import the others.
struct StdOverlay {
    disk: FsRegistry,
    embedded: StdRegistry,
}

impl Registry for StdOverlay {
    fn find(&self, source: &Source, name: &PackageName) -> Result<Option<RelPath>, RegistryError> {
        match self.disk.find(source, name)? {
            Some(entry) => Ok(Some(entry)),
            None => self.embedded.find(source, name),
        }
    }

    fn read(
        &self,
        package: &PackageId,
        path: &RelPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RegistryError> {
        if self.disk.has(&package.name) {
            self.disk.read(package, path, max_bytes)
        } else {
            self.embedded.read(package, path, max_bytes)
        }
    }
}

/// A `user:` name for a package: its folder's or file's name when that is a valid package name,
/// else `main`; a name already taken gets a number.
fn package_name(target: &Target, registry: &FsRegistry) -> PackageName {
    let base = if target.folder {
        target
            .root
            .canonicalize()
            .ok()
            .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
            .unwrap_or_default()
    } else {
        target.entry.stem().to_owned()
    };
    let base =
        PackageName::parse(&base).map_or_else(|_| "main".to_owned(), |n| n.as_str().to_owned());
    let mut candidate = base.clone();
    let mut n = 2;
    loop {
        if let Ok(name) = PackageName::parse(&candidate)
            && !registry.has(&name)
        {
            return name;
        }
        candidate = format!("{base}_{n}");
        n += 1;
    }
}

/// A finding about a `--std` package's folder or manifest, not about a source line.
fn std_finding(file: String, code: &str, message: String) -> Finding {
    Finding {
        file,
        span: None,
        severity: Severity::Error,
        code: code.to_owned(),
        message,
        source: None,
    }
}

/// Names each target and registers it: a `user:` name from its folder or file, or with `std`
/// the folder's name, which must be a package name (a folder with `main.ratio`). Returns the
/// registry, the names, and which targets were refused (reported in `findings`).
pub(crate) fn register(
    targets: &[Target],
    std: bool,
    findings: &mut Vec<Finding>,
) -> (FsRegistry, Vec<PackageName>, Vec<bool>) {
    let mut registry = FsRegistry::new(if std { Source::Std } else { Source::User });
    let mut names = Vec::with_capacity(targets.len());
    let mut skipped = vec![false; targets.len()];
    for (i, t) in targets.iter().enumerate() {
        if std {
            let folder_name = t
                .root
                .canonicalize()
                .ok()
                .and_then(|p| p.file_name().and_then(|n| n.to_str()).map(str::to_owned))
                .unwrap_or_default();
            let valid = t.folder
                && t.entry.as_str() == "main.ratio"
                && PackageName::parse(&folder_name).is_ok_and(|n| !registry.has(&n));
            if let (true, Ok(name)) = (valid, PackageName::parse(&folder_name)) {
                registry.add(name.clone(), t.root.clone(), t.entry.clone());
                names.push(name);
            } else {
                skipped[i] = true;
                names.push(PackageName::parse("main").expect("a name"));
                findings.push(std_finding(
                    t.given.clone(),
                    "std-layout",
                    "a built-in package is a folder named for the package, with its entry in `main.ratio`"
                        .to_owned(),
                ));
            }
        } else {
            let name = package_name(t, &registry);
            registry.add(name.clone(), t.root.clone(), t.entry.clone());
            names.push(name);
        }
    }
    (registry, names, skipped)
}

/// The findings about a `--std` package's `meta` block.
fn manifest_findings(t: &Target, name: &PackageName, findings: &mut Vec<Finding>) {
    let Ok(bytes) = fsreg::read_under(&t.root, &t.entry, usize::MAX) else {
        return;
    };
    for problem in ratio::std_manifest_problems(name.as_str(), &String::from_utf8_lossy(&bytes)) {
        findings.push(std_finding(
            display_file(&t.root_shown, t.entry.as_str()),
            "std-manifest",
            problem,
        ));
    }
}

/// Checks every target, each as its own package. Without `std` they are `user:` packages that
/// may import one another as `user:<name>` and the built-in `std:` packages of the library. With
/// `std` (`ratio check --std`) each folder is the built-in package `std:<folder name>`, with the
/// rules of that source: it may import only `std:` packages (the others named with it and the
/// embedded ones), and its `meta` must be the manifest chapter 10 describes.
#[allow(clippy::too_many_lines)]
pub fn check_all(targets: &[Target], std: bool) -> (Vec<Finding>, Vec<String>) {
    let source = if std { Source::Std } else { Source::User };
    let mut findings = Vec::new();
    let (registry, names, skipped) = register(targets, std, &mut findings);
    let embedded = StdRegistry::embedded();
    let overlay = StdOverlay {
        disk: registry.clone(),
        embedded,
    };
    let memory = MemoryRegistry::new();
    let packages = if std {
        Loader::new(&memory, &overlay)
    } else {
        Loader::new(&registry, &embedded)
    };
    let mut internal = Vec::new();
    for (i, (t, name)) in targets.iter().zip(&names).enumerate() {
        if skipped[i] {
            continue;
        }
        if std {
            manifest_findings(t, name, &mut findings);
        }
        let qualified = match QualifiedName::parse(&format!("{source}:{}", name.as_str())) {
            Ok(q) => q,
            Err(e) => {
                internal.push(format!("{}: {e}", t.given));
                continue;
            }
        };
        let loaded = packages.load(&qualified);
        let shown = |m: ratio::names::ModuleId| -> (String, Option<String>) {
            match loaded.module(m) {
                Some(module) => {
                    let file = display_file(
                        &targets_root(targets, &names, &module.package, &source),
                        module.path.as_str(),
                    );
                    (file, Some(module.source.clone()))
                }
                None => (t.given.clone(), None),
            }
        };
        for module in &loaded.modules {
            let file = display_file(
                &targets_root(targets, &names, &module.package, &source),
                module.path.as_str(),
            );
            for d in &module.syntax {
                findings.push(Finding {
                    file: file.clone(),
                    span: Some(d.span),
                    severity: Severity::Error,
                    code: d.code.to_string(),
                    message: d.message.clone(),
                    source: Some(module.source.clone()),
                });
            }
        }
        for d in &loaded.diagnostics {
            let (file, source, span) = match d.at {
                Some((m, span)) => {
                    let (file, source) = shown(m);
                    (file, source, Some(span))
                }
                None => (t.given.clone(), None, None),
            };
            findings.push(Finding {
                file,
                span,
                severity: if d.code.is_warning() {
                    Severity::Warning
                } else {
                    Severity::Error
                },
                code: d.code.to_string(),
                message: d.message.clone(),
                source,
            });
        }
        if loaded.entry.is_none() {
            continue;
        }
        let checked = ratio::check(&loaded);
        internal.extend(checked.internal_errors().iter().cloned());
        for d in &checked.diagnostics {
            let (file, source) = shown(d.module);
            findings.push(Finding {
                file,
                span: Some(d.span),
                severity: if d.code.is_warning() {
                    Severity::Warning
                } else {
                    Severity::Error
                },
                code: d.code.to_string(),
                message: d.message.clone(),
                source,
            });
        }
    }
    findings.sort_by(|a, b| {
        let at = |f: &Finding| f.span.map_or((0, 0), |s| (s.line, s.col));
        (&a.file, at(a), &a.code).cmp(&(&b.file, at(b), &b.code))
    });
    // A module imported by two packages named together is reported once.
    findings.dedup_by(|a, b| {
        a.file == b.file && a.span == b.span && a.code == b.code && a.message == b.message
    });
    (findings, internal)
}

/// The root a package of the load was given with, as the person wrote it.
fn targets_root(
    targets: &[Target],
    names: &[PackageName],
    package: &ratio::PackageId,
    source: &Source,
) -> String {
    targets
        .iter()
        .zip(names)
        .find(|(_, n)| package.source == *source && **n == package.name)
        .map_or_else(|| package.to_string(), |(t, _)| t.root_shown.clone())
}

pub(crate) fn display_file(root: &str, path: &str) -> String {
    if root.is_empty() {
        path.to_owned()
    } else {
        format!("{root}/{path}")
    }
}

/// Loads one target as `ratio check` does (slice T: what `ratio test` runs): a `user:`
/// package, or with `std` the built-in package of its folder over the embedded ones. `None`
/// when a `--std` target is not a package folder (the check reports why).
pub fn load(target: &Target, std: bool) -> Option<ratio::Loaded> {
    load_with(std::slice::from_ref(target), std)
}

/// As [`load`] for the first of `targets`, with the others registered beside it so its imports
/// of them resolve (`ratio test --with`).
pub fn load_with(targets: &[Target], std: bool) -> Option<ratio::Loaded> {
    let source = if std { Source::Std } else { Source::User };
    let mut ignored = Vec::new();
    let (registry, names, skipped) = register(targets, std, &mut ignored);
    if skipped[0] {
        return None;
    }
    let qualified = QualifiedName::parse(&format!("{source}:{}", names[0].as_str())).ok()?;
    let embedded = StdRegistry::embedded();
    let memory = MemoryRegistry::new();
    let loaded = if std {
        let overlay = StdOverlay {
            disk: registry.clone(),
            embedded,
        };
        Loader::new(&memory, &overlay).load(&qualified)
    } else {
        Loader::new(&registry, &embedded).load(&qualified)
    };
    Some(loaded)
}
