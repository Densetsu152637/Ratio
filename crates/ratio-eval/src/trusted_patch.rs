//! Canonical item replacement for user-owned patch proposals.

use std::collections::BTreeSet;

use ratio_check::report::ChangeNotice;
use ratio_names::{
    Loaded, LoadedModule, Loader, Lookup, PackageId, QualifiedName, Registry, RegistryError,
    RelPath, Source, version_of,
};
use ratio_syntax::ast::{Item, ItemKind, Module};

#[path = "trusted_patch_config.rs"]
mod config;
#[path = "trusted_patch_slice.rs"]
mod slice;

/// Maximum decoded proposal size in UTF-8 bytes.
pub const MAX_PATCH_BYTES: usize = 8 * 1024;

/// A replacement for one existing entry-module item.
#[derive(Clone, Copy, Debug)]
pub struct PatchOp<'a> {
    pub at: &'a str,
    pub replace: &'a str,
}

/// The package and version to which the operations apply.
#[derive(Debug)]
pub struct Proposal<'a> {
    pub name: &'a str,
    pub base_version: &'a str,
    pub ops: &'a [PatchOp<'a>],
}

/// A candidate could not be constructed under the patch rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    TooLarge,
    WrongBase,
    InvalidItem,
    ProtectedItem,
    NonConstantConfiguration,
    WidenedConfiguration,
    TrustBoundary,
    Check,
    Canary,
}

/// The rechecked source and whether it needs an instruction-text warning.
#[derive(Debug)]
pub struct Candidate {
    pub source: String,
    pub instruction_text_changed: bool,
}

impl Candidate {
    /// The checker notices in review order, with instruction text changes first.
    pub fn check_summary(&self) -> impl Iterator<Item = ChangeNotice> {
        self.instruction_text_changed
            .then_some(ChangeNotice::InstructionTextChanged)
            .into_iter()
    }

    /// The message a review surface displays when the patch may change instructions.
    #[must_use]
    pub fn instruction_warning(&self) -> Option<&'static str> {
        self.instruction_text_changed
            .then_some(ChangeNotice::InstructionTextChanged.message())
    }
}

/// Reload a user package and check its canonical replacement in the same registry snapshot.
///
/// The host supplies a canary verdict for the checked package, including any verify steps the
/// author requires. The returned source is candidate data. This routine does not promote it.
///
/// # Errors
///
/// Refuses stale or malformed proposals, changes that might widen authority, and candidates
/// which fail loading, checking or the supplied canary.
pub fn propose_patch(
    registry: &dyn Registry,
    builtin: &dyn Registry,
    proposal: &Proposal<'_>,
    allowed_models: &BTreeSet<String>,
    canary: impl FnOnce(&Loaded) -> bool,
) -> Result<Candidate, Refusal> {
    proposal.check_size()?;
    let name = QualifiedName::parse(proposal.name).map_err(|_| Refusal::WrongBase)?;
    if name.lookup != Lookup::In(Source::User) || name.range.is_some() {
        return Err(Refusal::WrongBase);
    }
    let base = Loader::new(registry, builtin).load(&name);
    let entry = base
        .entry
        .and_then(|id| base.module(id))
        .ok_or(Refusal::WrongBase)?;
    if version_of(&entry.ast).is_none_or(|v| v.to_string() != proposal.base_version) {
        return Err(Refusal::WrongBase);
    }
    if !base.is_clean() {
        return Err(Refusal::Check);
    }
    let base_check = ratio_check::check(&base);
    if !base_check.is_clean() {
        return Err(Refusal::Check);
    }

    let patched = canonical_replacements(&entry.ast, proposal)?;
    let source = patched.to_source();
    let candidate = load_patched(registry, builtin, &name, entry, &source);
    if !candidate.is_clean() || !same_dependencies(&base, &candidate) {
        return Err(Refusal::Check);
    }
    let candidate_check = ratio_check::check(&candidate);
    if !candidate_check.is_clean() {
        return Err(Refusal::Check);
    }
    slice::check(&base, &base_check, &candidate, &candidate_check)?;
    config::check(&entry.ast, &patched, allowed_models)?;
    config::check_inline(
        &base,
        &base_check,
        &candidate,
        &candidate_check,
        allowed_models,
    )?;
    if !ratio_check::weakenings(
        &base_check.guarantees,
        &candidate_check.guarantees,
        &entry.package.to_string(),
    )
    .is_empty()
    {
        return Err(Refusal::ProtectedItem);
    }
    if !canary(&candidate) {
        return Err(Refusal::Canary);
    }
    Ok(Candidate {
        source,
        instruction_text_changed: instruction_changed(&entry.ast, &patched),
    })
}

