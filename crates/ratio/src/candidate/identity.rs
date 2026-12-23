//! Candidate IDs that stay unambiguous when a session resumes from its record.

use std::fmt;

use super::{Candidate, CandidateId, Change};

/// IDs stay exact in clients that read JSON numbers as 64-bit floats.
const ID_BITS: u32 = 53;

/// Host-chosen secret bytes from which a session derives its candidate IDs.
///
/// Generate the bytes at random. Store them with the session's secrets, and keep them out of
/// traces, tapes and logs as well as away from the model: with the key, anyone can search for
/// two proposals that share an ID.
///
/// With the same key a resumed session gives the same proposal the same ID. With a new key an
/// earlier ID is unknown. Within one store an ID never names two candidates, because the store
/// refuses a collision. A resumed session has an empty store and cannot see one, so there the
/// guarantee is only overwhelmingly likely: a given earlier ID and a given new candidate
/// coincide with a probability of about 1 in 2^53.
#[derive(Clone)]
pub struct SessionKey([u8; 32]);

impl SessionKey {
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub(super) fn candidate_id(&self, content: &[u8; 32]) -> CandidateId {
        let digest = crate::checker::sha256(&[self.0, *content].concat());
        let high = digest
            .iter()
            .take(8)
            .fold(0_u64, |bits, &byte| (bits << 8) | u64::from(byte));
        CandidateId((high >> (u64::BITS - ID_BITS)).max(1))
    }
}

impl fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionKey(..)")
    }
}

/// Hash everything a reviewer decides on: the target, the change with its exact base, and
/// the rationale. Every field carries its length, so no two field lists share an encoding.
pub(super) fn content(candidate: &Candidate) -> [u8; 32] {
    let (kind, base, change) = match &candidate.change {
        Change::Overlay(overlay) => {
            let pin = overlay.pin();
            let values = pin.overlay_hash.unwrap_or_default().to_vec();
            ("overlay", pin.closure_hash, values)
        }
        Change::Tool {
            source,
            closure_hash,
        } => ("tool", *closure_hash, source.as_bytes().to_vec()),
        Change::Patch {
            source,
            base_closure_hash,
            ..
        } => ("patch", *base_closure_hash, source.as_bytes().to_vec()),
    };
    hash_fields(&[
        kind.as_bytes(),
        candidate.name.as_bytes(),
        &base,
        &change,
        candidate.rationale.hypothesis.text.as_bytes(),
        candidate.rationale.predicted_effect.text.as_bytes(),
    ])
}

fn hash_fields(fields: &[&[u8]]) -> [u8; 32] {
    let mut encoded = b"ratio-candidate/1\n".to_vec();
    for field in fields {
        encoded.extend_from_slice(&(field.len() as u64).to_le_bytes());
        encoded.extend_from_slice(field);
    }
    crate::checker::sha256(&encoded)
}
