//! Streaming support for version 10 recordings.

use std::sync::Arc;

use super::{J, Recording, Tape, TapeError, TapeHost, lock};
use crate::host::EffectKey;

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

#[derive(Default)]
pub(super) enum SinkState {
    #[default]
    InMemory,
    Streaming(Arc<dyn TapeSink>),
    // Do not fall back to in-memory-only launch rules after a streaming failure.
    Lost,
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
        !options.headless && lock(&self.rec).stream_intact()
    }

    pub(super) fn evaluation_issue_recorded(&self, key: &EffectKey) -> bool {
        let recording = lock(&self.rec);
        // A failed append normally leaves an in-memory recorder. Dispatching here would
        // let an older durable prefix mistake an already started evaluation for an unissued one.
        matches!(recording.sink, SinkState::InMemory)
            || (recording.stream_intact()
                && matches!(
                    recording.events.last(),
                    Some(super::Event::Issue { key: issued, builtin })
                        if builtin == "meta.evaluate" && issued == &key.to_string()
                ))
    }
}

impl Recording {
    pub(super) fn stream_intact(&self) -> bool {
        matches!(self.sink, SinkState::Streaming(_)) && self.header.is_some() && !self.truncated
    }

    /// Called with the recording lock held so appends follow in-memory recording order.
    pub(super) fn publish(&mut self, line: &str) {
        if let SinkState::Streaming(sink) = &self.sink
            && (self.truncated || self.header.is_none() || sink.append(line).is_err())
        {
            self.sink = SinkState::Lost;
        }
    }

    pub(super) fn store_blob(&mut self, name: &str, data: Option<String>) {
        if !self.blobs.contains_key(name) && matches!(self.sink, SinkState::Streaming(_)) {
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::frame::{FrameCtx, FrameKind, FrameOrigin, Ledgers, Scope, Settings};
    use crate::host::NoHost;
    use crate::tape::{Event, RecordOptions};

    #[derive(Default)]
    struct RejectHeader(AtomicUsize);

    impl TapeSink for RejectHeader {
        fn append(&self, _: &str) -> Result<(), TapeError> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Err(TapeError("header could not be stored".into()))
        }
    }

    #[test]
    fn failed_header_blocks_private_launch_and_preserves_in_memory_recording() {
        let scope = Scope::session();
        let (ledgers, node) = Ledgers::new(scope.budget, scope.width.max(1));
        let root = FrameCtx {
            origin: FrameOrigin::Session,
            path: Arc::from("turn"),
            parent: None,
            kind: FrameKind::Entry,
            harness: Arc::from("turn"),
            scope: Arc::new(scope),
            ledgers,
            node,
            settings: Arc::new(Settings::default()),
            main_system: None,
        };
        let sink = Arc::new(RejectHeader::default());
        let opts = RecordOptions::new([1; 32]).unwrap();
        let tape = TapeHost::record_to(Arc::new(NoHost), opts, sink.clone());

        tape.turn_start([0; 32], &root);
        tape.record(Event::Issue {
            key: "turn/e1#0".into(),
            builtin: "context.pending".into(),
        });

        assert!(!tape.private_launch_available());
        assert!(!tape.resumable());
        assert_eq!(sink.0.load(Ordering::Relaxed), 1);
        assert!(tape.tape().contains(r#""ev":"issue""#));
    }
}
