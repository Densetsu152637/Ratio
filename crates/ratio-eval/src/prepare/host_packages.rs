//! The packages a host declares for `meta.harness` when it prepares a turn (chapter 06,
//! `meta`): they are linked into the one prepared program, and at run time the host's answer
//! only names one of their harnesses.

use std::sync::Arc;

use ratio_ir as ir;
use ratio_names::{Lookup, QualifiedName, Source};

use super::items::PItemKind;
use super::nodes::{FuncKind, PKind};
use super::program::Prepared;
use crate::host::{DeniedBy, HostError};
use crate::value::Value;

/// The most packages a host may declare for one prepared program.
pub const MAX_DECLARED_PACKAGES: usize = 16;

/// The most bytes of source the declared packages may hold together.
pub const MAX_DECLARED_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Declared {
    closure: [u8; 32],
    /// An authored or project package: its results are untrusted.
    untrusted: bool,
}

/// Why packages could not be declared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeclareError {
    /// More than [`MAX_DECLARED_PACKAGES`] packages.
    TooManyPackages,
    /// A name that is not a package of the program.
    UnknownPackage,
}

impl Prepared {
    /// Declare the packages (source-qualified names) `meta.harness` may load, before this
    /// program is shared. Their closure hashes are those of the program.
    ///
    /// # Errors
    ///
    /// Too many packages, or one the program does not hold.
    pub fn declare_harness_packages(&mut self, names: &[&str]) -> Result<(), DeclareError> {
        if names.len() > MAX_DECLARED_PACKAGES {
            return Err(DeclareError::TooManyPackages);
        }
        let mut declared = std::collections::BTreeMap::new();
        for name in names {
            let closure = self
                .closure_hash(name)
                .ok_or(DeclareError::UnknownPackage)?;
            let untrusted = self.authored.contains(*name) || name.starts_with("project:");
            declared.insert(Arc::from(*name), Declared { closure, untrusted });
        }
        self.declared = declared;
        Ok(())
    }

    /// The expected harness type of the `meta.harness` call at (`module`, `site`).
    fn harness_type(&self, module: u32, site: u32) -> Option<u32> {
        self.nodes.iter().find_map(|n| match &n.kind {
            PKind::Effect {
                name, type_args, ..
            } if &**name == "meta.harness" && n.loc.module == module && n.site == site => {
                type_args.first().copied()
            }
            _ => None,
        })
    }

    /// Trust follows source (chapter 03) for the package holding the call: its own package,
    /// what it may import, for a `user` package also an authored one (whose results stay
    /// untrusted), or, for a `std` package, any declared one. A caller or target whose source
    /// cannot be read is refused.
    fn may_load(&self, module: u32, package: &str) -> bool {
        let source = |name: &str| match QualifiedName::parse(name).map(|n| n.lookup) {
            Ok(Lookup::In(source)) => Some(source),
            _ => None,
        };
        let Some((caller, _)) = self.modules.get(module as usize) else {
            return false;
        };
        if &**caller == package {
            return true;
        }
        match (source(caller), source(package)) {
            (Some(Source::Std), _) | (Some(Source::User), Some(Source::Authored(_))) => true,
            (Some(from), Some(to)) => from.may_import(&to),
            _ => false,
        }
    }

    /// The public harness `harness` of the declared package `package`.
    fn declared_harness(&self, package: &str, harness: &str) -> Result<u32, HostError> {
        let mut found = self.by_package.iter().filter(|((p, _, n), i)| {
            p == package
                && n == harness
                && self.signatures.get(*i).is_some_and(|s| s.public)
                && matches!(
                    self.items.get(**i as usize).map(|it| &it.kind),
                    Some(PItemKind::Func(f)) if self.funcs.get(*f as usize)
                        .is_some_and(|f| f.kind == FuncKind::Harness)
                )
        });
        let Some((_, &item)) = found.next() else {
            return Err(HostError::NotFound {
                message: format!("`{package}` has no public harness `{harness}`"),
            });
        };
        if found.next().is_some() {
            return Err(HostError::Invalid {
                message: format!("`{package}` has more than one public harness `{harness}`"),
            });
        }
        Ok(item)
    }

