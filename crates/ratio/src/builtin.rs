//! Stage 23 (Ratio's part): the built-in packages, `std:<name>`.
//!
//! Their sources live in `std/` at the root of this repository, one folder per package with its
//! entry file `main.ratio`; the build script embeds every `.ratio` file in the library
//! (`build.rs`), so a host gets exactly the `std` of the release it depends on and a change to
//! any of those files rebuilds the library. [`std_packages`] lists them and [`StdRegistry`] is
//! the [`Registry`] a [`Loader`](crate::Loader) takes as its built-in registry. A built-in
//! package has [`Source::Std`] and nothing else produces that source: authored areas, the user's
//! folder, plugins and projects cannot name themselves `std`, and nothing here writes.
//!
//! An empty `std/` gives an empty list, and the registry then finds no package.

use ratio_names::{
    PackageId, PackageName, Registry, RegistryError, RelPath, Source, Version, version_of,
};

/// One embedded `.ratio` file of a built-in package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StdFile {
    /// The path in the package, `/`-separated (`main.ratio`, `sub/helper.ratio`).
    pub path: &'static str,
    /// The file's text.
    pub source: &'static str,
}

/// A built-in package: its folder's name in `std/` (`default` for `std:default`) and its files,
/// in path order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StdPackage {
    pub name: &'static str,
    pub files: &'static [StdFile],
}

impl StdPackage {
    /// The entry file's path in every package.
    pub const ENTRY: &'static str = "main.ratio";

    /// The qualified name a program imports it by: `std:default`.
    #[must_use]
    pub fn qualified_name(&self) -> String {
        format!("std:{}", self.name)
    }

    /// The package's identity under the registry: [`Source::Std`] and its name, or `None` when
    /// the folder's name is not a package name (`std/` is validated at build time and by the
    /// tests, so this does not happen for the embedded table).
    #[must_use]
    pub fn id(&self) -> Option<PackageId> {
        Some(PackageId::new(
            Source::Std,
            PackageName::parse(self.name).ok()?,
        ))
    }

    /// The embedded file at `path`.
    #[must_use]
    pub fn file(&self, path: &str) -> Option<&'static StdFile> {
        self.files.iter().find(|f| f.path == path)
    }

    /// The entry file, `main.ratio`.
    #[must_use]
    pub fn entry(&self) -> Option<&'static StdFile> {
        self.file(Self::ENTRY)
    }

    /// The `version` of the entry's `meta` block, when it is a plain version string.
    #[must_use]
    pub fn version(&self) -> Option<Version> {
        let parsed = crate::parse(self.entry()?.source);
        version_of(&parsed.module)
    }
}

include!(concat!(env!("OUT_DIR"), "/std_table.rs"));

/// Every built-in package of this release, in name order. Empty until `std/` holds packages.
#[must_use]
pub fn std_packages() -> &'static [StdPackage] {
    STD_TABLE
}

/// What is wrong with a built-in package's `meta` block, as one message per problem: its `name`
/// must be the string `std:<name>` (the folder's name), and it needs a `version` that reads as
/// `MAJOR.MINOR.PATCH` and a `description` string. `entry_source` is the text of its
/// `main.ratio`. Empty when the manifest is as chapter 10's layout requires.
#[must_use]
pub fn std_manifest_problems(name: &str, entry_source: &str) -> Vec<String> {
    use crate::ast::{ExprKind, FieldInit, Lit};
    let parsed = crate::parse(entry_source);
    let Some(meta) = parsed.module.meta.as_ref() else {
        return vec!["has no `meta` block".to_owned()];
    };
    let text = |field: &str| -> Option<String> {
        meta.fields.iter().find_map(|f| match f {
            FieldInit::Field { name, value } if name.name == field => match &value.kind {
                ExprKind::Lit(Lit::Str(lit)) => ratio_names::plain_text(lit),
                _ => None,
            },
            _ => None,
        })
    };
    let mut problems = Vec::new();
    let expected = format!("std:{name}");
    match text("name") {
        Some(found) if found == expected => {}
        Some(found) => problems.push(format!(
            "`meta.name` is \"{found}\", but the folder is `{name}`, so it must be \"{expected}\""
        )),
        None => problems.push(format!("`meta.name` must be the string \"{expected}\"")),
    }
    if version_of(&parsed.module).is_none() {
        problems.push("`meta.version` must be a string `MAJOR.MINOR.PATCH`".to_owned());
    }
    if text("description").is_none_or(|d| d.trim().is_empty()) {
        problems.push("`meta.description` must be a non-empty string".to_owned());
    }
    problems
}

/// The built-in registry over a table of packages: [`StdRegistry::embedded`] is this release's.
/// It answers only for [`Source::Std`], never writes, and refuses nothing a host's own registry
/// would need to: the files are `'static` text.
#[derive(Clone, Copy, Debug)]
pub struct StdRegistry {
    packages: &'static [StdPackage],
}

impl StdRegistry {
    /// The packages embedded in this library.
    #[must_use]
    pub const fn embedded() -> Self {
        StdRegistry {
            packages: STD_TABLE,
        }
    }

    /// A registry over another table of the same shape (a test's fixture tree, or a host's
    /// test double).
    #[must_use]
    pub const fn over(packages: &'static [StdPackage]) -> Self {
        StdRegistry { packages }
    }

    fn package(&self, name: &PackageName) -> Option<&'static StdPackage> {
        self.packages.iter().find(|p| p.name == name.as_str())
    }
}

impl Registry for StdRegistry {
    fn find(&self, source: &Source, name: &PackageName) -> Result<Option<RelPath>, RegistryError> {
        if *source != Source::Std {
            return Ok(None);
        }
        let Some(entry) = self.package(name).and_then(StdPackage::entry) else {
            return Ok(None);
        };
        RelPath::parse(entry.path)
            .map(Some)
            .map_err(|_| RegistryError::Other)
    }

    fn read(
        &self,
        package: &PackageId,
        path: &RelPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RegistryError> {
        if package.source != Source::Std {
            return Err(RegistryError::NotFound);
        }
        let file = self
            .package(&package.name)
            .and_then(|p| p.file(path.as_str()))
            .ok_or(RegistryError::NotFound)?;
        if file.source.len() > max_bytes {
            return Err(RegistryError::TooLarge);
        }
        Ok(file.source.as_bytes().to_vec())
    }
}
