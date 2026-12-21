//! Outcomes of real golden writes, replayed only at matching synthetic calls.

use std::sync::{Arc, Mutex, PoisonError};

use super::{EffectKey, HostError, TestingHost, invalid, lock};

#[derive(Clone)]
pub(super) struct GoldenUpdate {
    call: Invocation,
    outcome: Result<(), HostError>,
}

pub(super) type GoldenOutcomes = Arc<[GoldenUpdate]>;

#[derive(Clone, PartialEq, Eq)]
struct Invocation {
    key: EffectKey,
    name: [u8; 32],
    value: [u8; 32],
}

pub(super) enum GoldenUpdates {
    Recording(Vec<GoldenUpdate>),
    Probe {
        next: usize,
        recorded: Option<GoldenOutcomes>,
        mismatch: bool,
    },
}

impl GoldenUpdates {
    pub(super) fn probe(next: usize) -> Self {
        Self::Probe {
            next,
            recorded: None,
            mismatch: false,
        }
    }

    pub(super) fn cursor(&self) -> usize {
        match self {
            Self::Recording(updates) => updates.len(),
            Self::Probe { next, .. } => *next,
        }
    }

    fn attach(&mut self, updates: &GoldenOutcomes) -> Result<(), &'static str> {
        if let Self::Probe { next, recorded, .. } = self
            && *next <= updates.len()
        {
            *recorded = Some(Arc::clone(updates));
            return Ok(());
        }
        Err("its golden update checkpoint does not match the recording")
    }

    pub(super) fn apply(
        &mut self,
        key: &EffectKey,
        name: &str,
        value: &str,
        write: impl FnOnce() -> Result<(), HostError>,
    ) -> Result<(), HostError> {
        let call = Invocation {
            key: key.clone(),
            name: ratio_check::sha256(name.as_bytes()),
            value: ratio_check::sha256(value.as_bytes()),
        };
        match self {
            Self::Recording(updates) => {
                let outcome = write();
                updates.push(GoldenUpdate {
                    call,
                    outcome: outcome.clone(),
                });
                outcome
            }
            Self::Probe {
                next,
                recorded,
                mismatch,
            } => {
                if let Some(expected) = recorded.as_ref().and_then(|updates| updates.get(*next))
                    && expected.call == call
                {
                    *next += 1;
                    return expected.outcome.clone();
                }
                *mismatch = true;
                Err(invalid("no matching recorded outcome for a golden update"))
            }
        }
    }

    fn verified(&self) -> bool {
        match self {
            Self::Recording(_) => false,
            Self::Probe {
                next,
                recorded,
                mismatch,
            } => !mismatch && recorded.as_ref().is_some_and(|updates| *next == updates.len()),
        }
    }
}

impl TestingHost {
    pub(super) fn recorded_golden_updates(&self) -> GoldenOutcomes {
        if let Some(state) = &self.golden_updates
            && let GoldenUpdates::Recording(updates) = &*lock(state)
        {
            return Arc::from(updates.as_slice());
        }
        Arc::default()
    }

    pub(super) fn restore_golden_updates(
        &mut self,
        updates: &GoldenOutcomes,
    ) -> Result<(), &'static str> {
        match &mut self.golden_updates {
            Some(state) => state
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .attach(updates),
            None if updates.is_empty() => Ok(()),
            None => Err("its checkpoint is missing golden update state"),
        }
    }

    pub(super) fn golden_updates_verified(&self) -> bool {
        self.golden_updates
            .as_ref()
            .is_none_or(|state| lock(state).verified())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::testing::{TestFiles, files};

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn key(occurrence: u32) -> EffectKey {
        EffectKey {
            frame: Arc::from("test"),
            branch: Arc::from(""),
            site: ([0; 32], 1),
            occurrence,
        }
    }

    #[test]
    fn real_write_outcomes_survive_two_restarts_without_probe_writes() {
        let folder = std::env::temp_dir().join(format!(
            "ratio-golden-update-outcomes-{}",
            std::process::id()
        ));
        fs::create_dir(&folder).unwrap();
        let scratch = Scratch(folder);
        fs::create_dir_all(scratch.0.join("golden/blocked.txt")).unwrap();
        let files = TestFiles::folder(&scratch.0);
        let writes = Cell::new(0);
        let write = |name, value| {
            writes.set(writes.get() + 1);
            files::write_golden(&files, name, value)
        };

        let mut original = GoldenUpdates::Recording(Vec::new());
        original
            .apply(&key(0), "repeated", "first", || write("repeated", "first"))
            .unwrap();
        let first_cut = original.cursor();
        let failure = original
            .apply(&key(1), "blocked", "payload", || write("blocked", "payload"))
            .unwrap_err();
        original
            .apply(&key(2), "repeated", "second", || write("repeated", "second"))
            .unwrap();
        let GoldenUpdates::Recording(updates) = original else {
            unreachable!();
        };
        let updates: GoldenOutcomes = Arc::from(updates);
        assert_eq!(writes.get(), 3);

        let mut first_probe = GoldenUpdates::probe(first_cut);
        first_probe.attach(&updates).unwrap();
        let replayed = first_probe
            .apply(&key(1), "blocked", "payload", || write("blocked", "payload"))
            .unwrap_err();
        let (HostError::Invalid { message: original }, HostError::Invalid { message: replay }) =
            (failure, replayed)
        else {
            panic!("the blocked target should produce the same Invalid outcome");
        };
        assert_eq!(original, replay);
        let mut second_probe = GoldenUpdates::probe(first_probe.cursor());
        second_probe.attach(&updates).unwrap();
        second_probe
            .apply(&key(2), "repeated", "second", || write("repeated", "second"))
            .unwrap();
        assert!(second_probe.verified());
        assert_eq!(writes.get(), 3);
        assert_eq!(
            fs::read_to_string(scratch.0.join("golden/repeated.txt")).unwrap(),
            "second"
        );
    }

    #[test]
    fn changed_or_unconsumed_updates_cannot_pass_verification() {
        let mut original = GoldenUpdates::Recording(Vec::new());
        original.apply(&key(0), "name", "value", || Ok(())).unwrap();
        let GoldenUpdates::Recording(updates) = original else {
            unreachable!();
        };
        let updates: GoldenOutcomes = Arc::from(updates);
        for (call, name, value) in [
            (key(1), "name", "value"),
            (key(0), "other", "value"),
            (key(0), "name", "changed"),
        ] {
            let mut probe = GoldenUpdates::probe(0);
            probe.attach(&updates).unwrap();
            assert!(!probe.verified());
            assert!(probe.apply(&call, name, value, || unreachable!()).is_err());
            probe
                .apply(&key(0), "name", "value", || unreachable!())
                .unwrap();
            assert!(!probe.verified());
        }
    }
}