    /// Checks the host's answer to a `meta.harness` call, live or from a tape: a record of
    /// `package` and `harness` (and, from a tape, `closure`). The accepted answer names the
    /// closure hash, which is what the tape records.
    ///
    /// `live`: the answer is the host's own, not one read from a tape. Only then is a host's
    /// `NotFound` given the next-turn note; a taped error is returned as recorded, so the
    /// program sees the message it saw before.
    ///
    /// The outer error is a recorded load whose package is no longer declared or has another
    /// closure hash, which the evaluation may not continue past.
    pub(crate) fn harness_answer(
        &self,
        module: u32,
        site: u32,
        answer: Result<Value, HostError>,
        live: bool,
    ) -> Result<Result<Value, HostError>, String> {
        let v = match answer {
            Ok(v) => v,
            Err(HostError::NotFound { mut message }) => {
                if live && !message.contains(NEXT_TURN) {
                    message = format!("{message}; {NEXT_TURN}");
                }
                return Ok(Err(HostError::NotFound { message }));
            }
            Err(e) => return Ok(Err(e)),
        };
        // No host label may be dropped on the way to the harness value, so none is accepted.
        if !(v.labels() | v.summary()).is_empty() {
            return Ok(Err(HostError::Invalid {
                message: "a host answered `meta.harness` with a labelled value".to_owned(),
            }));
        }
        let text = |name: &str| v.field(name).and_then(|x| x.as_text().map(str::to_owned));
        let (Some(package), Some(harness)) = (text("package"), text("harness")) else {
            return Ok(Err(HostError::Invalid {
                message: "a host answered `meta.harness` without a package and a harness name"
                    .to_owned(),
            }));
        };
        let Some(declared) = self.declared.get(package.as_str()) else {
            // Only an accepted load is taped with a closure hash: it must still be declared.
            if !live && v.field("closure").is_some() {
                return Err(format!(
                    "the recorded package `{package}` is not declared in this program"
                ));
            }
            return Ok(Err(HostError::NotFound {
                message: format!(
                    "`{package}` was not declared when this turn was prepared; {NEXT_TURN}"
                ),
            }));
        };
        let closure = ratio_check::hex(&declared.closure);
        if v.field("closure").is_some() && text("closure").as_deref() != Some(closure.as_str()) {
            return Err(format!(
                "the closure hash of `{package}` differs from the one recorded"
            ));
        }
        if !self.may_load(module, &package) {
            return Ok(Err(HostError::Denied {
                by: DeniedBy::Rule,
                message: format!("trust rules: `{package}` may not be loaded here"),
            }));
        }
        let item = match self.declared_harness(&package, &harness) {
            Ok(i) => i,
            Err(e) => return Ok(Err(e)),
        };
        if !self.signature_fits(module, site, item, declared.untrusted) {
            let trust = if declared.untrusted {
                " (the results of an authored or project harness are untrusted)"
            } else {
                ""
            };
            return Ok(Err(HostError::Invalid {
                message: format!(
                    "the signature of `{harness}` in `{package}` differs from the expected \
                     harness type{trust}"
                ),
            }));
        }
        Ok(Value::record(vec![
            ("package", Value::text(&package)),
            ("harness", Value::text(&harness)),
            ("closure", Value::text(&closure)),
        ])
        .map_err(|_| HostError::Invalid {
            message: "a `meta.harness` answer could not be built".to_owned(),
        }))
    }

    /// The harness value for an answer [`Prepared::harness_answer`] accepted.
    pub(crate) fn harness_value(&self, v: &Value) -> Result<Value, HostError> {
        let text = |name: &str| v.field(name).and_then(|x| x.as_text().map(str::to_owned));
        let item = self.declared_harness(
            &text("package").unwrap_or_default(),
            &text("harness").unwrap_or_default(),
        )?;
        Ok(Value::item(item))
    }

    fn signature_fits(&self, module: u32, site: u32, item: u32, untrusted: bool) -> bool {
        let expected = self
            .harness_type(module, site)
            .and_then(|t| self.types.get(t as usize));
        let (Some(ir::Type::Harness(params, returns)), Some(sig)) =
            (expected, self.signatures.get(&item))
        else {
            return false;
        };
        sig.entry.as_deref() != Some("turn")
            && params.len() == sig.params.len()
            && params.iter().zip(&sig.params).all(|(a, b)| *a == b.1)
            && if untrusted {
                self.untrusted_fits(*returns, sig.returns, false)
            } else {
                *returns == sig.returns
            }
    }

    /// Whether the expected result type `want` is the declared result type `have` with every
    /// part that can hold text under `Untrusted`. `covered`: an outer `Untrusted` holds it.
    fn untrusted_fits(&self, want: u32, have: u32, covered: bool) -> bool {
        use ir::Type as T;
        let (Some(w), Some(mut h)) = (self.types.get(want as usize), self.types.get(have as usize))
        else {
            return false;
        };
        if let T::Untrusted(inner) = w {
            return self.untrusted_fits(*inner, have, true);
        }
        if let T::Untrusted(inner) = h {
            if !covered && !matches!(w, T::UntrustedStr) {
                return false;
            }
            let Some(inner) = self.types.get(*inner as usize) else {
                return false;
            };
            h = inner;
        }
        let fits = |a: &u32, b: &u32| self.untrusted_fits(*a, *b, covered);
        match (w, h) {
            (T::UntrustedStr, T::Str | T::UntrustedStr) => true,
            (T::Unit, T::Unit)
            | (T::Bool, T::Bool)
            | (T::Int, T::Int)
            | (T::Float, T::Float)
            | (T::Duration, T::Duration)
            | (T::Money, T::Money) => true,
            (T::Str, T::Str)
            | (T::Json, T::Json)
            | (T::Image, T::Image)
            | (T::Prompt, T::Prompt)
            | (T::Transcript, T::Transcript) => covered,
            (T::Option(a), T::Option(b)) | (T::List(a), T::List(b)) => fits(a, b),
            (T::Map(a, b), T::Map(c, d)) => fits(a, c) && fits(b, d),
            (T::Tuple(a), T::Tuple(b)) => {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| fits(a, b))
            }
            (T::Record(a), T::Record(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b).all(|(a, b)| {
                        a.name == b.name && a.optional == b.optional && fits(&a.ty, &b.ty)
                    })
            }
            (T::Enum(a, x), T::Enum(b, y)) => {
                let unit = x.is_empty() && self.enums.get(*a as usize).is_some_and(|e| e.unit_only);
                a == b && x == y && (covered || unit)
            }
            _ => false,
        }
    }
}

const NEXT_TURN: &str = "a package written during this turn is available from the next turn";
