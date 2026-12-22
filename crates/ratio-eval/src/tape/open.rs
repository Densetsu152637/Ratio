//! The open calls of a tape (stage 27, resume by replay): the one definition of a call that
//! may have been issued and whose result the tape does not hold. `verify` uses it for the
//! version 10 rules (`interrupted`, the `interrupted` outcome, re-admission after a `resume`);
//! a resumed turn's loading and its replay use it too, so the three never disagree.
//!
//! A call, named by its base key (its `key~i` reservations included), is **open** when it has
//! neither an entry nor an `ended` event, and either
//!
//! - an `issue` event, or
//! - an `admit` event after which the tape holds no `refuse` and no `wait` of the key.
//!
//! The second covers a reservation still held, and a call whose reservations were all
//! completed with no entry after them (the cut fell between its `complete` events and its
//! entry: it ran, and its result is unknown). A key whose admission ended in a `refuse` (a
//! refused call is never issued and records no entry) or in a give-back followed by `wait` (an
//! admission that waited) is not open, nor is a key with only `cap` or `wait` events.
//!
//! Among open calls, the replay tells issued ones from never-issued ones by the number of
//! distinct reservations (`key`, `key~1`, …) admitted after the key's last `wait` event
//! ([`OpenCalls::admitted_since_wait`]): an admission that waited gave back all it held.

use std::collections::{HashMap, HashSet};

use super::Event;

/// A key's base key: without the `~i` of a call's further reservations.
pub(crate) fn base(key: &str) -> &str {
    reservation_suffix(key).map_or(key, |(base, _)| base)
}

/// Split only the final effect segment. Frame paths can contain a literal '~'.
pub(super) fn reservation_suffix(key: &str) -> Option<(&str, &str)> {
    let (path, effect) = key.rsplit_once('/')?;
    let (base, suffix) = effect.split_once('~')?;
    Some((&key[..path.len() + 1 + base.len()], suffix))
}

/// What the tape says of one call so far.
#[derive(Clone, Debug, Default)]
struct Call<'a> {
    /// The actual tape sequence of the latest write-ahead event.
    issue_sequence: Option<u64>,
    last_reissue_sequence: u64,
    /// The ordinal of its last `admit`, `refuse` and `wait` event (0: none).
    admit: u64,
    refuse: u64,
    wait: u64,
    /// The distinct reservations admitted since its last `wait` event.
    since_wait: HashSet<&'a str>,
    answered: bool,
    ended: bool,
    /// The resume count when this state last changed, and whether the call was open at that
    /// resume (so the state at the last `resume` is known without a copy of every key).
    epoch: u32,
    open_at_resume: bool,
}

impl Call<'_> {
    fn open(&self) -> bool {
        !self.answered
            && !self.ended
            && (self.issue_sequence.is_some()
                || (self.admit > 0 && self.admit > self.refuse.max(self.wait)))
    }
}

/// The open calls of a tape, followed event by event and entry by entry in the tape's order.
#[derive(Debug, Default)]
pub(crate) struct OpenCalls<'a> {
    calls: HashMap<&'a str, Call<'a>>,
    /// Events seen (each event's ordinal).
    seen: u64,
    /// `resume` events seen.
    resumes: u32,
}

