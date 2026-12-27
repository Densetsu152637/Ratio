//! The parsed source a program was lowered from, in the form a review compares (not part of
//! the canonical form or of any IR or closure hash).

use ratio_syntax::review::ReviewModule;

use crate::Program;

/// The source of one module.
#[derive(Clone, Debug)]
pub struct SourceModule {
    /// The package's name, as in [`crate::Package::name`].
    pub package: String,
    /// The module's path in its package.
    pub path: String,
    /// Whether the file's `meta` header says `dialect: lite`.
    pub lite: bool,
    /// `None` if the tree is nested too deep to write; such a program cannot be reviewed.
    pub form: Option<ReviewModule>,
}

impl Program {
    /// `sha256` over the whole parsed source of every module, dependencies included, so that
    /// whitespace and ordinary comments are all that can differ under one value. `None` if a
    /// module has no form.
    #[must_use]
    pub fn source_hash(&self) -> Option<[u8; 32]> {
        let mut modules = Vec::with_capacity(self.sources.len());
        for module in &self.sources {
            let full = &module.form.as_ref()?.full;
            modules.push(format!(
                "{}:{}\n{}:{}\n{}:{full}\n",
                module.package.len(),
                module.package,
                module.path.len(),
                module.path,
                full.len(),
            ));
        }
        modules.sort_unstable();
        Some(ratio_check::sha256(modules.concat().as_bytes()))
    }
}
