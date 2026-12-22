//! In-memory append sink for the test runner's simulated restarts.

use std::sync::{Arc, Mutex, Weak};

use super::{TestingHost, checkpoint::Checkpoint, lock};
use crate::tape::{MAX_TAPE_BYTES, TapeError, TapeSink, json};

const DENSE_CUT_LINES: usize = 8;

/// A fixture checkpoint taken when the sink accepted the corresponding tape prefix.
pub(super) struct Cut {
    text: Arc<String>,
    end: usize,
    pub(super) checkpoint: Checkpoint,
}

impl Cut {
    /// The cut's accepted lines, including the newline after the last line.
    pub(super) fn prefix(&self) -> &str {
        &self.text[..self.end]
    }
}

/// A byte-ordered tape and its sampled fixture checkpoints. The weak host pointer
/// allows snapshots without giving the sink ownership of the test run.
pub(super) struct Journal {
    host: Weak<TestingHost>,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    text: Arc<String>,
    cuts: Vec<(usize, Checkpoint)>,
    appended: usize,
    ended: bool,
    pending_cache_done: bool,
    failure: Option<TapeError>,
}

impl Journal {
    /// Start at the header, or extend an inherited prefix without resampling it.
    pub(super) fn new(host: &Arc<TestingHost>, prefix: &str) -> Self {
        let mut state = State::default();
        if prefix.len() > MAX_TAPE_BYTES {
            state.failure = Some(TapeError(
                "the test journal prefix exceeds the tape limit".into(),
            ));
        } else {
            state.text = Arc::new(prefix.to_owned());
        }
        Self {
            host: Arc::downgrade(host),
            state: Mutex::new(state),
        }
    }

    /// Check for failure after evaluation, including when tape truncation stopped
    /// the recorder from delivering a terminal line to the sink.
    pub(super) fn check(&self) -> Result<(), TapeError> {
        let state = lock(&self.state);
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        if !state.ended {
            return Err(TapeError("the test journal has no terminal line".into()));
        }
        Ok(())
    }

    /// Take the checkpoints after evaluation. Every cut shares the same tape
    /// allocation and ends at the byte immediately after its recorded line.
    pub(super) fn cuts(&self) -> Vec<Cut> {
        let mut state = lock(&self.state);
        let text = Arc::clone(&state.text);
        std::mem::take(&mut state.cuts)
            .into_iter()
            .map(|(end, checkpoint)| Cut {
                text: Arc::clone(&text),
                end,
                checkpoint,
            })
            .collect()
    }

    /// Return the accepted lines in append order, including any inherited prefix.
    pub(super) fn text(&self) -> String {
        lock(&self.state).text.as_ref().clone()
    }
}

impl TapeSink for Journal {
    fn append(&self, line: &str) -> Result<(), TapeError> {
        let mut state = lock(&self.state);
        if let Some(error) = &state.failure {
            return Err(error.clone());
        }
        let result = state.append(line, &self.host);
        if let Err(error) = &result {
            state.failure = Some(error.clone());
        }
        result
    }
}

impl State {
    fn append(&mut self, line: &str, host: &Weak<TestingHost>) -> Result<(), TapeError> {
        if self.ended {
            return Err(TapeError(
                "the test journal received a line after its end".into(),
            ));
        }
        if !line.starts_with('{') || line.contains(['\r', '\n']) {
            return Err(TapeError(
                "the test journal received a malformed line".into(),
            ));
        }

        let needs_separator = !self.text.is_empty() && !self.text.ends_with('\n');
        let end = self
            .text
            .len()
            .saturating_add(line.len())
            .saturating_add(1 + usize::from(needs_separator));
        if end > MAX_TAPE_BYTES {
            return Err(TapeError("the test journal exceeds the tape limit".into()));
        }

        // The tape writer emits compact JSON and puts the marker first.
        if line.starts_with(r#"{"truncated":"#) {
            return Err(TapeError("the test journal was truncated".into()));
        }
        let ended = line.starts_with(r#"{"end":"#);
        let ordinal = self.appended + 1;
        let switching_live = ordinal == 1 && !self.text.is_empty();
        if switching_live && !is_resume_marker(line) {
            return Err(TapeError(
                "the test journal continuation did not begin with a resume marker".into(),
            ));
        }

        let capture = !ended && sampled(ordinal);
        if capture || self.pending_cache_done {
            let host = host
                .upgrade()
                .ok_or_else(|| TapeError("the test journal lost its fixture host".into()))?;
            let event = if line.starts_with(r#"{"seq":"#) {
                Some(json::parse(line).map_err(TapeError)?)
            } else {
                None
            };
            let kind = event.as_ref().and_then(|event| event.str("ev"));
            if self.pending_cache_done {
                // Clock and cache lookup events are preceded by their own wall read in
                // a live test evaluation. The test runner does not attach a session store,
                // so cache hits cannot write an intervening stored-value line.
                let next_reads_wall = matches!(
                    kind,
                    Some("clock" | "cache_miss" | "cache_hit" | "cache_wait" | "cache_cycle")
                );
                self.cuts
                    .last_mut()
                    .and_then(|(_, cut)| {
                        cut.finish_cache_done(host.fixture_wall_reads(), next_reads_wall)
                    })
                    .ok_or_else(|| {
                        TapeError("the test journal lost its cache wall samples".into())
                    })?;
            }
            // The recorder holds its lock here. The transition is atomic and the
            // checkpoint only reads fixture state, so neither can reenter it.
            if switching_live {
                host.end_prefix_replay();
            }
            if capture {
                self.cuts.push((end, host.checkpoint()));
            }
            self.pending_cache_done = capture
                && kind == Some("cache_done")
                && event.as_ref().and_then(|event| event.str("outcome")) == Some("ok");
        }

        let text = Arc::make_mut(&mut self.text);
        if needs_separator {
            text.push('\n');
        }
        text.push_str(line);
        text.push('\n');
        self.appended = ordinal;
        self.ended = ended;
        Ok(())
    }
}

fn sampled(ordinal: usize) -> bool {
    ordinal <= DENSE_CUT_LINES || ordinal.is_power_of_two()
}

fn is_resume_marker(line: &str) -> bool {
    json::parse(line).is_ok_and(|value| {
        value.str("ev") == Some("resume")
            && value.uint("seq").is_some_and(|seq| seq > 0)
            && value.uint("us").is_some()
    })
}

#[cfg(test)]
mod tests {
    use ratio_names::{
        Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    };

