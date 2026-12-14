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

use std::collections::HashMap;

use super::Event;

/// A key's base key: without the `~i` of a call's further reservations.
pub(crate) fn base(key: &str) -> &str {
    key.split_once('~').map_or(key, |(b, _)| b)
}

/// What the tape says of one call so far.
#[derive(Clone, Copy, Debug, Default)]
struct Call {
    issued: bool,
    /// The ordinal of its last `admit`, `refuse` and `wait` event (0: none).
    admit: u64,
    refuse: u64,
    wait: u64,
    answered: bool,
    ended: bool,
    /// The resume count when this state last changed, and whether the call was open at that
    /// resume (so the state at the last `resume` is known without a copy of every key).
    epoch: u32,
    open_at_resume: bool,
}

impl Call {
    fn open(self) -> bool {
        !self.answered
            && !self.ended
            && (self.issued || (self.admit > 0 && self.admit > self.refuse.max(self.wait)))
    }
}

/// The open calls of a tape, followed event by event and entry by entry in the tape's order.
#[derive(Debug, Default)]
pub(crate) struct OpenCalls<'a> {
    calls: HashMap<&'a str, Call>,
    /// Events seen (each event's ordinal).
    seen: u64,
    /// `resume` events seen.
    resumes: u32,
}

impl<'a> OpenCalls<'a> {
    /// The state of `key`'s call, about to change: remembers whether it was open at the last
    /// `resume` before the first change after it.
    fn touch(&mut self, key: &'a str) -> &mut Call {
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
    pub(crate) fn event(&mut self, ev: &'a Event) {
        self.seen += 1;
        let n = self.seen;
        match ev {
            Event::Issue { key, .. } => self.touch(key).issued = true,
            Event::Admit { key, .. } => self.touch(key).admit = n,
            Event::Refuse { key, .. } => self.touch(key).refuse = n,
            Event::Wait { key } => self.touch(key).wait = n,
            Event::Ended { key, .. } => self.touch(key).ended = true,
            Event::Resume { .. } => self.resumes += 1,
            _ => {}
        }
    }

    /// Takes an entry of the tape (an answer for `key`).
    pub(crate) fn entry(&mut self, key: &'a str) {
        self.touch(key).answered = true;
    }

    /// Whether the call `key` names is open now.
    pub(crate) fn is_open(&self, key: &str) -> bool {
        self.calls.get(base(key)).is_some_and(|c| c.open())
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
        self.calls.get(base(key)).is_some_and(|c| c.issued)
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

/// The base keys of the calls open at the end of `events`, given where each entry is among them
/// (`entry_at`: the number of events before its line), sorted.
pub(crate) fn open_calls<'a>(
    events: &'a [Event],
    entry_at: &'a HashMap<String, usize>,
) -> Vec<&'a str> {
    let mut entries: Vec<(usize, &'a str)> =
        entry_at.iter().map(|(k, at)| (*at, k.as_str())).collect();
    entries.sort_unstable();
    let mut calls = OpenCalls::default();
    let mut next = entries.iter().peekable();
    for (i, ev) in events.iter().enumerate() {
        while let Some((_, k)) = next.next_if(|(at, _)| *at <= i) {
            calls.entry(*k);
        }
        calls.event(ev);
    }
    for (_, k) in next {
        calls.entry(*k);
    }
    calls.open()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Amounts;
    use crate::tape::AmountsRec;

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
            .map(str::to_owned)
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
        assert!(open(&[admit(K), refuse(&sub)], &[]).is_empty());
        assert!(open(&[admit(K), refuse(&sub), complete(K)], &[]).is_empty());
        // An embed that gave back and waited.
        assert!(open(&[admit(K), complete(K), wait(K)], &[]).is_empty());
        // Only `wait` (or `cap`).
        assert!(open(&[wait(K)], &[]).is_empty());
        // Answered, or ended.
        assert!(open(&[admit(K), complete(K)], &[(K, 2)]).is_empty());
        assert!(open(&[issue(K)], &[(K, 1)]).is_empty());
        let ended = Event::Ended {
            key: K.to_owned(),
            outcome: "aborted".to_owned(),
            digest: None,
        };
        assert!(open(&[admit(K), complete(K), ended], &[]).is_empty());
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
        for e in &evs {
            c.event(e);
        }
        assert!(c.open_at_resume(K));
        c.entry(K);
        assert!(c.open_at_resume(K), "still the state at the resume");
        assert!(!c.is_open(K));
        assert!(!c.open_at_resume("turn/e2#0"));
    }
}
