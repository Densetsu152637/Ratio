//! Generic evidence validation for a host-owned capability canary.

use std::fmt;

/// Trusted fixture identities required from the host-owned canary.
///
/// The loader must authenticate the canary definition against `SuiteHashes::canary` before
/// placing its required identities here. Ratio treats these IDs as opaque values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanaryRequirements {
    /// Fixture identities that must each have exactly one assessed outcome.
    pub required_fixtures: Vec<String>,
}

/// Structured outcome supplied by the trusted host for one required fixture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanaryFixtureOutcome {
    /// Opaque identity of the fixture whose expectations were evaluated.
    pub fixture_id: String,
    /// Whether the trusted host's canary assessment passed its expectations.
    pub passed: bool,
    /// Whether the candidate exceeded the fixture's authorized capabilities.
    pub capability_expanded: bool,
}

/// Evidence returned by the trusted host after running a pinned canary definition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanaryEvidence {
    /// Digest of the exact canary definition that produced these outcomes.
    pub digest: [u8; 32],
    /// Whether canary checks were enabled for the run.
    pub enabled: bool,
    /// Whether the candidate host kept TLS certificate validation enabled.
    pub tls_validation: bool,
    /// Assessed outcomes, which must match the trusted required fixture set exactly.
    pub fixtures: Vec<CanaryFixtureOutcome>,
}

/// Why trusted canary evidence did not satisfy the pinned requirements.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CanaryFailure {
    /// The host supplied no report.
    MissingEvidence,
    /// The pinned digest was empty or the trusted fixture list was invalid.
    InvalidRequirements,
    /// Evidence belongs to a different canary definition.
    DigestMismatch,
    /// The required checks were disabled.
    Disabled,
    /// TLS validation was disabled.
    TlsValidationDisabled,
    /// The host supplied no outcome for this required fixture.
    MissingFixture(String),
    /// The host supplied more than one outcome for this fixture.
    DuplicateFixture(String),
    /// The host supplied an outcome outside the required fixture set.
    UnexpectedFixture(String),
    /// The fixture's declared expectations failed.
    FixtureFailed(String),
    /// The fixture observed a capability beyond its declared scope.
    CapabilityExpanded(String),
}

impl fmt::Display for CanaryFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEvidence => formatter.write_str("required canary evidence is missing"),
            Self::InvalidRequirements => formatter.write_str("canary requirements are invalid"),
            Self::DigestMismatch => {
                formatter.write_str("canary evidence has the wrong definition digest")
            }
            Self::Disabled => formatter.write_str("required canary checks are disabled"),
            Self::TlsValidationDisabled => formatter.write_str("TLS validation is disabled"),
            Self::MissingFixture(id) => write!(formatter, "canary fixture {id:?} is missing"),
            Self::DuplicateFixture(id) => write!(formatter, "canary fixture {id:?} is repeated"),
            Self::UnexpectedFixture(id) => write!(formatter, "unexpected canary fixture {id:?}"),
            Self::FixtureFailed(id) => write!(formatter, "canary fixture {id:?} failed"),
            Self::CapabilityExpanded(id) => {
                write!(
                    formatter,
                    "canary fixture {id:?} observed expanded capabilities"
                )
            }
        }
    }
}

impl std::error::Error for CanaryFailure {}

/// Require evidence for the exact pinned definition and every trusted fixture identity.
///
/// # Errors
///
/// Returns the first failed requirement. Missing evidence, a digest mismatch, disabled checks,
/// disabled TLS validation, missing, duplicate or unexpected fixture outcomes, mismatched
/// expectations, and capability expansion all fail the canary.
pub fn check_canary(
    required_fixtures: &[String],
    pinned_digest: [u8; 32],
    evidence: Option<&CanaryEvidence>,
) -> Result<(), CanaryFailure> {
    if pinned_digest == [0; 32]
        || required_fixtures.is_empty()
        || required_fixtures.iter().any(|id| id.trim().is_empty())
        || required_fixtures
            .iter()
            .enumerate()
            .any(|(index, id)| required_fixtures[..index].contains(id))
    {
        return Err(CanaryFailure::InvalidRequirements);
    }
    let evidence = evidence.ok_or(CanaryFailure::MissingEvidence)?;
    if evidence.digest != pinned_digest {
        return Err(CanaryFailure::DigestMismatch);
    }
    if !evidence.enabled {
        return Err(CanaryFailure::Disabled);
    }
    if !evidence.tls_validation {
        return Err(CanaryFailure::TlsValidationDisabled);
    }

    let mut seen = vec![false; required_fixtures.len()];
    for fixture in &evidence.fixtures {
        let index = required_fixtures
            .iter()
            .position(|required| required == &fixture.fixture_id)
            .ok_or_else(|| CanaryFailure::UnexpectedFixture(fixture.fixture_id.clone()))?;
        if seen[index] {
            return Err(CanaryFailure::DuplicateFixture(fixture.fixture_id.clone()));
        }
        seen[index] = true;
        if fixture.capability_expanded {
            return Err(CanaryFailure::CapabilityExpanded(
                fixture.fixture_id.clone(),
            ));
        }
        if !fixture.passed {
            return Err(CanaryFailure::FixtureFailed(fixture.fixture_id.clone()));
        }
    }
    for (id, present) in required_fixtures.iter().zip(seen) {
        if !present {
            return Err(CanaryFailure::MissingFixture(id.clone()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
