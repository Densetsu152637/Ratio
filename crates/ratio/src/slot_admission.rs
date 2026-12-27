//! Host admission of a pinned, independently checked authored delegation candidate.

use std::sync::Arc;

use crate::{Loaded, Prepared, interp, ir, names};

/// One explicit user selection of a separately loaded authored candidate.
#[derive(Clone, Copy)]
pub struct AuthoredSlot<'a> {
    /// Slot module path and declaration name in the user package.
    pub slot: (&'a str, &'a str),
    /// Harness module path and declaration name in the authored package.
    pub harness: (&'a str, &'a str),
    /// Exact authored closure previously evaluated and chosen by the host.
    pub closure_hash: [u8; 32],
}

/// Why the host could not prepare a program with the selected authored harness.
#[derive(Debug)]
pub enum SlotAdmissionError {
    /// A load has diagnostics or lacks an entry.
    InvalidLoad,
    /// A closure did not check or lower successfully.
    Lower(ir::LowerError),
    /// The source closures could not share a module table.
    Composition(names::CompositionError),
    /// The candidate is not authored or its closure differs from the host's pin.
    WrongCandidate,
    /// Composition changed a package's IR or closure fingerprint, or its authored status.
    FingerprintChanged,
    /// The candidate would add tools to the program's model tool table.
    AdditionalModelTools,
    /// The combined IR could not be prepared.
    Prepare(interp::PrepareError),
    /// The requested harness or slot was unavailable or incompatible.
    Selection(interp::SlotSelectionError),
    /// The declared packages were refused.
    Declare(interp::DeclareError),
    /// The declared packages hold more than [`interp::MAX_DECLARED_BYTES`] of source.
    PackagesTooLarge,
}

/// Prepare a user package with one explicitly selected authored slot, keeping both
/// packages' source imports and closure fingerprints intact.
///
/// # Errors
///
/// Refuses any check failure, stale pin or changed package fingerprint, invalid
/// composition, extra model tools from the candidate, or incompatible selection.
pub fn prepare_with_authored_slot(
    user: &Loaded,
    authored: &Loaded,
    choice: AuthoredSlot<'_>,
    limits: names::Limits,
) -> Result<Arc<Prepared>, SlotAdmissionError> {
    let root = entry_name(user)?;
    let candidate = entry_name(authored)?;
    let independent_user = checked_lower(user)?;
    let independent_authored = checked_lower(authored)?;
    let pinned = independent_authored.packages.iter().any(|package| {
        package.name == candidate && package.authored && package.closure_hash == choice.closure_hash
    });
    if !pinned {
        return Err(SlotAdmissionError::WrongCandidate);
    }
    let loaded = user
        .with_authored_candidate(authored, limits)
        .map_err(SlotAdmissionError::Composition)?;
    let combined = checked_lower(&loaded)?;
    for package in independent_user
        .packages
        .iter()
        .chain(&independent_authored.packages)
    {
        if !combined.packages.iter().any(|joined| {
            joined.name == package.name
                && joined.hash == package.hash
                && joined.closure_hash == package.closure_hash
                && joined.authored == package.authored
        }) {
            return Err(SlotAdmissionError::FingerprintChanged);
        }
    }
    if adds_model_tools(&combined, &independent_user) {
        return Err(SlotAdmissionError::AdditionalModelTools);
    }
    let mut prepared = interp::prepare(&combined).map_err(SlotAdmissionError::Prepare)?;
    Arc::get_mut(&mut prepared)
        .ok_or(SlotAdmissionError::InvalidLoad)?
        .select_slot(
            (&root, choice.slot.0, choice.slot.1),
            (&candidate, choice.harness.0, choice.harness.1),
        )
        .map_err(SlotAdmissionError::Selection)?;
    Ok(prepared)
}

