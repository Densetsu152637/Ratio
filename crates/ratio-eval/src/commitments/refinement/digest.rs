//! Canonical request digests for trusted-host refinement snapshots.

use super::{Atom, Evidence, Origin, Shape, Snapshot, Trust};

#[cfg(test)]
mod tests;

// Version 1 covers both this encoding and the schema and citation rules that
// consume the snapshot. Bump the version when any of those rules change.
const REQUEST_FORMAT: &[u8] = b"ratio:commitment-refinement-request\0\x01";

impl Snapshot {
    /// Hash the locked fields and full visible evidence view with SHA-256.
    ///
    /// The digest is independent of map insertion order. It includes evidence
    /// IDs excluded from citations, plus the provenance and trust of each ID.
    #[must_use]
    pub fn request_digest(&self) -> [u8; 32] {
        let mut bytes = REQUEST_FORMAT.to_vec();
        write_count(&mut bytes, self.fields().len());
        for (name, field) in self.fields() {
            write_text(&mut bytes, name);
            write_text(&mut bytes, field.target());
            write_text(&mut bytes, field.key());
            bytes.extend_from_slice(&field.epoch().to_be_bytes());
            write_shape(&mut bytes, field.shape());
            write_atom(&mut bytes, field.value());
        }

        write_count(&mut bytes, self.visible().len());
        for (id, evidence) in self.visible() {
            write_text(&mut bytes, id);
            write_evidence(&mut bytes, evidence);
        }
        ratio_check::sha256(&bytes)
    }
}

// Counts, byte lengths, and numeric values occupy eight bytes, big-endian.
fn write_count(bytes: &mut Vec<u8>, count: usize) {
    bytes.extend_from_slice(&(count as u64).to_be_bytes());
}

fn write_text(bytes: &mut Vec<u8>, text: &str) {
    write_count(bytes, text.len());
    bytes.extend_from_slice(text.as_bytes());
}

fn write_shape(bytes: &mut Vec<u8>, shape: &Shape) {
    match shape {
        Shape::Integer => bytes.push(0),
        Shape::Choice(choices) => {
            bytes.push(1);
            write_count(bytes, choices.len());
            for choice in choices {
                write_text(bytes, choice);
            }
        }
        Shape::Identifier => bytes.push(2),
        Shape::Path => bytes.push(3),
    }
}

fn write_atom(bytes: &mut Vec<u8>, atom: &Atom) {
    match atom {
        Atom::Integer(value) => {
            bytes.push(0);
            bytes.extend_from_slice(&value.to_be_bytes());
        }
        Atom::Text(value) => {
            bytes.push(1);
            write_text(bytes, value);
        }
    }
}

fn write_evidence(bytes: &mut Vec<u8>, evidence: &Evidence) {
    match &evidence.origin {
        Origin::Commitment { key, epoch } => {
            bytes.push(0);
            write_text(bytes, key);
            bytes.extend_from_slice(&epoch.to_be_bytes());
        }
        Origin::Tool { revision } => {
            bytes.push(1);
            bytes.extend_from_slice(&revision.to_be_bytes());
        }
    }
    bytes.push(match evidence.trust {
        Trust::Trusted => 0,
        Trust::RootAccepted => 1,
        Trust::Untrusted => 2,
    });
}
