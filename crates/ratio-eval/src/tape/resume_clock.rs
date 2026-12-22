//! Wall time and branch timing evidence reconstructed from a verified resume prefix.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::{Event, Loaded, prefix_cursor::branch_for_key};

#[derive(Debug)]
struct SleepStart {
    at: Duration,
    followed_by_progress: bool,
}

/// Timing records used during the replay-to-live transition.
#[derive(Debug)]
pub(crate) struct ResumeClock {
    elapsed_before: Duration,
    timers: HashMap<String, HashMap<u32, Duration>>,
    sleeps: HashMap<String, HashMap<(u64, u64), SleepStart>>,
}

impl ResumeClock {
    /// Index the verified prefix and combine its clock with the host's elapsed time.
    pub(crate) fn from_prefix(events: &[Event], since_start: Duration) -> Self {
        let mut clock = Self {
            elapsed_before: since_start,
            timers: HashMap::new(),
            sleeps: HashMap::new(),
        };
        // Walk backwards to classify a sleep by whether its branch has a later prefix event.
        let mut later = HashSet::new();
        for event in events.iter().rev() {
            let us = match event {
                Event::Timer { branch, scope, us } => {
                    clock
                        .timers
                        .entry(branch.clone())
                        .or_default()
                        .insert(*scope, Duration::from_micros(*us));
                    later.insert(branch.as_str());
                    *us
                }
                Event::Sleep {
                    branch,
                    effects,
                    steps,
                    us,
                } => {
                    clock.sleeps.entry(branch.clone()).or_default().insert(
                        (*effects, *steps),
                        SleepStart {
                            at: Duration::from_micros(*us),
                            followed_by_progress: !later.insert(branch.as_str()),
                        },
                    );
                    *us
                }
                Event::Steps { branch, .. }
                | Event::CancelPoint { branch, .. }
                | Event::TimeoutFired { branch, .. }
                | Event::CacheMiss { branch, .. }
                | Event::CacheWait { branch, .. }
                | Event::CacheHit { branch, .. }
                | Event::CacheCycle { branch, .. } => {
                    later.insert(branch.as_str());
                    continue;
                }
                Event::Resume { us } => *us,
                _ => continue,
            };
            clock.elapsed_before = clock.elapsed_before.max(Duration::from_micros(us));
        }
        clock
    }

    pub(super) fn note_entry_progress(&mut self, loaded: &Loaded) {
        let mut latest = HashMap::new();
        for (key, &index) in &loaded.entry_at {
            latest
                .entry(branch_for_key(key))
                .and_modify(|seen: &mut usize| *seen = (*seen).max(index))
                .or_insert(index);
        }
        for (index, event) in loaded.events.iter().enumerate() {
            if let Event::Sleep {
                branch,
                effects,
                steps,
                ..
            } = event
                && latest
                    .get(branch.as_str())
                    .is_some_and(|later| *later > index)
                && let Some(mark) = self
                    .sleeps
                    .get_mut(branch)
                    .and_then(|sleeps| sleeps.get_mut(&(*effects, *steps)))
            {
                mark.followed_by_progress = true;
            }
        }
    }

    pub(crate) fn elapsed_before(&self) -> Duration {
        self.elapsed_before
    }

    /// The timestamp of the join and of buffered timer entries after the cut.
    pub(crate) fn resume_us(&self) -> u64 {
        u64::try_from(self.elapsed_before.as_micros()).unwrap_or(u64::MAX)
    }

    pub(crate) fn timer_entered(&self, branch: &str, scope: u32) -> Option<Duration> {
        self.timers.get(branch)?.get(&scope).copied()
    }

    pub(crate) fn sleep_started(&self, branch: &str, point: (u64, u64)) -> Option<Duration> {
        Some(self.sleeps.get(branch)?.get(&point)?.at)
    }

    /// These sleeps are released first at replay quiescence, ahead of ambiguous sleeps.
    pub(crate) fn sleep_followed_by_progress(&self, branch: &str, point: (u64, u64)) -> bool {
        self.sleeps
            .get(branch)
            .and_then(|sleeps| sleeps.get(&point))
            .is_some_and(|sleep| sleep.followed_by_progress)
    }
}

/// Reconstruct a deadline relative to a representable anchor. Use a start of zero for wall
/// caps, and the recorded start for a timeout or sleep. With no recorded start, the caller
/// can give a fresh duration at the switch by setting `started` equal to `elapsed_before`.
pub(crate) fn deadline_at(
    anchor: Instant,
    elapsed_before: Duration,
    started: Duration,
    limit: Duration,
) -> Instant {
    let age = elapsed_before.saturating_sub(started);
    let remaining = limit.saturating_sub(age);
    // Fail closed if even the future endpoint is outside the platform's Instant range.
    anchor.checked_add(remaining).unwrap_or(anchor)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn us(value: u64) -> Duration {
        Duration::from_micros(value)
    }

    fn sleep(branch: &str, steps: u64, start: u64) -> Event {
        Event::Sleep {
            branch: branch.into(),
            effects: 0,
            steps,
            us: start,
        }
    }

    #[test]
    fn origin_uses_the_larger_clock_and_preserves_sub_microsecond_wall_time() {
        let events = [
            sleep("a", 1, 10),
            Event::Timer {
                branch: "a".into(),
                scope: 1,
                us: 20,
            },
            Event::Resume { us: 30 },
        ];
        let skewed = ResumeClock::from_prefix(&events, us(5));
        assert_eq!(skewed.elapsed_before(), us(30));
        assert_eq!(skewed.resume_us(), 30);
        assert_eq!(skewed.timer_entered("a", 1), Some(us(20)));
        assert_eq!(skewed.sleep_started("a", (0, 1)), Some(us(10)));
        assert_eq!(skewed.sleep_started("b", (0, 1)), None);
        let host = Duration::from_nanos(30_500);
        let resumed = ResumeClock::from_prefix(&events, host);
        assert_eq!(resumed.elapsed_before(), host);
        assert_eq!(resumed.resume_us(), 30);
    }

    #[test]
    fn sleep_priority_depends_on_later_events_in_its_own_branch() {
        let events = [
            sleep("a", 1, 10),
            sleep("b", 1, 20),
            sleep("a", 2, 30),
            Event::Steps {
                branch: "a".into(),
                steps: 4,
            },
            Event::Resume { us: 40 },
        ];
        let clock = ResumeClock::from_prefix(&events, us(50));
        assert!(clock.sleep_followed_by_progress("a", (0, 1)));
        assert!(clock.sleep_followed_by_progress("a", (0, 2)));
        assert!(!clock.sleep_followed_by_progress("b", (0, 1)));
    }

    #[test]
    fn deadlines_subtract_downtime_without_reconstructing_the_turn_instant() {
        let anchor = Instant::now();
        assert_eq!(
            deadline_at(anchor, us(80), Duration::ZERO, us(100)),
            anchor + us(20)
        );
        assert_eq!(deadline_at(anchor, us(80), us(60), us(25)), anchor + us(5));
        assert_eq!(deadline_at(anchor, us(80), us(60), us(20)), anchor);
        assert_eq!(deadline_at(anchor, us(80), us(80), us(25)), anchor + us(25));
        assert_eq!(deadline_at(anchor, us(80), us(90), us(25)), anchor + us(25));
        assert_eq!(
            deadline_at(anchor, Duration::MAX, Duration::ZERO, us(25)),
            anchor
        );
    }
}
