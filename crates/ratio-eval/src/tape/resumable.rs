//! The version 10 rules of `verify` (stage 27, resume by replay): the write-ahead check, the
//! `issue`, `timer`, `sleep`, `resume`, `interrupted` and `honoured` events, the `interrupted`
//! outcome, the charging of interrupted calls and re-admission after a `resume`. `verify` feeds
//! every entry and every event, in the tape's order, to one [`Resumable`]. A verified
//! `agent_refuse` is terminal in `OpenCalls` and needs no reservation or resolution.

use std::collections::{HashMap, HashSet};

use super::open::{OpenCalls, base};
use super::{Entry, Event, Loaded, Res, codec, in_frame, json};
use crate::frame::{Amounts, NodeId, Reservation};
use crate::host::HostError;

/// The state of the version 10 rules over one pass of `verify`.
pub(super) struct Resumable<'a> {
    l: &'a Loaded,
    /// The tape is version 10 or later: the write-ahead check and the `timeout`-needs-`timer`
    /// rule apply (older tapes hold no write-ahead lines).
    v10: bool,
    calls: OpenCalls<'a>,
    /// Each issued call's built-in.
    issued: HashMap<&'a str, &'a str>,
    /// Issued calls that may be issued once more: an `interrupted … "reissued"` named them since
    /// their last `issue`.
    reissue: HashSet<&'a str>,
    /// The `resume` (counted from 1) at which each call was re-issued, and at which each was
    /// last named by `interrupted` or the `interrupted` outcome.
    reissued_at: HashMap<&'a str, u32>,
    interrupted_at: HashMap<&'a str, u32>,
    /// The reservations each call holds now, by base key.
    holding: HashMap<&'a str, HashSet<&'a str>>,
    /// Reservations an interruption must charge all they held, by key, and how many each call
    /// still owes.
    owed: HashMap<&'a str, Amounts>,
    owing: HashMap<&'a str, usize>,
    timers: HashSet<(&'a str, u32)>,
    sleeps: HashSet<(&'a str, u64, u64)>,
    /// The largest `us` so far.
    us: u64,
    /// The index of the last `resume` event.
    last_resume: Option<usize>,
    honoured: HashSet<&'a str>,
    /// Calls resolved `answered` or `failed` (`true`) and their resume ordinal.
    resolved: Vec<(&'a str, bool, u32)>,
}

fn err(i: usize, m: impl std::fmt::Display) -> String {
    format!("event {}: {m}", i + 1)
}

impl<'a> Resumable<'a> {
    pub(super) fn new(l: &'a Loaded) -> Resumable<'a> {
        Resumable {
            l,
            v10: l.version >= 10,
            calls: OpenCalls::default(),
            issued: HashMap::new(),
            reissue: HashSet::new(),
            reissued_at: HashMap::new(),
            interrupted_at: HashMap::new(),
            holding: HashMap::new(),
            owed: HashMap::new(),
            owing: HashMap::new(),
            timers: HashSet::new(),
            sleeps: HashSet::new(),
            us: 0,
            last_resume: None,
            honoured: HashSet::new(),
            resolved: Vec::new(),
        }
    }

    /// The open calls so far.
    pub(super) fn calls(&self) -> &OpenCalls<'a> {
        &self.calls
    }

    /// An entry, in its place among the events.
    pub(super) fn entry(&mut self, key: &'a str) -> Result<(), String> {
        let cache = self.l.entries.get(key).is_some_and(|e| e.req == "cache");
        // Write-ahead: the call left its line before it was issued.
        if self.v10 && !cache && !self.calls.issued(key) && !self.calls.admitted(key) {
            return Err(format!(
                "the entry `{key}` has no `admit` or `issue` before it: it was recorded without \
                 its write-ahead line"
            ));
        }
        if self.v10
            && !cache
            && let Some(reissued_at) = self.reissued_at.get(key)
            && self.calls.current_issue_sequence(key).is_none()
            && self.calls.admitted_since_wait(key) == 0
            && !self
                .resolved
                .iter()
                .any(|(resolved, _, at)| *resolved == key && at > reissued_at)
        {
            return Err(format!(
                "the reissued entry `{key}` has no new `admit` or `issue` before it"
            ));
        }
        if self.owing.get(key).is_some_and(|n| *n > 0) {
            return Err(format!(
                "the entry `{key}` precedes the completions of its interrupted reservations"
            ));
        }
        self.calls.entry(key);
        Ok(())
    }

    /// Checks event `i` before `verify` applies it to the ledgers. `known` says whether a frame
    /// is open; `held` is what is held now.
    #[allow(
        clippy::too_many_lines,
        reason = "a match with one arm per kind of event"
    )]
    pub(super) fn check(
        &mut self,
        i: usize,
        ev: &'a Event,
        known: &HashMap<&str, NodeId>,
        held: &HashMap<&str, Reservation>,
    ) -> Result<(), String> {
        let resumes = self.calls.resumes();
        match ev {
            Event::Issue { key, builtin } => {
                let key = key.as_str();
                if base(key) != key {
                    return Err(err(i, format!("the issued `{key}` names a reservation")));
                }
                let frame = key_frame(key, &self.l.root);
                if !known.contains_key(frame) || !in_frame(key, frame, &self.l.root) {
                    return Err(err(
                        i,
                        format!("the issued `{key}` is not a call of a frame already open"),
                    ));
                }
                if self.calls.admitted(key) {
                    return Err(err(i, format!("`{key}` is both admitted and issued")));
                }
                // Once again after each `reissued`, and never once the call has its entry or
                // its outcome.
                if self.calls.issued(key) && (self.calls.finished(key) || !self.reissue.remove(key))
                {
                    return Err(err(i, format!("`{key}` is issued twice")));
                }
                if let Some(b) = self.issued.insert(key, builtin.as_str())
                    && b != builtin.as_str()
                {
                    return Err(err(
                        i,
                        format!("`{key}` is issued as `{b}` and `{builtin}`"),
                    ));
                }
            }
            Event::Admit { key, .. } => {
                let b = base(key);
                if self.calls.issued(b) {
                    return Err(err(i, format!("`{key}` is both issued and admitted")));
                }
                if self.owing.get(b).is_some_and(|n| *n > 0) {
                    return Err(err(
                        i,
                        format!(
                            "`{key}` is admitted again before its interrupted reservations are \
                             completed"
                        ),
                    ));
                }
                if self.calls.open_at_resume(b) && self.reissued_at.get(b) != Some(&resumes) {
                    return Err(err(
                        i,
                        format!(
                            "`{key}` was open at the last `resume` and is admitted again without \
                             `interrupted … \"reissued\"`"
                        ),
                    ));
                }
            }
            Event::Complete { key, actual } => {
                if let Some(h) = self.owed.remove(key.as_str()) {
                    if actual.0 != h {
                        return Err(err(
                            i,
                            format!(
                                "the interrupted reservation `{key}` is not charged all it held"
                            ),
                        ));
                    }
                    if let Some(n) = self.owing.get_mut(base(key)) {
                        *n = n.saturating_sub(1);
                    }
                }
            }
            Event::Timer { branch, scope, us } => {
                if !self.timers.insert((branch.as_str(), *scope)) {
                    return Err(err(
                        i,
                        format!("the timeout scope {scope} of `{branch}` is entered twice"),
                    ));
                }
                self.clock(i, *us)?;
            }
            Event::Sleep {
                branch,
                effects,
                steps,
                us,
            } => {
                if !self.sleeps.insert((branch.as_str(), *effects, *steps)) {
                    return Err(err(
                        i,
                        format!("the sleep at ({effects}, {steps}) of `{branch}` is named twice"),
                    ));
                }
                self.clock(i, *us)?;
            }
            Event::TimeoutFired { branch, scope, .. } => {
                if self.v10 && !self.timers.contains(&(branch.as_str(), *scope)) {
                    return Err(err(
                        i,
                        format!(
                            "the timeout scope {scope} of `{branch}` fires without its `timer` \
                             event"
                        ),
                    ));
                }
            }
            Event::Resume { us } => {
                self.clock(i, *us)?;
                self.last_resume = Some(i);
            }
            Event::Interrupted { key, how } => {
                let key = key.as_str();
                self.interrupt(i, key, held)?;
                match how.as_str() {
                    "reissued" => {
                        if self.issued.get(key) == Some(&"meta.evaluate") {
                            return Err(err(
                                i,
                                format!("the issued evaluation `{key}` cannot be reissued"),
                            ));
                        }
                        // `interrupt` checked a resume precedes: `resumes` counts it.
                        self.reissued_at.insert(key, resumes);
                        if self.calls.issued(key) {
                            self.reissue.insert(key);
                        }
                    }
                    failed => self.resolved.push((key, failed == "failed", resumes)),
                }
            }
            Event::Ended { key, outcome, .. } if outcome == "interrupted" => {
                self.interrupt(i, key, held)?;
            }
            Event::Honoured { key } => self.honour(i, key)?,
            _ => {}
        }
        Ok(())
    }

    /// Takes event `ev` after `verify` applied it.
    pub(super) fn apply(&mut self, ev: &'a Event, sequence: u64) {
        match ev {
            Event::Admit { key, .. } => {
                self.holding
                    .entry(base(key))
                    .or_default()
                    .insert(key.as_str());
            }
            Event::Complete { key, .. } => {
                if let Some(h) = self.holding.get_mut(base(key)) {
                    h.remove(key.as_str());
                }
            }
            _ => {}
        }
        self.calls.event(ev, sequence);
    }

    fn clock(&mut self, i: usize, us: u64) -> Result<(), String> {
        if us < self.us {
            return Err(err(
                i,
                format!("a time of {us} µs, before an earlier one of {} µs", self.us),
            ));
        }
        self.us = us;
        Ok(())
    }

    /// An `interrupted` event or outcome for `key`: after a `resume`, for a call open at it,
    /// once per `resume`; every reservation the call still holds must then be completed with
    /// all it held.
    fn interrupt(
        &mut self,
        i: usize,
        key: &'a str,
        held: &HashMap<&str, Reservation>,
    ) -> Result<(), String> {
        let resumes = self.calls.resumes();
        if resumes == 0 {
            return Err(err(
                i,
                format!("`{key}` is interrupted before any `resume`"),
            ));
        }
        if base(key) != key || !self.calls.open_at_resume(key) {
            return Err(err(
                i,
                format!("`{key}` is interrupted but was not open at the last `resume`"),
            ));
        }
        if self.interrupted_at.insert(key, resumes) == Some(resumes) {
            return Err(err(
                i,
                format!("`{key}` is interrupted twice at one `resume`"),
            ));
        }
        // Owed already (an earlier interruption's completions are still to come): those are
        // every reservation it holds, since it cannot be admitted again meanwhile.
        if self.owing.get(key).is_some_and(|n| *n > 0) {
            return Ok(());
        }
        let mut n = 0;
        for sub in self.holding.get(key).into_iter().flatten() {
            if let Some(r) = held.get(sub) {
                self.owed.insert(*sub, r.held);
                n += 1;
            }
        }
        self.owing.insert(key, n);
        Ok(())
    }

    /// A `honoured` event: after a `resume`, once per key, for an approval or `declassify`
    /// answered with a Boolean before that `resume`, never ended.
    fn honour(&mut self, i: usize, key: &'a str) -> Result<(), String> {
        let Some(at) = self.last_resume else {
            return Err(err(i, format!("`{key}` is honoured before any `resume`")));
        };
        let approval = matches!(
            self.issued.get(key).copied(),
            Some("declassify" | "session.request_approval")
        );
        if !approval {
            return Err(err(
                i,
                format!("`{key}` is honoured but is not an issued approval or `declassify`"),
            ));
        }
        let before = self.l.entry_at.get(key).is_some_and(|e| *e <= at);
        let boolean = self
            .l
            .entries
            .get(key)
            .is_some_and(|e| matches!(&e.res, Res::Value(j) if codec::decode(j).ok().and_then(|v| v.as_bool()).is_some()));
        if !before || !boolean || self.l.ended.contains_key(key) {
            return Err(err(
                i,
                format!(
                    "`{key}` is honoured but has no Boolean answer before the last `resume`, or \
                     was ended"
                ),
            ));
        }
        if !self.honoured.insert(key) {
            return Err(err(i, format!("`{key}` is honoured twice")));
        }
        Ok(())
    }

    /// The end-of-tape checks of a complete tape.
    pub(super) fn end(&self) -> Result<(), String> {
        if let Some(key) = self.owed.keys().min() {
            return Err(format!(
                "the interrupted reservation `{key}` is never completed"
            ));
        }
        // A complete tape leaves no call open (the one definition of an open call).
        if let Some(key) = self.calls.open().first() {
            return Err(format!(
                "`{key}` is open at the end: it was issued or admitted but has neither an answer nor an outcome"
            ));
        }
        self.check_resolutions(true)
    }

    /// Checks every recorded resolution. A prefix can end before its answer is recorded.
    pub(super) fn check_resolutions(&self, require_complete: bool) -> Result<(), String> {
        for (key, failed, _) in &self.resolved {
            let ok = match self.l.entries.get(*key) {
                None => !require_complete,
                Some(_) if !failed => true,
                Some(e) => interrupted_failure(self.l, e),
            };
            if !ok {
                return Err(format!(
                    "`{key}` is interrupted as {} but has no {}",
                    if *failed { "failed" } else { "answered" },
                    if *failed {
                        "`ToolFailed` entry with `data.interrupted: true`"
                    } else {
                        "entry"
                    }
                ));
            }
        }
        Ok(())
    }
}

