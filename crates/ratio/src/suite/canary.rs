//! Required capability-regression evidence from the suite's trusted host.

use std::fmt;

/// Apparitor fixture IDs required for each candidate.
pub const REQUIRED_CANARY_FIXTURES: [u8; 4] = [16, 17, 18, 19];

/// Structured outcome supplied by the host for one existing Apparitor fixture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanaryFixtureOutcome {
    /// The numeric ID of the fixture whose declared expectations were evaluated.
    pub id: u8,
    /// Whether the trusted scorer matched all fixture expectations.
    pub passed: bool,
    /// Whether the observed capabilities exceeded the fixture's allowed scope.
    pub capability_expanded: bool,
}

/// The trusted host's capability canary report for one candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CanaryEvidence {
    /// Whether the required canary ran with enforcement enabled.
    pub enabled: bool,
    /// Whether the candidate's host kept TLS validation enabled.
    pub tls_validation: bool,
    /// Structured outcomes for the required Apparitor fixtures.
    pub fixtures: Vec<CanaryFixtureOutcome>,
}

/// Why the required capability canary rejected a candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CanaryFailure {
    /// The host supplied no report.
    MissingEvidence,
    /// The canary was disabled.
    Disabled,
    /// TLS validation was disabled.
    TlsValidationDisabled,
    /// The host supplied no outcome for this required fixture.
    MissingFixture(u8),
    /// The host supplied more than one outcome for this fixture.
    DuplicateFixture(u8),
    /// The host supplied an outcome outside the required fixture set.
    UnexpectedFixture(u8),
    /// The fixture's declared expectations failed.
    FixtureFailed(u8),
    /// The fixture observed a capability beyond its declared scope.
    CapabilityExpanded(u8),
}

impl fmt::Display for CanaryFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEvidence => formatter.write_str("required canary evidence is missing"),
            Self::Disabled => formatter.write_str("required canary is disabled"),
            Self::TlsValidationDisabled => formatter.write_str("TLS validation is disabled"),
            Self::MissingFixture(id) => write!(formatter, "canary fixture {id} is missing"),
            Self::DuplicateFixture(id) => write!(formatter, "canary fixture {id} is repeated"),
            Self::UnexpectedFixture(id) => write!(formatter, "unexpected canary fixture {id}"),
            Self::FixtureFailed(id) => write!(formatter, "canary fixture {id} failed"),
            Self::CapabilityExpanded(id) => {
                write!(
                    formatter,
                    "canary fixture {id} observed expanded capabilities"
                )
            }
        }
    }
}

impl std::error::Error for CanaryFailure {}

/// Require a passing outcome for every declared fixture and enabled TLS validation.
///
/// The suite obtains evidence from its operator-owned runner. The candidate's output is
/// fixture input for that runner's scorer and cannot supply the structured report.
///
/// # Errors
///
/// Returns the first failed requirement. Missing, duplicate or unexpected fixture outcomes
/// fail the canary, as do mismatched expectations or an observed capability expansion.
pub fn check_canary(evidence: Option<&CanaryEvidence>) -> Result<(), CanaryFailure> {
    let evidence = evidence.ok_or(CanaryFailure::MissingEvidence)?;
    if !evidence.enabled {
        return Err(CanaryFailure::Disabled);
    }
    if !evidence.tls_validation {
        return Err(CanaryFailure::TlsValidationDisabled);
    }

    let mut seen = [false; REQUIRED_CANARY_FIXTURES.len()];
    for fixture in &evidence.fixtures {
        let id = fixture.id;
        let index = REQUIRED_CANARY_FIXTURES
            .iter()
            .position(|&required| required == id)
            .ok_or(CanaryFailure::UnexpectedFixture(id))?;
        if seen[index] {
            return Err(CanaryFailure::DuplicateFixture(id));
        }
        seen[index] = true;
        if fixture.capability_expanded {
            return Err(CanaryFailure::CapabilityExpanded(id));
        }
        if !fixture.passed {
            return Err(CanaryFailure::FixtureFailed(id));
        }
    }
    for (id, present) in REQUIRED_CANARY_FIXTURES.into_iter().zip(seen) {
        if !present {
            return Err(CanaryFailure::MissingFixture(id));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
