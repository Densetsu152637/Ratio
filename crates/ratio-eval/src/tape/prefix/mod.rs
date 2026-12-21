//! Validation and indexed data for a resumable tape prefix.

use std::collections::HashMap;

use super::{J, Loaded, RESUMES_TAPE_VERSIONS, RecordMode, json, load, verify};

/// Selects whether the end-of-tape completeness checks apply.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Verification {
    Complete,
    Prefix,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct OpenCall {
    pub(super) key: String,
    pub(super) admitted_since_wait: usize,
    pub(super) issue_sequence: Option<u64>,
    pub(super) reparented: bool,
}

/// Indexed prefix and the calls still open at its cut.
pub(super) struct VerifiedPrefix {
    pub(super) loaded: Loaded,
    pub(super) open_calls: Vec<OpenCall>,
    pub(super) last_sequence: u64,
}

/// Parses and verifies a prefix without starting a replay or making a host call.
pub(super) fn load_prefix(text: &str, expected_mode: RecordMode) -> Result<VerifiedPrefix, String> {
    let mut loaded = load(text)?;
    if !RESUMES_TAPE_VERSIONS.contains(&loaded.version) {
        return Err(format!("tape version {} cannot be resumed", loaded.version));
    }

    let header = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or("empty")?;
    let header = json::parse(header)?;
    if !matches!(header.get("headless"), Some(J::Bool(false))) {
        return Err("resume requires a non-headless tape".to_owned());
    }
    let mode = match expected_mode {
        RecordMode::Default => "default",
        RecordMode::Full => "full",
    };
    if header.str("mode") != Some(mode) {
        return Err(format!("resume requires a tape recorded in {mode} mode"));
    }
    if loaded
        .reply
        .as_deref()
        .is_some_and(|reply| !reply.starts_with("seq:"))
    {
        return Err("a tape with an end line is complete".to_owned());
    }
    if loaded.blobs.values().any(Option::is_none) {
        return Err("a resumable prefix contains a redacted blob without its body".to_owned());
    }

    let mut rooms = HashMap::new();
    let open_calls = verify(&loaded, &mut rooms, Verification::Prefix)?;
    loaded.rooms = rooms;
    let last_sequence = loaded.event_sequences.last().copied().unwrap_or_default();
    Ok(VerifiedPrefix {
        loaded,
        open_calls,
        last_sequence,
    })
}

#[cfg(test)]
mod tests;