/// Prepare a program with the packages the host declares for `meta.harness`, checked and
/// lowered as authored harnesses are admitted, and linked into the one program. A harness of
/// one of them is then loaded at run time by the host naming its package and harness.
///
/// # Errors
///
/// Refuses too many or too large packages, any check failure, a changed package fingerprint,
/// invalid composition and a package that would add model tools.
pub fn prepare_with_host_packages(
    user: &Loaded,
    packages: &[&Loaded],
    limits: names::Limits,
) -> Result<Arc<Prepared>, SlotAdmissionError> {
    if packages.len() > interp::MAX_DECLARED_PACKAGES {
        return Err(SlotAdmissionError::Declare(
            interp::DeclareError::TooManyPackages,
        ));
    }
    let mut loaded = user.clone();
    let mut names = Vec::new();
    let mut alone = vec![checked_lower(user)?];
    let mut bytes = 0usize;
    for package in packages {
        let name = entry_name(package)?;
        bytes = package
            .modules
            .iter()
            .filter(|m| m.package.to_string() == name)
            .fold(bytes, |n, m| n.saturating_add(m.source.len()));
        if bytes > interp::MAX_DECLARED_BYTES {
            return Err(SlotAdmissionError::PackagesTooLarge);
        }
        alone.push(checked_lower(package)?);
        loaded = loaded
            .with_host_package(package, limits)
            .map_err(SlotAdmissionError::Composition)?;
        names.push(name);
    }
    let combined = checked_lower(&loaded)?;
    same_fingerprints(&alone, &combined)?;
    if adds_model_tools(&combined, &alone[0]) {
        return Err(SlotAdmissionError::AdditionalModelTools);
    }
    let mut prepared = interp::prepare(&combined).map_err(SlotAdmissionError::Prepare)?;
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    Arc::get_mut(&mut prepared)
        .ok_or(SlotAdmissionError::InvalidLoad)?
        .declare_harness_packages(&names)
        .map_err(SlotAdmissionError::Declare)?;
    Ok(prepared)
}

fn same_fingerprints(
    alone: &[ir::Program],
    combined: &ir::Program,
) -> Result<(), SlotAdmissionError> {
    for package in alone.iter().flat_map(|p| &p.packages) {
        if !combined.packages.iter().any(|joined| {
            joined.name == package.name
                && joined.hash == package.hash
                && joined.closure_hash == package.closure_hash
                && joined.authored == package.authored
        }) {
            return Err(SlotAdmissionError::FingerprintChanged);
        }
    }
    Ok(())
}

/// Whether a module outside the user's packages declares a model tool.
fn adds_model_tools(combined: &ir::Program, user: &ir::Program) -> bool {
    combined.modules.iter().any(|module| {
        !user.packages.iter().any(|p| p.name == module.package)
            && module
                .items
                .iter()
                .flatten()
                .any(|item| matches!(item.kind, ir::ItemKind::Harness { tool: Some(_), .. }))
    })
}

fn entry_name(loaded: &Loaded) -> Result<String, SlotAdmissionError> {
    loaded
        .entry
        .and_then(|id| loaded.module(id))
        .map(|module| module.package.to_string())
        .ok_or(SlotAdmissionError::InvalidLoad)
}

