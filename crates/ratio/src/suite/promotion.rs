//! Why a candidate's evidence refuses promotion.

use std::fmt;

use super::CanaryFailure;

/// The reason [`Evidence::capability_gate`](super::Evidence::capability_gate) refuses a
/// candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PromotionRefusal {
    /// The required capability canary is missing or failed.
    Canary(CanaryFailure),
    /// The candidate changes a protected region.
    ProtectedRegions,
    /// The candidate adds a tool or an effect.
    NewCapability,
}

impl fmt::Display for PromotionRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canary(failure) => fmt::Display::fmt(failure, formatter),
            Self::ProtectedRegions => formatter.write_str("a protected region is changed"),
            Self::NewCapability => formatter.write_str("a tool or effect is added"),
        }
    }
}

impl std::error::Error for PromotionRefusal {}
