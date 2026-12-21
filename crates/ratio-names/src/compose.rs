//! Compose a host-loaded authored closure without adding source imports.

use std::collections::{HashMap, HashSet};

use crate::{Limits, Loaded, LoadedModule, ModuleId, Source, scope};

/// Why two independently loaded closures could not share a module table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompositionError {
    UncleanLoad,
    WrongSource,
    ConflictingModule,
    InvalidImport,
    LimitExceeded,
}

impl Loaded {
    /// Compose a user load and a separately loaded authored candidate. Import edges stay
    /// within the original closures. The user entry and its indices remain unchanged.
    ///
    /// # Errors
    ///
    /// Refuses invalid sources, unclean loads, conflicting files and imports, or a combined
    /// table beyond the supplied loader bounds.
    pub fn with_authored_candidate(
        &self,
        candidate: &Self,
        limits: Limits,
    ) -> Result<Self, CompositionError> {
        if !self.is_clean() || !candidate.is_clean() {
            return Err(CompositionError::UncleanLoad);
        }
        let root = self.entry.and_then(|id| self.module(id));
        let authored = candidate.entry.and_then(|id| candidate.module(id));
        if !root.is_some_and(|m| m.package.source == Source::User)
            || !authored.is_some_and(|m| matches!(m.package.source, Source::Authored(_)))
        {
            return Err(CompositionError::WrongSource);
        }
        let mut indices: HashMap<_, _> = self
            .modules
            .iter()
            .enumerate()
            .map(|(i, module)| ((&module.package, &module.path), ModuleId(i)))
            .collect();
        let mut next = self.modules.len();
        let mapping: Vec<_> = candidate
            .modules
            .iter()
            .map(|module| {
                *indices
                    .entry((&module.package, &module.path))
                    .or_insert_with(|| {
                        let id = ModuleId(next);
                        next += 1;
                        id
                    })
            })
            .collect();
        let packages: HashSet<_> = indices.keys().map(|(package, _)| *package).collect();
        if next > limits.max_modules || packages.len() > limits.max_packages {
            return Err(CompositionError::LimitExceeded);
        }
        let mut modules = self.modules.clone();
        for (module, id) in candidate.modules.iter().zip(mapping.iter().copied()) {
            let mut remapped = module.clone();
            for target in remapped.imports.values_mut() {
                *target = *mapping
                    .get(target.0)
                    .ok_or(CompositionError::InvalidImport)?;
            }
            if let Some(existing) = modules.get(id.0) {
                if existing.source != remapped.source
                    || existing.ast != remapped.ast
                    || existing.imports != remapped.imports
                {
                    return Err(CompositionError::ConflictingModule);
                }
            } else {
                modules.push(remapped);
            }
        }
        validate_edges(&modules)?;
        let mut diagnostics = Vec::new();
        let scopes = scope::build(&modules, &vec![true; modules.len()], &mut diagnostics);
        for (module, scope) in modules.iter_mut().zip(scopes) {
            module.scope = scope;
        }
        let loaded = Self {
            modules,
            entry: self.entry,
            diagnostics,
        };
        if !loaded.is_clean() {
            return Err(CompositionError::UncleanLoad);
        }
        Ok(loaded)
    }
}

fn validate_edges(modules: &[LoadedModule]) -> Result<(), CompositionError> {
    for module in modules {
        for target in module.imports.values() {
            let other = modules
                .get(target.0)
                .ok_or(CompositionError::InvalidImport)?;
            if module.package != other.package
                && !module.package.source.may_import(&other.package.source)
            {
                return Err(CompositionError::InvalidImport);
            }
        }
    }
    Ok(())
}