/// Whether an entry is the failure Ratio gives a call a restart interrupted: `ToolFailed`
/// whose data has `interrupted: true`.
fn interrupted_failure(l: &Loaded, e: &Entry) -> bool {
    let body = match &e.res {
        Res::Error(j) => Some(j.clone()),
        Res::ErrorBlob { name, .. } => l
            .blobs
            .get(name)
            .and_then(Option::as_ref)
            .and_then(|t| json::parse(t).ok()),
        Res::Value(_) | Res::Blob { .. } => None,
    };
    matches!(
        body.map(|j| codec::decode_error(&j)),
        Some(Ok(HostError::ToolFailed { data, .. }))
            if data.field("interrupted").and_then(|v| v.as_bool()) == Some(true)
    )
}

/// The frame an effect key is of: its path up to its last frame segment (the only kind
/// holding `@`) before the effect's own segment, or the turn's root.
pub(super) fn key_frame<'k>(key: &'k str, root: &'k str) -> &'k str {
    let Some((path, _)) = key.rsplit_once('/') else {
        return root;
    };
    let mut end = None;
    let mut at = 0;
    for seg in path.split('/') {
        at += seg.len();
        if seg.contains('@') {
            end = Some(at);
        }
        at += 1;
    }
    match end {
        Some(e) if e >= root.len() => &key[..e],
        _ => root,
    }
}

#[cfg(test)]
mod tests {
    use super::key_frame;

    #[test]
    fn a_key_names_its_frame() {
        assert_eq!(key_frame("turn/e1#0", "turn"), "turn");
        assert_eq!(key_frame("turn/c3#0.b1/e1#0", "turn"), "turn");
        assert_eq!(key_frame("turn/h@s4#0/c3#0.b1/e1#0", "turn"), "turn/h@s4#0");
        assert_eq!(
            key_frame("turn/h@s4#0/with@s9#1/e1#0", "turn"),
            "turn/h@s4#0/with@s9#1"
        );
        assert_eq!(key_frame("e1#0", "turn"), "turn");
    }
}
