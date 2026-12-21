//! Validation and indexed data for a resumable tape prefix.

use std::collections::HashMap;

use super::{
    J, Loaded, RESUMES_TAPE_VERSIONS, RecordMode, ResumeError, TapeError, json, load, verify,
};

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
    pub(super) header: String,
}

/// Parses and verifies a prefix without starting a replay or making a host call.
pub(super) fn load_prefix(
    text: &str,
    expected_mode: RecordMode,
) -> Result<VerifiedPrefix, ResumeError> {
    let header = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| TapeError("empty".into()))?;
    let parsed_header = json::parse(header).map_err(TapeError)?;
    let version = parsed_header
        .uint("tape")
        .ok_or_else(|| TapeError("a malformed tape version".into()))?;
    if !RESUMES_TAPE_VERSIONS
        .iter()
        .any(|&v| u64::from(v) == version)
    {
        return Err(ResumeError::Unresumable(format!(
            "tape version {version} cannot be resumed"
        )));
    }
    if !matches!(parsed_header.get("headless"), Some(J::Bool(false))) {
        return Err(ResumeError::Unresumable(
            "resume requires a non-headless tape".into(),
        ));
    }
    let mode = match expected_mode {
        RecordMode::Default => "default",
        RecordMode::Full => "full",
    };
    if parsed_header.str("mode") != Some(mode) {
        return Err(ResumeError::Unresumable(format!(
            "resume requires a tape recorded in {mode} mode"
        )));
    }
    let mut loaded = load(text).map_err(TapeError)?;
    if loaded
        .reply
        .as_deref()
        .is_some_and(|reply| !reply.starts_with("seq:"))
    {
        return Err(ResumeError::Unresumable(
            "a tape with an end line is complete".into(),
        ));
    }
    if loaded.blobs.values().any(Option::is_none) {
        return Err(TapeError(
            "a resumable prefix contains a redacted blob without its body".into(),
        )
        .into());
    }

    let mut rooms = HashMap::new();
    let open_calls = verify(&loaded, &mut rooms, Verification::Prefix).map_err(TapeError)?;
    loaded.rooms = rooms;
    let last_sequence = loaded.event_sequences.last().copied().unwrap_or_default();
    Ok(VerifiedPrefix {
        loaded,
        open_calls,
        last_sequence,
        header: header.to_owned(),
    })
}

#[cfg(test)]
mod tests;
