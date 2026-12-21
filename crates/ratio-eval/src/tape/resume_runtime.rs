//! Irreversible transition from verified-prefix consumption to durable recording.

use std::sync::atomic::Ordering;
use std::time::Duration;

use super::prefix::OpenCall;
use super::{Event, Loaded, Tape, TapeHost, lock, open};
use crate::{
    EffectRequest,
    frame::FrameCtx,
    host::{FrameOutcome, HostError},
};

pub(super) enum ResumeFrame {
    Open(FrameCtx, FrameCtx),
    Close(FrameCtx, FrameOutcome),
}
use super::prefix_cursor::event_key;

impl Loaded {
    pub(super) fn has_discarded_answer(&self, key: &str) -> bool {
        self.entries.contains_key(key)
            && match self.ended.get(key) {
                Some((kind, _)) => kind == "drained",
                None => self.reparented.contains(key),
            }
    }
}

impl TapeHost {
    pub(super) fn consume(
        &self,
        kind: &'static str,
        key: &str,
        predicate: impl Fn(&Event) -> bool,
    ) -> bool {
        let Some((resume, loaded)) = self.resume.as_ref().zip(self.loaded()) else {
            return false;
        };
        lock(&resume.cursor).consume_event(loaded, kind, key, predicate)
    }

    pub(super) fn consume_all(
        &self,
        kind: &'static str,
        key: &str,
        predicate: impl Fn(&Event) -> bool,
    ) {
        while self.consume(kind, key, &predicate) {}
    }

    pub(super) fn consume_answer(&self, loaded: &Loaded, key: &str) {
        if let Some(resume) = &self.resume {
            lock(&resume.cursor).consume_entry(loaded, key);
            self.consume_all("issue", key, |_| true);
            self.consume_all("interrupted", key, |_| true);
            self.consume_all("honoured", key, |_| true);
        }
    }

    pub(super) fn switch_resume(&self) -> Result<(), String> {
        let Some(resume) = &self.resume else {
            return Err("this tape is not a resume".into());
        };
        let mut cursor = lock(&resume.cursor);
        if cursor.attempted {
            return Err("the resume switch has already been attempted".into());
        }
        if let Some(message) = lock(&self.rep).diverged.clone() {
            return Err(message);
        }
        let Some(started) = cursor.started else {
            return Err("the resumed turn has not started".into());
        };
        if let Some(name) = cursor.first_unreached() {
            return Err(format!("the resume prefix still needs {name}"));
        }
        cursor.attempted = true;
        let elapsed = resume
            .clock
            .elapsed_before()
            .saturating_add(started.elapsed());
        let us = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let mut buffer = std::mem::take(&mut cursor.buffer);
        for event in &mut buffer {
            if let Event::Timer { us: timer_us, .. } = event {
                *timer_us = us;
            }
        }
        let mut recording = lock(&self.rec);
        let first = recording.seq;
        let events = std::iter::once(Event::Resume { us }).chain(buffer);
        let mut batch = Vec::new();
        for (index, event) in events.enumerate() {
            let sequence = first + index as u64;
            let line = event.to_j(sequence).text();
            if !Self::room(&mut recording, line.len().saturating_mul(2)) {
                let error = "the tape has no room for the resume switch".to_owned();
                self.diverge(error.clone());
                return Err(error);
            }
            batch.push((sequence, line, event));
        }
        for (_, line, _) in &batch {
            if let Err(error) = resume.sink.append(line) {
                let message = format!("the resume switch could not be stored: {error}");
                self.diverge(message.clone());
                return Err(message);
            }
        }
        for (sequence, line, event) in batch {
            recording.seq = sequence;
            recording.lines.push(line);
            recording.events.push(event);
        }
        recording.sink = Some(resume.sink.clone());
        drop(recording);
        for frame in std::mem::take(&mut cursor.frames) {
            match frame {
                ResumeFrame::Open(parent, child) => {
                    if resume.inner.open_frame(&parent, &child).is_err() {
                        let message = format!("the host could not restore frame `{}`", child.path);
                        self.diverge(message.clone());
                        return Err(message);
                    }
                }
                ResumeFrame::Close(frame, outcome) => resume.inner.close_frame(&frame, outcome),
            }
        }
        resume.live.store(true, Ordering::Release);
        Ok(())
    }