fn checked_lower(loaded: &Loaded) -> Result<ir::Program, SlotAdmissionError> {
    if !loaded.is_clean() {
        return Err(SlotAdmissionError::InvalidLoad);
    }
    ir::lower(loaded, &crate::check(loaded)).map_err(SlotAdmissionError::Lower)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Scope;
    use crate::host::Host;
    use crate::names::{
        Area, Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    };

    const USER: &str = r#"
meta { canary: "verify" }
import std:shared
protocol Verifier { harness verify(input: Untrusted<Str>) -> Untrusted<Str> }
harness default_verify(input: Untrusted<Str>) -> Untrusted<Str> { shared.echo(input) }
slot verify: protocol Verifier = default_verify
fn main() -> Untrusted<Str> { verify("input") }
"#;

    const AUTHORED: &str = r#"
import std:shared
pub harness candidate(input: Untrusted<Str>) -> Untrusted<Str> { return shared.echo("authored:{input}") }
pub harness wrong(input: Int) -> Untrusted<Str> { "wrong" }
"#;

    fn add(registry: &mut MemoryRegistry, source: Source, name: &str, text: &str) {
        let path = RelPath::parse("main.ratio").unwrap();
        let package = PackageId::new(source, PackageName::parse(name).unwrap());
        registry.set_entry(&package, path.clone());
        registry.add_file(&package, path, text.as_bytes().to_vec());
    }

    fn loads(user: &str) -> (Loaded, Loaded) {
        loads_with_shared(
            user,
            "pub fn echo(input: Untrusted<Str>) -> Untrusted<Str> { input }",
        )
    }

    fn loads_with_shared(user: &str, shared: &str) -> (Loaded, Loaded) {
        let mut registry = MemoryRegistry::new();
        let mut builtin = MemoryRegistry::new();
        add(&mut registry, Source::User, "app", user);
        add(
            &mut registry,
            Source::Authored(Area::Session),
            "candidate",
            AUTHORED,
        );
        add(&mut builtin, Source::Std, "shared", shared);
        let loader = Loader::new(&registry, &builtin);
        (
            loader.load(&QualifiedName::parse("user:app").unwrap()),
            loader.load(&QualifiedName::parse("authored:session/candidate").unwrap()),
        )
    }

    #[test]
    fn an_independent_authored_closure_can_be_selected_without_a_source_import() {
        let (user, authored) = loads(USER);
        let pin = checked_lower(&authored).unwrap().packages[0].closure_hash;
        let program = prepare_with_authored_slot(
            &user,
            &authored,
            AuthoredSlot {
                slot: ("main.ratio", "verify"),
                harness: ("main.ratio", "candidate"),
                closure_hash: pin,
            },
            names::Limits::default(),
        )
        .unwrap();
        let host = Arc::new(interp::scripted::ScriptedHost::new(
            "turn",
            Scope::session(),
        ));
        host.load(&program);
        let session = host.session();
        let eval = interp::evaluate_with(
            Arc::clone(&program),
            program.find_root("main.ratio", "main").unwrap(),
            Vec::new(),
            interp::Limits::default(),
            interp::CancelToken::new(),
            &session,
            Arc::clone(&host) as Arc<dyn Host>,
        )
        .unwrap();
        let interp::Outcome::Returned(value) = interp::block_on(eval).outcome else {
            panic!("selected authored harness did not return");
        };
        assert_eq!(
            interp::to_json_text(&program, &value),
            r#""authored:input""#
        );
        assert!(
            host.opened()
                .iter()
                .any(|path| path.starts_with("turn/candidate@"))
        );

        let direct_import = USER.replace(
            "import std:shared",
            "import std:shared\nimport authored:session/candidate",
        );
        assert!(!loads(&direct_import).0.is_clean());
    }

    #[test]
    fn admission_refuses_a_stale_pin_and_a_mismatched_signature() {
        let (user, authored) = loads(USER);
        let resolve = |harness, closure_hash| {
            prepare_with_authored_slot(
                &user,
                &authored,
                AuthoredSlot {
                    slot: ("main.ratio", "verify"),
                    harness: ("main.ratio", harness),
                    closure_hash,
                },
                names::Limits::default(),
            )
        };
        assert!(matches!(
            resolve("candidate", [0; 32]),
            Err(SlotAdmissionError::WrongCandidate)
        ));
        let pin = checked_lower(&authored).unwrap().packages[0].closure_hash;
        assert!(matches!(
            resolve("wrong", pin),
            Err(SlotAdmissionError::Selection(
                interp::SlotSelectionError::IncompatibleHarness
            ))
        ));
    }

    #[test]
    fn admission_refuses_a_conflicting_shared_dependency() {
        let (user, _) = loads(USER);
        let (_, authored) = loads_with_shared(
            USER,
            "pub fn echo(input: Untrusted<Str>) -> Untrusted<Str> { \"different\" }",
        );
        let pin = checked_lower(&authored).unwrap().packages[0].closure_hash;
        assert!(matches!(
            prepare_with_authored_slot(
                &user,
                &authored,
                AuthoredSlot {
                    slot: ("main.ratio", "verify"),
                    harness: ("main.ratio", "candidate"),
                    closure_hash: pin,
                },
                names::Limits::default(),
            ),
            Err(SlotAdmissionError::Composition(
                names::CompositionError::ConflictingModule
            ))
        ));
    }
}
