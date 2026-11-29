//! Authored harnesses: Ratio's side of `meta.author`, `write_harness` and `run_harness`
//! (chapter 07, "Authored harnesses"; chapter 06, `meta`; stage 21).
//!
//! Imperium stores a model's source in the session's authored area, journals it and runs it;
//! this module is what it asks of the language:
//!
//! 1. [`validate`]: the `name` and `source` of a `meta.author` call or a `write_harness` tool
//!    call, before anything is stored (`Invalid`: a bad name, or more than 64 KiB).
//! 2. [`check_authored`]: loads the package from the host's registry as source `authored` (the
//!    source is where the registry holds the package, never anything its text says), checks it
//!    under the authored rules (no trust site in its closure, no `@turn`, untrusted parameters
//!    on every harness a model can run, results forced untrusted at `meta.harness`), lowers
//!    it, and gives its **closure hash**, its diagnostics and, for each harness, whether a
//!    model may run it. A package with errors has no closure hash and is not loadable.
//! 3. [`decode_arguments`](crate::interp::args::decode_arguments): a model's `run_harness`
//!    arguments, decoded through the parameter schemas for a harness of any source, refused
//!    when a parameter type holds trusted text.
//!
//! The closure hash of any package a host loads is also on
//! [`LoadedProgram::closures`](crate::interp::LoadedProgram::closures) and
//! [`ir::Package::closure_hash`](crate::ir::Package::closure_hash).

use ratio_check::{Checked, HarnessCheck};
use ratio_ir::Program;
use ratio_names::{Area, Loaded, Loader, Lookup, PackageName, QualifiedName, Registry, Source};

/// The most bytes of one authored package's source (chapter 07).
pub const MAX_AUTHORED_BYTES: usize = 64 * 1024;

/// Why `meta.author` or `write_harness` refuses its input (`Invalid`). The messages do not
/// repeat the model's text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthorError {
    /// The name is not a package name (ASCII identifiers joined by `.`, at most 128 bytes, no
    /// keyword or device name) or holds a source or area (`std:x`, `session/x`).
    BadName,
    /// The source is over [`MAX_AUTHORED_BYTES`].
    TooLarge { bytes: usize },
}

impl std::fmt::Display for AuthorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthorError::BadName => f.write_str(
                "an authored harness's name is ASCII identifiers joined by `.`, at most 128 \
                 bytes, with no source or area",
            ),
            AuthorError::TooLarge { bytes } => write!(
                f,
                "an authored package holds at most {MAX_AUTHORED_BYTES} bytes, not {bytes}"
            ),
        }
    }
}

impl std::error::Error for AuthorError {}

/// Checks `meta.author`'s `name` and `source` before the host stores anything: the name is
/// the bare package name (the host qualifies it as `authored:session/<name>`).
///
/// # Errors
///
/// [`AuthorError`].
pub fn validate(name: &str, source: &str) -> Result<PackageName, AuthorError> {
    if source.len() > MAX_AUTHORED_BYTES {
        return Err(AuthorError::TooLarge {
            bytes: source.len(),
        });
    }
    // A qualified or area name (`std:x`, `session/x`) is refused by the package-name rule.
    PackageName::parse(name).map_err(|_| AuthorError::BadName)
}

/// The qualified name of authored package `name` in `area`.
#[must_use]
pub fn qualified(area: Area, name: &PackageName) -> QualifiedName {
    QualifiedName {
        lookup: Lookup::In(Source::Authored(area)),
        name: name.clone(),
        range: None,
    }
}

/// Whether a model may run one harness with `run_harness`, and why not.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The harness's module path and name (`main.ratio`, `vote`).
    pub module: String,
    pub name: String,
    /// `Ok` when a model may run it; else why not ("not runnable by models"): not `pub`, an
    /// entry, a parameter not schema-able or holding trusted text.
    pub runnable_by_models: Result<(), String>,
}

/// What [`check_authored`] found.
#[derive(Debug)]
pub struct AuthoredCheck {
    /// `authored:<area>/<name>`.
    pub name: String,
    /// The load (its diagnostics, and every file's text, which a host journals as untrusted).
    pub loaded: Loaded,
    /// The check (its diagnostics, the `C` codes of the authored rules among them).
    pub checked: Checked,
    /// `harnesses.check`'s summary: what the package may do, its tools, its harnesses.
    pub summary: HarnessCheck,
    /// The lowered program, when the package loaded and checked cleanly.
    pub program: Option<Program>,
    /// The package's closure hash, when it is loadable.
    pub closure_hash: Option<[u8; 32]>,
    /// Each harness of the package and whether a model may run it.
    pub offers: Vec<Offer>,
}

impl AuthoredCheck {
    /// Whether the package may be loaded and run: it loaded, checked and lowered cleanly.
    #[must_use]
    pub fn loadable(&self) -> bool {
        self.closure_hash.is_some()
    }

    /// The closure hash in lower-case hexadecimal (`AuthoredVersion.closure_hash`).
    #[must_use]
    pub fn closure_hash_hex(&self) -> Option<String> {
        self.closure_hash.map(|h| ratio_check::hex(&h))
    }

    /// Every diagnostic of the load and the check, as text (`AuthoredVersion.diagnostics`,
    /// which a host shows as untrusted: messages may quote the model's names).
    #[must_use]
    pub fn diagnostics(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for m in &self.loaded.modules {
            out.extend(m.syntax.iter().map(|d| format!("{}: {d}", m.path)));
        }
        out.extend(self.loaded.diagnostics.iter().map(ToString::to_string));
        for d in &self.checked.diagnostics {
            let file = self
                .loaded
                .module(d.module)
                .map_or_else(String::new, |m| m.path.to_string());
            out.push(format!("{file}:{d}"));
        }
        out
    }
}

/// Loads `authored:<area>/<name>` from `registry` (and `std` from `builtin`), checks it under
/// the authored rules and computes its closure hash.
#[must_use]
pub fn check_authored(
    registry: &dyn Registry,
    builtin: &dyn Registry,
    area: Area,
    name: &PackageName,
) -> AuthoredCheck {
    let q = qualified(area, name);
    let loaded = Loader::new(registry, builtin).load(&q);
    let mut checked = ratio_check::check(&loaded);
    let summary = checked.harness_check(&loaded);
    let program = ratio_ir::lower(&loaded, &checked).ok();
    let entry_package = loaded
        .entry
        .and_then(|e| loaded.module(e))
        .map(|m| m.package.to_string());
    let closure_hash = match (&program, &entry_package) {
        (Some(p), Some(name)) => p
            .packages
            .iter()
            .find(|pk| &pk.name == name)
            .map(|pk| pk.closure_hash),
        _ => None,
    };
    let offers = summary
        .harnesses
        .iter()
        .map(|h| Offer {
            module: loaded
                .module(h.module)
                .map_or_else(String::new, |m| m.path.to_string()),
            name: h.name.clone(),
            runnable_by_models: h.runnable_by_models.clone(),
        })
        .collect();
    AuthoredCheck {
        name: q.to_string(),
        loaded,
        checked,
        summary,
        program,
        closure_hash,
        offers,
    }
}