    pub(super) fn resume_elapsed_before(&self) -> Duration {
        self.resume
            .as_ref()
            .map_or(Duration::ZERO, |r| r.clock.elapsed_before())
    }

    pub(super) fn consume_admission(&self, key: &str) {
        let Some(loaded) = self.loaded().filter(|_| self.resume.is_some()) else {
            return;
        };
        // Consume every stage event for this call, including give-backs before the last wait.
        for event in &loaded.events {
            match event {
                Event::Admit { key: item, .. } | Event::Refuse { key: item, .. }
                    if open::base(item) == key =>
                {
                    self.consume(event.name(), event_key(event), |candidate| {
                        candidate.to_j(0).text() == event.to_j(0).text()
                    });
                }
                Event::Cap { node, .. } if open::base(node) == key => {
                    self.consume("cap", node, |_| true);
                }
                Event::Wait { key: item } if open::base(item) == key => {
                    self.consume("wait", item, |_| true);
                }
                Event::Complete { key: item, actual }
                    if open::base(item) == key && actual.0 == crate::frame::Amounts::default() =>
                {
                    self.consume("complete", item, |candidate| matches!(candidate, Event::Complete {actual, ..} if actual.0 == crate::frame::Amounts::default()));
                }
                _ => {}
            }
        }
        self.consume_all("interrupted", key, |_| true);
        self.consume_all("honoured", key, |_| true);
    }

    pub(super) fn consume_discarded_answer(
        &self,
        req: &EffectRequest,
    ) -> Result<Option<Event>, String> {
        let key = req.key().to_string();
        let loaded = self
            .loaded()
            .filter(|_| self.resuming())
            .ok_or_else(|| format!("the tape has no resume prefix for `{key}`"))?;
        if !loaded.has_discarded_answer(&key) {
            return Err(format!("the tape has no discarded answer for `{key}`"));
        }
        let entry = loaded
            .entries
            .get(&key)
            .ok_or_else(|| format!("the tape has no drained answer for `{key}`"))?;
        let (builtin, args) = super::digest_args(req, &self.options().redaction_key);
        let labelled = args
            .iter()
            .any(|(_, value)| crate::sink::check(value).is_err());
        let digest = self.digest(&super::codec::request_text(&builtin, &args), labelled);
        if digest != entry.req {
            return Err(format!(
                "the drained request at `{key}` differs from the tape"
            ));
        }
        let terminal = if loaded.ended.contains_key(&key) {
            None
        } else {
            let discarded = self
                .entry_body(loaded, entry, &key, false)
                .ok_or_else(|| format!("the tape cannot read the drained answer for `{key}`"))??;
            Some(Event::Ended {
                key: key.clone(),
                outcome: "drained".to_owned(),
                digest: discarded.ok().map(|value| self.value_digest(&value)),
            })
        };
        self.consume_answer(loaded, &key);
        Ok(terminal)
    }

    pub(super) fn check_resume_answer(
        &self,
        req: &EffectRequest,
        actual: &Result<crate::Value, HostError>,
    ) -> Result<(), String> {
        let Some(loaded) = self.loaded() else {
            return Ok(());
        };
        let named = req.key().to_string();
        let entry = loaded
            .entries
            .get(&named)
            .ok_or_else(|| format!("the tape has no entry for `{named}`"))?;
        let builtin = crate::host::bridge::classify(req);
        if matches!(builtin, crate::host::bridge::Call::Approve(_))
            || matches!(&builtin, crate::host::bridge::Call::Op(op) if crate::host::bridge::from_user(&op.builtin))
        {
            let options = self.options();
            let (builtin, args) = super::digest_args(req, &options.redaction_key);
            let labelled = args.iter().any(|(_, v)| crate::sink::check(v).is_err());
            let digest = self.digest(&super::codec::request_text(&builtin, &args), labelled);
            let expected = self
                .entry_body(loaded, entry, &named, false)
                .ok_or_else(|| format!("the tape cannot read the answer for `{named}`"))??;
            let program = self.program_of();
            let encode = |result: &Result<crate::Value, HostError>| match result {
                Ok(value) => super::codec::encode_in(value, true, program.as_deref())
                    .map(|j| (true, j.text())),
                Err(error) => Ok((false, super::codec::encode_error(error).text())),
            };
            if digest != entry.req || encode(&expected)? != encode(actual)? {
                return Err(format!(
                    "the prompt or answer for `{named}` differs from the tape"
                ));
            }
        }
        self.consume_answer(loaded, &named);
        Ok(())
    }

