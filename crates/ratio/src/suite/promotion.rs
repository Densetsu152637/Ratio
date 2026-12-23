//! Why a candidate's evidence refuses promotion.

use std::fmt;

use super::CanaryFailure;
use crate::behavioral_diff::{Uncovered, UntrustedText};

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
    /// The candidate changes parts that the behavioral diff does not show, so the host or its
    /// owner has to decide from the source.
    Uncovered(Vec<Uncovered>),
    /// Modules that lose `dialect: lite`. No acceptance lifts this.
    LiteDialectRemoved(Vec<UntrustedText>),
}

impl fmt::Display for PromotionRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canary(failure) => fmt::Display::fmt(failure, formatter),
            Self::ProtectedRegions => formatter.write_str("a protected region is changed"),
            Self::NewCapability => formatter.write_str("a tool or effect is added"),
            Self::LiteDialectRemoved(modules) => {
                formatter.write_str("`dialect: lite` is removed from")?;
                for module in modules {
                    write!(formatter, " {}", module.text.escape_debug())?;
                }
                Ok(())
            }
            Self::Uncovered(parts) => {
                formatter.write_str(
                    "a host or owner decision is needed: \
                     the behavioral diff does not cover a change to ",
                )?;
                for (index, part) in parts.iter().enumerate() {
                    if index != 0 {
                        formatter.write_str(", ")?;
                    }
                    fmt::Display::fmt(part, formatter)?;
                }
                Ok(())
            }
        }
    }
}

impl std::error::Error for PromotionRefusal {}