/// Load `name` with `source` in place of its entry module, as [`propose_patch`] loads the
/// candidate it checks. `entry` is the entry module of the base in the same registry snapshot.
#[must_use]
pub fn load_patched(
    registry: &dyn Registry,
    builtin: &dyn Registry,
    name: &QualifiedName,
    entry: &LoadedModule,
    source: &str,
) -> Loaded {
    let overlay = Overlay {
        registry,
        package: &entry.package,
        path: &entry.path,
        source,
    };
    Loader::new(&overlay, builtin).load(name)
}

fn words(source: &str) -> impl Iterator<Item = &str> {
    source.split(|c: char| !(c.is_alphanumeric() || c == '_'))
}

fn item_source(item: &Item) -> String {
    Module {
        meta: None,
        items: vec![item.clone()],
        span: item.span,
    }
    .to_source()
}

fn instruction_changed(base: &Module, candidate: &Module) -> bool {
    base.items.iter().zip(&candidate.items).any(|(old, new)| {
        let old = item_source(old);
        let new = item_source(new);
        old != new
            && [&old, &new].into_iter().any(|item| {
                item.contains('"')
                    || words(item).any(|word| matches!(word, "prompt" | "system" | "system_append"))
            })
    })
}

fn same_dependencies(base: &Loaded, candidate: &Loaded) -> bool {
    base.entry == candidate.entry
        && base.modules.len() == candidate.modules.len()
        && base
            .modules
            .iter()
            .zip(&candidate.modules)
            .enumerate()
            .all(|(index, (old, new))| {
                old.package == new.package
                    && old.path == new.path
                    && old.imports == new.imports
                    && (base.entry.is_some_and(|id| id.0 == index) || old.source == new.source)
            })
}

struct Overlay<'a> {
    registry: &'a dyn Registry,
    package: &'a PackageId,
    path: &'a RelPath,
    source: &'a str,
}

impl Registry for Overlay<'_> {
    fn find(
        &self,
        source: &Source,
        name: &ratio_names::PackageName,
    ) -> Result<Option<RelPath>, RegistryError> {
        self.registry.find(source, name)
    }

    fn read(
        &self,
        package: &PackageId,
        path: &RelPath,
        max_bytes: usize,
    ) -> Result<Vec<u8>, RegistryError> {
        if package != self.package || path != self.path {
            return self.registry.read(package, path, max_bytes);
        }
        if self.source.len() > max_bytes {
            return Err(RegistryError::TooLarge);
        }
        Ok(self.source.as_bytes().to_vec())
    }
}

impl Proposal<'_> {
    fn check_size(&self) -> Result<(), Refusal> {
        let mut size = self.name.len().saturating_add(self.base_version.len());
        for op in self.ops {
            size = size
                .saturating_add(op.at.len())
                .saturating_add(op.replace.len());
            if size > MAX_PATCH_BYTES {
                return Err(Refusal::TooLarge);
            }
        }
        if size > MAX_PATCH_BYTES {
            return Err(Refusal::TooLarge);
        }
        Ok(())
    }
}

fn item_key(item: &Item) -> Option<(&'static str, &str)> {
    match &item.kind {
        ItemKind::Fn(item) => Some(("fn", &item.name.name)),
        ItemKind::Harness(item) if !item.tool => Some(("harness", &item.name.name)),
        ItemKind::Harness(item) => Some(("tool", &item.name.name)),
        ItemKind::Prompt(item) => Some(("prompt", &item.name.name)),
        ItemKind::Const(item) => Some(("const", &item.name.name)),
        _ => None,
    }
}

fn canonical_replacements(base: &Module, proposal: &Proposal<'_>) -> Result<Module, Refusal> {
    proposal.check_size()?;
    let mut candidate = ratio_syntax::parse(&base.to_source()).module;
    let mut replaced = BTreeSet::new();
    for op in proposal.ops {
        let key = op.at.split_once(' ').ok_or(Refusal::InvalidItem)?;
        let mut matching = candidate
            .items
            .iter_mut()
            .filter(|item| item_key(item) == Some(key));
        let original = matching.next().ok_or(Refusal::InvalidItem)?;
        if matching.next().is_some() || !replaced.insert(key) {
            return Err(Refusal::InvalidItem);
        }
        let parsed = ratio_syntax::parse(op.replace);
        if !parsed.is_clean() || parsed.module.meta.is_some() || parsed.module.items.len() != 1 {
            return Err(Refusal::InvalidItem);
        }
        let mut items = parsed.module.items.into_iter();
        let replacement = items.next().ok_or(Refusal::InvalidItem)?;
        if item_key(&replacement) != Some(key) || replacement.public != original.public {
            return Err(Refusal::InvalidItem);
        }
        let mut attributes = replacement.clone();
        attributes.docs.clone_from(&original.docs);
        attributes.kind.clone_from(&original.kind);
        if original
            .attrs
            .iter()
            .any(|attr| attr.name.name == "invariant")
            || item_source(original) != item_source(&attributes)
        {
            return Err(Refusal::ProtectedItem);
        }
        *original = replacement;
    }
    Ok(candidate)
}
