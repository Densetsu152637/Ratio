//! Host evidence for interrupted delegation calls.
//!
//! This matcher is independent of the replay scheduler and never invokes the host.

use crate::Value;
use crate::host::{Digest, EffectKey, HostError};

/// The delegation operations supported by this reconciliation contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DelegationOperation {
    Spawn,
    Join,
}

impl DelegationOperation {
    /// Recognizes only the two operations covered by this contract.
    #[must_use]
    pub fn from_builtin(name: &str) -> Option<Self> {
        match name {
            "agents.spawn" => Some(Self::Spawn),
            "agents.join" => Some(Self::Join),
            _ => None,
        }
    }
}

/// Identity of one issued attempt, rebuilt from the host turn and verified replay prefix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attempt<'a> {
    /// Host-owned session and turn identifiers.
    pub session: &'a str,
    pub turn: &'a str,
    pub operation: DelegationOperation,
    /// Full key, including the package hash, rather than its tape display string.
    pub key: &'a EffectKey,
    /// Sequence number of this attempt's write-ahead tape event.
    pub issued_at: u64,
    /// The request digest rebuilt by Ratio using the turn's tape digest rules.
    pub request_digest: Digest,
}

/// A trusted host journal record for an issued attempt.
pub struct Record<'a> {
    pub attempt: Attempt<'a>,
    /// The committed answer after current access and task identity checks. Keep the original
    /// result and labels intact. Use `None` for an open or otherwise unresolved record.
    pub answer: Option<Result<Value, HostError>>,
}

/// Finds the single committed answer that the host can still disclose for an interrupted attempt.
///
/// The caller supplies a consistent journal view covering every record for the attempt, including
/// incomplete and conflicting records. Evidence comes from the host's journal. Tape data and
/// program output cannot attest to an answer. The caller returns an unresolved interruption when
/// the view is unavailable or this function returns `None`. Deliver a recovered answer only when
/// the replay barrier has passed and the scheduler has kept the call alive.
#[must_use]
pub fn reconcile<'a>(
    attempt: &Attempt<'_>,
    records: &'a [Record<'_>],
) -> Option<&'a Result<Value, HostError>> {
    if attempt.session.is_empty() || attempt.turn.is_empty() {
        return None;
    }

    let mut matching = records.iter().filter(|record| {
        let candidate = &record.attempt;
        candidate.session == attempt.session
            && candidate.turn == attempt.turn
            && candidate.key == attempt.key
            && candidate.issued_at == attempt.issued_at
    });
    let record = matching.next()?;
    if matching.next().is_some() || &record.attempt != attempt {
        return None;
    }
    record.answer.as_ref()
}

#[cfg(test)]
mod tests;