impl<'a> OpenCalls<'a> {
    /// The state of `key`'s call, about to change: remembers whether it was open at the last
    /// `resume` before the first change after it.
    fn touch(&mut self, key: &'a str) -> &mut Call<'a> {
        let resumes = self.resumes;
        let c = self.calls.entry(base(key)).or_insert(Call {
            epoch: resumes,
            ..Call::default()
        });
        if c.epoch != resumes {
            c.open_at_resume = c.open();
            c.epoch = resumes;
        }
        c
    }

    /// Takes the next event of the tape.
    pub(crate) fn event(&mut self, ev: &'a Event, sequence: u64) {
        self.seen += 1;
        let n = self.seen;
        match ev {
            Event::Issue { key, .. } => self.touch(key).issue_sequence = Some(sequence),
            Event::Admit { key, .. } => {
                let c = self.touch(key);
                c.admit = n;
                c.since_wait.insert(key);
            }
            Event::Refuse { key, .. } => self.touch(key).refuse = n,
            Event::Wait { key } => {
                let c = self.touch(key);
                c.wait = n;
                c.since_wait.clear();
            }
            Event::Interrupted { key, how } if how == "reissued" => {
                let call = self.touch(key);
                call.last_reissue_sequence = sequence;
                call.since_wait.clear();
            }
            Event::Ended { key, .. } => self.touch(key).ended = true,
            Event::Resume { .. } => self.resumes += 1,
            _ => {}
        }
    }

    /// Takes an entry of the tape (an answer for `key`).
    pub(crate) fn entry(&mut self, key: &'a str) {
        self.touch(key).answered = true;
    }

    /// Whether the call `key` names was open at the last `resume` (never, before one).
    pub(crate) fn open_at_resume(&self, key: &str) -> bool {
        if self.resumes == 0 {
            return false;
        }
        self.calls.get(base(key)).is_some_and(|c| {
            if c.epoch == self.resumes {
                c.open_at_resume
            } else {
                c.open()
            }
        })
    }

    /// The `resume` events seen so far.
    pub(crate) fn resumes(&self) -> u32 {
        self.resumes
    }

    /// Whether the call `key` names was issued (has an `issue` event).
    pub(crate) fn issued(&self, key: &str) -> bool {
        self.latest_issue_sequence(key).is_some()
    }

    /// The latest actual write-ahead sequence for the call, if it has an issue event.
    pub(crate) fn latest_issue_sequence(&self, key: &str) -> Option<u64> {
        self.calls
            .get(base(key))
            .and_then(|call| call.issue_sequence)
    }

    /// Actual issuance sequence of the current attempt, if it has been issued.
    pub(crate) fn current_issue_sequence(&self, key: &str) -> Option<u64> {
        let call = self.calls.get(base(key))?;
        call.issue_sequence
            .filter(|sequence| *sequence > call.last_reissue_sequence)
    }

    /// Whether the call `key` names has its entry or its `ended` event: it can never be issued
    /// again.
    pub(crate) fn finished(&self, key: &str) -> bool {
        self.calls
            .get(base(key))
            .is_some_and(|c| c.answered || c.ended)
    }

    /// How many distinct reservations of the call `key` names (`key`, `key~1`, …) were
    /// admitted after its last `wait` event (all of them, without one). Among open calls, the
    /// replay, which knows how many the call needs, tells an issued call (all admitted) from
    /// one never issued (fewer).
    pub(crate) fn admitted_since_wait(&self, key: &str) -> usize {
        self.calls.get(base(key)).map_or(0, |c| c.since_wait.len())
    }

    /// Whether the call `key` names was admitted at least once.
    pub(crate) fn admitted(&self, key: &str) -> bool {
        self.calls.get(base(key)).is_some_and(|c| c.admit > 0)
    }

    /// Whether the call `key` names was refused after its last admission: a part-way refusal,
    /// which is never issued and records no entry.
    pub(crate) fn refused_after_admit(&self, key: &str) -> bool {
        self.calls
            .get(base(key))
            .is_some_and(|c| c.admit > 0 && c.refuse > c.admit)
    }

    /// The base keys of the calls open now, sorted.
    pub(crate) fn open(&self) -> Vec<&'a str> {
        let mut v: Vec<&'a str> = self
            .calls
            .iter()
            .filter(|(_, c)| c.open())
            .map(|(k, _)| *k)
            .collect();
        v.sort_unstable();
        v
    }
}

