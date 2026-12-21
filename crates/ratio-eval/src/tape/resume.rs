//! Verify a staged resume before the scheduler can activate it.

use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::prefix::{OpenCall, Verification, VerifiedPrefix, load_prefix};
use super::prefix_cursor::PrefixCursor;
use super::resume_clock::ResumeClock;
use super::{
    MAX_EVENT_LINE, MAX_TAPE_BYTES, Mode, RecordMode, Recording, ReplayOptions, ReplayState,
    Resolver, TapeError, TapeHost, TapeSink, json, load, verify,
};
use crate::host::{Host, NoHost};

/// Options for loading a resume prefix and continuing its tape.
#[derive(Clone, Copy)]
pub struct ResumeOptions {
    /// The session's nonzero tape redaction key.
    pub redaction_key: [u8; 32],
    /// The recording mode the prefix and continuation share.
    pub mode: RecordMode,
    /// Time since the original turn started, including downtime.
    pub since_start: Duration,
    /// Optional stricter size limit for the joined tape.
    pub limit: Option<usize>,
    /// Test seed for permuting replay answer resolution.
    pub permute: Option<u64>,
}

/// Why a resume prefix could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ResumeError {
    /// The tape is malformed or inconsistent.
    Tape(TapeError),
    /// The tape or options cannot be used for a resume.
    Unresumable(String),
    /// The total elapsed time has exhausted the root wall cap.
    TimeRanOut { wall: Duration, origin: Duration },
}

impl fmt::Display for ResumeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tape(error) => fmt::Display::fmt(error, formatter),
            Self::Unresumable(reason) => write!(formatter, "the tape cannot be resumed: {reason}"),
            Self::TimeRanOut { .. } => {
                formatter.write_str("the turn's time limit ran out while the daemon was down")
            }
        }
    }
}

impl std::error::Error for ResumeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Tape(error) => Some(error),
            _ => None,
        }
    }
}

impl From<TapeError> for ResumeError {
    fn from(error: TapeError) -> Self {
        Self::Tape(error)
    }
}

pub(super) struct PendingResume {
    pub(super) prefix_text: String,
    pub(super) open_calls: Vec<OpenCall>,
    pub(super) cursor: Mutex<PrefixCursor>,
    pub(super) live: AtomicBool,
    pub(super) clock: ResumeClock,
    pub(super) options: ResumeOptions,
    pub(super) sink: Arc<dyn TapeSink>,
    pub(super) resolver: Arc<dyn Resolver>,
    pub(super) inner: Arc<dyn Host>,
}

impl TapeHost {
    /// Verifies a resume prefix and prepares its continuation without invoking the host,
    /// resolver or tape sink. The scheduler must consume the prefix before switching live.
    ///
    /// # Errors
    ///
    /// Returns a resume error for unsuitable options, an inconsistent tape or an expired wall cap.
    pub fn resume(
        inner: Arc<dyn Host>,
        prefix: &str,
        opts: ResumeOptions,
        sink: Arc<dyn TapeSink>,
        resolver: Arc<dyn Resolver>,
    ) -> Result<Self, ResumeError> {
        if prefix.len() <= MAX_TAPE_BYTES
            && prefix
                .lines()
                .rev()
                .find(|line| !line.trim().is_empty())
                .filter(|line| line.len() <= MAX_EVENT_LINE)
                .and_then(|line| json::parse(line).ok())
                .is_some_and(|line| line.str("end").is_some())
        {
            return Self::replay_complete_resume(inner, prefix, opts);
        }
        if opts.redaction_key == [0; 32] {
            return Err(ResumeError::Unresumable(
                "the redaction key is all zero".into(),
            ));
        }
        let max_bytes = opts.limit.unwrap_or(MAX_TAPE_BYTES).min(MAX_TAPE_BYTES);
        if prefix.len() > max_bytes {
            return Err(ResumeError::Unresumable(format!(
                "the prefix exceeds the joined tape limit of {max_bytes} bytes"
            )));
        }
        let VerifiedPrefix {
            loaded,
            open_calls,
            last_sequence,
            header,
        } = load_prefix(prefix, opts.mode)?;
        let mut clock = ResumeClock::from_prefix(&loaded.events, opts.since_start);
        clock.note_entry_progress(&loaded);
        let cursor = PrefixCursor::new(prefix, &loaded);
        let origin = clock.elapsed_before();
        if let Some(wall) = loaded.root_caps.wall.map(Duration::from_micros)
            && origin >= wall
        {
            return Err(ResumeError::TimeRanOut { wall, origin });
        }

        // Verification bounds the last sequence by the number of accepted lines.
        let recording = Recording {
            durable_issues: true,
            seq: last_sequence + 1,
            bytes: prefix.len(),
            prefix_lines: prefix
                .lines()
                .count()
                .saturating_sub(1 + loaded.blobs.len()),
            full: opts.mode == RecordMode::Full,
            max_bytes,
            header: Some(header),
            blobs: loaded.blobs.clone().into_iter().collect(),
            ..Recording::default()
        };
        let replay = ReplayOptions {
            redaction_key: Some(opts.redaction_key),
            lenient: false,
            permute: opts.permute,
        };
        Ok(Self {
            // Calls made before the evaluator checks divergence cannot reach the supplied host.
            inner: Arc::new(NoHost),
            complete_resume: false,
            mode: Mode::Replay(Box::new(loaded), replay),
            rec: Mutex::new(recording),
            rep: Mutex::new(ReplayState {
                diverged: None,
                rng: opts.permute.unwrap_or(0) | 1,
                ..ReplayState::default()
            }),
            resume: Some(PendingResume {
                prefix_text: prefix.to_owned(),
                cursor: Mutex::new(cursor),
                live: AtomicBool::new(false),
                open_calls,
                clock,
                options: opts,
                sink,
                resolver,
                inner,
            }),
            program: Mutex::new(None),
        })
    }

    fn replay_complete_resume(
        inner: Arc<dyn Host>,
        text: &str,
        opts: ResumeOptions,
    ) -> Result<Self, ResumeError> {
        let mut loaded = load(text).map_err(TapeError)?;
        let mut rooms = HashMap::new();
        verify(&loaded, &mut rooms, Verification::Complete).map_err(TapeError)?;
        if loaded.reply.is_none() {
            return Err(TapeError("a complete tape has no reply digest".into()).into());
        }
        loaded.rooms = rooms;
        let replay = ReplayOptions {
            redaction_key: (opts.redaction_key != [0; 32]).then_some(opts.redaction_key),
            lenient: false,
            permute: opts.permute,
        };
        Ok(Self::replay_loaded(inner, loaded, replay, None, true))
    }

    /// Returns the keys left open at the cut, sorted, for a staged resume.
    #[must_use]
    pub fn open_calls(&self) -> Vec<String> {
        self.resume.as_ref().map_or_else(Vec::new, |resume| {
            resume
                .open_calls
                .iter()
                .map(|call| call.key.clone())
                .collect()
        })
    }

    /// Reports whether a resumed turn has passed the replay barrier.
    #[must_use]
    pub fn live(&self) -> bool {
        self.resume
            .as_ref()
            .is_some_and(|resume| resume.live.load(Ordering::Acquire))
    }
}
