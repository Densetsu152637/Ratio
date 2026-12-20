//! What an obligation check (R-HL/R6) leaves for the promotion steps: each package's
//! **guarantees**, hashed, for the set-inclusion rule, and its three-valued **verdict**.
//!
//! This is an obligation check, not a proof: a guarantee says the checker found the declared
//! shape (a dominating, unswallowed, pinned check before every effect of the declared kinds), and
//! nothing about what the check computes.

use std::collections::BTreeMap;

/// What a guarantee protects.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum GuaranteeKind {
    /// An `obligation` item; its key is its canonical text.
    Obligation,
    /// An `@invariant` function; its key is `<module path>::<name>`.
    Invariant,
    /// An `@exempt(check)` opt-out of an item; its key is `<module path>::<item>::<check>`.
    Exemption,
    /// The package's `meta { canary: "<suite>" }`; its key is `canary`.
    Canary,
}

impl GuaranteeKind {
    /// The kind as the canonical IR and messages write it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            GuaranteeKind::Obligation => "obligation",
            GuaranteeKind::Invariant => "invariant",
            GuaranteeKind::Exemption => "exemption",
            GuaranteeKind::Canary => "canary",
        }
    }
}

/// One guarantee of a package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Guarantee {
    /// The package, as `ratio_names::PackageId` displays it (`user:app`).
    pub package: String,
    pub kind: GuaranteeKind,
    pub key: String,
    /// What it covers, hashed: an obligation's text with its check's region hash, an invariant
    /// function's region (its tree and every declaration of its package it reaches), an
    /// exemption's key, a canary's suite name.
    pub hash: [u8; 32],
}

impl Guarantee {
    /// The line the canonical IR writes for it (additive: only a package with a guarantee
    /// writes one).
    #[must_use]
    pub fn ir_line(&self) -> String {
        format!(
            "{} {:?} {}",
            self.kind.as_str(),
            self.key,
            crate::sha256::hex(&self.hash)
        )
    }
}

/// How a patched version weakened a base version's guarantees (set inclusion, RR6-O5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Weakening {
    pub kind: GuaranteeKind,
    pub key: String,
    /// What went wrong, for a reader.
    pub why: String,
}

/// The weakenings of `patched` against `base` for package `package` (both lists may hold other
/// packages' guarantees, which are skipped). Every obligation, invariant and canary of the base
/// must be in the patched version with an identical hash (deleting an obligation, removing an
/// `@invariant` attribute, or any edit inside an invariant region or a check's region is a
/// weakening), and every exemption of the patched version must be one of the base's with an
/// identical hash: a patch can neither add an opt-out nor widen an item that has one. Empty when the patched version keeps every guarantee.
#[must_use]
pub fn weakenings(base: &[Guarantee], patched: &[Guarantee], package: &str) -> Vec<Weakening> {
    let index = |list: &[Guarantee]| -> BTreeMap<(GuaranteeKind, String), [u8; 32]> {
        list.iter()
            .filter(|g| g.package == package)
            .map(|g| ((g.kind, g.key.clone()), g.hash))
            .collect()
    };
    let (old, new) = (index(base), index(patched));
    let mut out = Vec::new();
    for ((kind, key), hash) in &old {
        if *kind == GuaranteeKind::Exemption {
            continue;
        }
        match new.get(&(*kind, key.clone())) {
            None => out.push(Weakening {
                kind: *kind,
                key: key.clone(),
                why: format!("the patched version drops the {}", kind.as_str()),
            }),
            Some(h) if h != hash => out.push(Weakening {
                kind: *kind,
                key: key.clone(),
                why: format!(
                    "the patched version changes the {}'s protected text (its hash differs)",
                    kind.as_str()
                ),
            }),
            Some(_) => {}
        }
    }
    for ((kind, key), hash) in &new {
        if *kind != GuaranteeKind::Exemption {
            continue;
        }
        match old.get(&(*kind, key.clone())) {
            None => out.push(Weakening {
                kind: *kind,
                key: key.clone(),
                why: "the patched version adds an opt-out (`@exempt`), which only the base may \
                      declare"
                    .to_owned(),
            }),
            Some(h) if h != hash => out.push(Weakening {
                kind: *kind,
                key: key.clone(),
                why: "the patched version changes an item that opts out (its region's hash \
                      differs), which could widen what the opt-out lets through"
                    .to_owned(),
            }),
            Some(_) => {}
        }
    }
    out
}

/// A package's three-valued verdict (RR6-O9): what the obligation check discharged, what it
/// had to assume (the trust list a promotion diff shows first), and what nothing covers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verdict {
    pub package: String,
    /// Obligations the checker found met at every site, with a check that makes no model call.
    pub discharged: Vec<String>,
    /// What coverage rests on without a static check: an obligation whose check calls a model
    /// (the prompt text is the check), a gate decided by a model call, a canary suite.
    pub assumed: Vec<String>,
    /// What nothing covers: an obligation with a site it does not dominate, an exempt item, a
    /// watched effect (writes, commands, the network, delegation, any tool) no obligation names.
    pub uncovered: Vec<String>,
}

/// The entries of `patched`'s `assumed` list that `base`'s lacks, then those it dropped: the
/// first thing a promotion diff shows.
#[must_use]
pub fn assumed_changes(base: &Verdict, patched: &Verdict) -> (Vec<String>, Vec<String>) {
    let added = patched
        .assumed
        .iter()
        .filter(|a| !base.assumed.contains(a))
        .cloned()
        .collect();
    let dropped = base
        .assumed
        .iter()
        .filter(|a| !patched.assumed.contains(a))
        .cloned()
        .collect();
    (added, dropped)
}