    pub(super) fn prior_charges(
        &self,
        key: &str,
        include_latest: bool,
    ) -> Vec<(String, crate::frame::Amounts)> {
        let Some(loaded) = self.loaded() else {
            return Vec::new();
        };
        let charges = historical_charges(&loaded.events, key, include_latest);
        let mut cursor = self.resume.as_ref().map(|resume| lock(&resume.cursor));
        charges
            .into_iter()
            .map(|(index, named, actual)| {
                if let Some(cursor) = &mut cursor {
                    cursor.consume_index("complete", named, index);
                }
                (named.to_owned(), actual)
            })
            .collect()
    }

    pub(super) fn resume_open(&self, key: &str) -> Option<&OpenCall> {
        self.resume
            .as_ref()?
            .open_calls
            .iter()
            .find(|call| call.key == key)
    }

    pub(super) fn honour_resume(&self, frame: &FrameCtx, req: &EffectRequest) -> Option<bool> {
        let resume = self.resume.as_ref().filter(|_| self.resuming())?;
        let loaded = self.loaded()?;
        let key = req.key();
        let named = key.to_string();
        let entry = loaded.entries.get(&named)?;
        let crate::host::bridge::Call::Approve(approval) = crate::host::bridge::classify(req)
        else {
            return None;
        };
        let (builtin, args) = super::digest_args(req, &resume.options.redaction_key);
        let labelled = args
            .iter()
            .any(|(_, value)| crate::sink::check(value).is_err());
        let digest = self.digest(&super::codec::request_text(&builtin, &args), labelled);
        if digest != entry.req {
            self.diverge(format!(
                "the approval request at `{named}` differs from the tape"
            ));
            return None;
        }
        let answer = self
            .entry_body(loaded, entry, &named, false)?
            .ok()?
            .ok()?
            .as_bool()?;
        if !matches!(
            resume
                .resolver
                .approval(frame, &key, &approval, &digest, answer),
            super::ApprovalResolution::Honour
        ) {
            return None;
        }
        lock(&resume.cursor).record_honour(loaded, named);
        Some(answer)
    }

    pub(super) fn resolved_host(&self) -> &std::sync::Arc<dyn crate::host::Host> {
        match self.resume.as_ref().filter(|_| self.live()) {
            Some(resume) => &resume.inner,
            None => &self.inner,
        }
    }

    pub(super) fn metadata_host(&self) -> &std::sync::Arc<dyn crate::host::Host> {
        match &self.resume {
            Some(resume) => &resume.inner,
            None => &self.inner,
        }
    }
}

fn historical_charges<'a>(
    events: &'a [Event],
    key: &str,
    include_latest: bool,
) -> Vec<(usize, &'a str, crate::frame::Amounts)> {
    let mut later_admission = std::collections::HashSet::new();
    let mut completions = std::collections::HashMap::new();
    let mut before_reissue = false;
    let mut charges = Vec::new();
    for (index, event) in events.iter().enumerate().rev() {
        match event {
            Event::Interrupted { key: named, how } if named == key && how == "reissued" => {
                before_reissue = true;
            }
            Event::Complete { key: named, actual } if open::base(named) == key => {
                completions.insert(named.as_str(), (index, actual.0));
            }
            Event::Admit { key: named, .. } if open::base(named) == key => {
                let earlier_admission = !later_admission.insert(named.as_str());
                // An interrupted hold can be settled after the reissue marker. Use its
                // matching Admit's position to identify the attempt that incurred the charge.
                if let Some((index, actual)) = completions.remove(named.as_str())
                    && (include_latest || before_reissue || earlier_admission)
                {
                    charges.push((index, named.as_str(), actual));
                }
            }
            _ => {}
        }
    }
    charges.sort_unstable_by_key(|(index, _, _)| *index);
    charges
}

#[cfg(test)]
#[path = "resume_runtime_tests.rs"]
mod tests;
