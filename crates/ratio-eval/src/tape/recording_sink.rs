//! Streaming support for version 10 recordings.

use crate::host::EffectKey;

use super::{Event, J, Recording, Tape, TapeError, TapeHost, lock};

/// Durable destination for a recording's lines.
pub trait TapeSink: Send + Sync {
    /// Appends one complete line without a newline and returns once the line can survive
    /// a restart of the calling process.
    ///
    /// The recorder serializes appends. An implementation must not call back into the
    /// same recorder while accepting a line.
    ///
    /// # Errors
    ///
    /// If the line cannot be stored, return an error. The tape host stops appending
    /// and continues recording in memory.
    fn append(&self, line: &str) -> Result<(), TapeError>;
}

impl TapeHost {
    /// Whether this turn's sink has accepted every line so far, starting with the
    /// header, and the recording is neither headless nor truncated.
    #[must_use]
    pub fn resumable(&self) -> bool {
        if self.replaying() {
            return false;
        }
        let options = self.options();
        let recording = lock(&self.rec);
        !options.headless
            && recording.header.is_some()
            && !recording.truncated
            && recording.sink.is_some()
    }

    pub(super) fn evaluation_issue_recorded(&self, key: &EffectKey) -> bool {
        let recording = lock(&self.rec);
        // A failed append normally leaves an in-memory recorder. Dispatching here would
        // let an older durable prefix mistake an already started evaluation for an unissued one.
        !recording.durable_issues
            || (recording.sink.is_some()
                && !recording.truncated
                && matches!(
                    recording.events.last(),
                    Some(Event::Issue { key: issued, builtin })
                        if builtin == "meta.evaluate" && issued == &key.to_string()
                ))
    }
}

impl Recording {
    /// Called with the recording lock held so appends follow in-memory recording order.
    pub(super) fn publish(&mut self, line: &str) {
        if self.truncated
            || self.header.is_none()
            || self
                .sink
                .as_ref()
                .is_some_and(|sink| sink.append(line).is_err())
        {
            self.sink = None;
        }
    }

    pub(super) fn store_blob(&mut self, name: &str, data: Option<String>) {
        if !self.blobs.contains_key(name) && self.sink.is_some() {
            self.publish(&blob_line(name, data.as_deref()));
        }
        self.blobs.insert(name.to_owned(), data);
    }
}

/// Encodes a blob identically for streamed and whole tapes.
pub(super) fn blob_line(name: &str, data: Option<&str>) -> String {
    let body = match data {
        Some(data) => ("data".to_owned(), J::Str(data.to_owned())),
        None => ("redacted".to_owned(), J::Bool(true)),
    };
    J::Obj(vec![("blob".to_owned(), J::Str(name.to_owned())), body]).text()
}