/// The calls open at the end of `events`, given where each entry is among them (`entry_at`:
/// the number of events before its line): each base key, sorted, with the count of
/// [`OpenCalls::admitted_since_wait`].
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "R-27 S3: `TapeHost::resume` computes a prefix's open set with it"
    )
)]
pub(crate) fn open_calls<'a>(
    events: &'a [Event],
    event_sequences: &[u64],
    entry_at: &'a HashMap<String, usize>,
) -> Vec<(&'a str, usize)> {
    let mut entries: Vec<(usize, &'a str)> =
        entry_at.iter().map(|(k, at)| (*at, k.as_str())).collect();
    entries.sort_unstable();
    let mut calls = OpenCalls::default();
    let mut next = entries.iter().peekable();
    for (i, ev) in events.iter().enumerate() {
        while let Some((_, k)) = next.next_if(|(at, _)| *at <= i) {
            calls.entry(k);
        }
        calls.event(ev, event_sequences[i]);
    }
    for (_, k) in next {
        calls.entry(k);
    }
    calls
        .open()
        .into_iter()
        .map(|k| (k, calls.admitted_since_wait(k)))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::{Event, OpenCalls, open_calls as collect_open_calls};
    use crate::frame::Amounts;
    use crate::tape::AmountsRec;

    fn open_calls<'a>(
        events: &'a [Event],
        entries: &'a HashMap<String, usize>,
    ) -> Vec<(&'a str, usize)> {
        let sequences: Vec<u64> = (1..=events.len() as u64).collect();
        collect_open_calls(events, &sequences, entries)
    }

    fn admit(key: &str) -> Event {
        Event::Admit {
            key: key.to_owned(),
            frame: "turn".to_owned(),
            held: AmountsRec::default(),
            max: None,
            model: None,
        }
    }
    fn complete(key: &str) -> Event {
        Event::Complete {
            key: key.to_owned(),
            actual: AmountsRec(Amounts::default()),
        }
    }
    fn refuse(key: &str) -> Event {
        Event::Refuse {
            key: key.to_owned(),
            frame: "turn".to_owned(),
            which: "tool_calls".to_owned(),
            model: None,
            by_cap: false,
        }
    }
    fn wait(key: &str) -> Event {
        Event::Wait {
            key: key.to_owned(),
        }
    }
    fn issue(key: &str) -> Event {
        Event::Issue {
            key: key.to_owned(),
            builtin: "memory.read".to_owned(),
        }
    }

    fn open(events: &[Event], entries: &[(&str, usize)]) -> Vec<String> {
        let at: HashMap<String, usize> =
            entries.iter().map(|(k, a)| ((*k).to_owned(), *a)).collect();
        open_calls(events, &at)
            .into_iter()
            .map(|(k, _)| k.to_owned())
            .collect()
    }

    const K: &str = "turn/e1#0";

    #[test]
    fn held_issued_and_completed_without_entry_are_open() {
        // A reservation still held.
        assert_eq!(open(&[admit(K)], &[]), [K]);
        // An `issue` without its entry.
        assert_eq!(open(&[issue(K)], &[]), [K]);
        // The `complete` events precede a missing entry: it ran, its result is unknown.
        assert_eq!(open(&[admit(K), complete(K)], &[]), [K]);
        // An embed's give-back cut before its `wait`.
        let sub = format!("{K}~1");
        assert_eq!(open(&[admit(K), complete(K), admit(&sub)], &[]), [K]);
    }

    #[test]
    fn refused_waited_and_answered_calls_are_not_open() {
        let sub = format!("{K}~1");
        // A part-way refusal, before and after its give-back.
        assert_eq!(open(&[admit(K), refuse(&sub)], &[]), Vec::<String>::new());
        assert_eq!(
            open(&[admit(K), refuse(&sub), complete(K)], &[]),
            Vec::<String>::new()
        );
        // An embed that gave back and waited.
        assert_eq!(
            open(&[admit(K), complete(K), wait(K)], &[]),
            Vec::<String>::new()
        );
        // Only `wait` (or `cap`).
        assert_eq!(open(&[wait(K)], &[]), Vec::<String>::new());
        // Answered, or ended.
        assert_eq!(
            open(&[admit(K), complete(K)], &[(K, 2)]),
            Vec::<String>::new()
        );
        assert_eq!(open(&[issue(K)], &[(K, 1)]), Vec::<String>::new());
        let ended = Event::Ended {
            key: K.to_owned(),
            outcome: "aborted".to_owned(),
            digest: None,
        };
        assert_eq!(
            open(&[admit(K), complete(K), ended], &[]),
            Vec::<String>::new()
        );
        // A re-admission after a wait is open again.
        assert_eq!(open(&[admit(K), complete(K), wait(K), admit(K)], &[]), [K]);
    }

    #[test]
    fn the_state_at_the_last_resume_is_kept() {
        let evs = [
            admit(K),
            Event::Resume { us: 0 },
            Event::Interrupted {
                key: K.to_owned(),
                how: "reissued".to_owned(),
            },
            complete(K),
            admit(K),
        ];
        let mut c = OpenCalls::default();
        for (index, e) in evs.iter().enumerate() {
            c.event(e, index as u64 + 1);
        }
        assert!(c.open_at_resume(K));
        c.entry(K);
        assert!(c.open_at_resume(K), "still the state at the resume");
        assert_eq!(c.open(), Vec::<&str>::new());
        assert!(c.finished(K));
        assert!(!c.open_at_resume("turn/e2#0"));
    }

    #[test]
    fn issue_sequence_tracks_the_latest_attempt() {
        let first = issue(K);
        let resume = Event::Resume { us: 0 };
        let reissued = Event::Interrupted {
            key: K.to_owned(),
            how: "reissued".to_owned(),
        };
        let second = issue(K);
        let other = admit("turn/e2#0");
        let mut calls = OpenCalls::default();
        calls.event(&first, 11);
        assert_eq!(calls.latest_issue_sequence(K), Some(11));

        calls.event(&resume, 12);
        calls.event(&reissued, 13);
        assert_eq!(calls.current_issue_sequence(K), None);
        assert_eq!(calls.latest_issue_sequence(K), Some(11));
        calls.event(&second, 14);
        assert_eq!(calls.current_issue_sequence(K), Some(14));
        assert_eq!(calls.latest_issue_sequence(K), Some(14));
        assert!(calls.open_at_resume(K));

        calls.event(&other, 15);
        assert!(calls.open().contains(&"turn/e2#0"));
        assert_eq!(calls.latest_issue_sequence("turn/e2#0"), None);
        assert_eq!(calls.latest_issue_sequence("turn/e3#0"), None);
    }

    #[test]
    fn reservations_admitted_since_the_last_wait_are_counted() {
        let sub = format!("{K}~1");
        let at = HashMap::new();
        // Both admitted, then given back with a wait, then the first admitted again: 1.
        let evs = [
            admit(K),
            admit(&sub),
            complete(K),
            complete(&sub),
            wait(K),
            admit(K),
        ];
        assert_eq!(open_calls(&evs, &at), [(K, 1)]);
        // Both admitted, no wait: 2.
        assert_eq!(open_calls(&[admit(K), admit(&sub)], &at), [(K, 2)]);
        // A part-way admission: 1.
        assert_eq!(open_calls(&[admit(K)], &at), [(K, 1)]);
        // An issued call admits nothing.
        assert_eq!(open_calls(&[issue(K)], &at), [(K, 0)]);
    }
}