    use super::*;
    use crate::frame::Scope;
    use crate::testing::TestFiles;

    #[test]
    fn resume_marker_ends_prefix_prompt_playback_before_the_suffix() {
        let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
        let mut registry = MemoryRegistry::new();
        let entry = RelPath::parse("main.ratio").unwrap();
        registry.set_entry(&package, entry.clone());
        registry.add_file(&package, entry, b"fn main() -> Int { 42 }".to_vec());
        let builtin = MemoryRegistry::new();
        let loaded =
            Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
        let checked = ratio_check::check(&loaded);
        let prepared = crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap();
        let mut host = TestingHost::new(
            &prepared,
            "turn",
            Scope::session(),
            [0; 32],
            TestFiles::None,
            false,
        );
        let checkpoint = host.checkpoint();
        host.restore_checkpoint(&checkpoint);
        let host = Arc::new(host);

        let prefix = "{\"tape\":10}\n";
        let journal = Journal::new(&host, prefix);
        assert!(host.prefix_prompts().is_some());
        let resume = r#"{"seq":1,"ev":"resume","us":10}"#;
        journal.append(resume).unwrap();
        assert!(host.prefix_prompts().is_none());
        journal.append(r#"{"end":"digest"}"#).unwrap();
        journal.check().unwrap();
        let cuts = journal.cuts();
        assert_eq!(cuts.len(), 1);
        assert_eq!(cuts[0].prefix(), format!("{prefix}{resume}\n"));
    }

    #[test]
    fn samples_every_early_ordinal_then_powers_of_two() {
        let cuts: Vec<_> = (1..=70).filter(|ordinal| sampled(*ordinal)).collect();
        assert_eq!(cuts, [1, 2, 3, 4, 5, 6, 7, 8, 16, 32, 64]);
    }

    #[test]
    fn first_continuation_line_needs_a_checkpoint_even_with_a_long_prefix() {
        let header = r#"{"tape":10}"#;
        let prefix = format!("{header}\n{}", "{\"seq\":1}\n".repeat(20));
        let journal = Journal {
            host: Weak::new(),
            state: Mutex::new(State {
                text: Arc::new(prefix.clone()),
                ..State::default()
            }),
        };

        let resume = r#"{"seq":21,"ev":"resume","us":10}"#;
        let error = journal.append(resume).unwrap_err();
        assert_eq!(error.0, "the test journal lost its fixture host");
        assert_eq!(journal.check().unwrap_err(), error);
        assert_eq!(journal.text(), prefix);
        assert!(journal.cuts().is_empty());
    }

    #[test]
    fn continuation_rejects_a_non_resume_line_before_capturing() {
        let mut state = State {
            text: Arc::new("{\"tape\":10}\n".to_owned()),
            ..State::default()
        };
        let error = state
            .append(r#"{"seq":1,"ev":"resume"}"#, &Weak::new())
            .unwrap_err();
        assert_eq!(
            error.0,
            "the test journal continuation did not begin with a resume marker"
        );
        assert_eq!(state.appended, 0);
        assert!(state.cuts.is_empty());
    }

    #[test]
    fn terminal_line_does_not_require_a_host_or_create_a_cut() {
        let mut state = State {
            text: Arc::new("{\"tape\":10}\n".to_owned()),
            appended: 1,
            ..State::default()
        };
        state.append(r#"{"end":"digest"}"#, &Weak::new()).unwrap();
        assert!(state.ended);
        assert!(state.cuts.is_empty());
        assert_eq!(&*state.text, "{\"tape\":10}\n{\"end\":\"digest\"}\n");
    }
}
