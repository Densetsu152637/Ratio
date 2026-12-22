//! Verification of provisional model reservations in a multi-batch embedding.

use std::collections::{HashSet, VecDeque};

use super::{Event, Walk, event_at, open};
use crate::frame::{Amounts, MIN_REPLY_TOKENS, ModelCall, NodeId, Refused};

#[derive(Default)]
pub(super) struct FloorVerification<'a> {
    /// A floor refusal owes a zero completion for each provisional admit.
    givebacks: VecDeque<&'a str>,
    /// A cut after a refusal can defer the missing give-backs into the resume buffer.
    deferred: bool,
    /// Admit event indices proved never issued by an exact give-back then wait.
    returned_for_wait: HashSet<usize>,
}

impl<'a> Walk<'a> {
    pub(super) fn check_floor_giveback(&mut self, i: usize, event: &Event) -> Result<(), String> {
        let Some(&expected) = self.floor.givebacks.front() else {
            return Ok(());
        };
        let completes_pending = match event {
            Event::Complete { key, actual } => {
                if key == expected && actual.0 == Amounts::default() {
                    let _ = self.floor.givebacks.pop_front();
                    return Ok(());
                }
                self.floor.givebacks.contains(&key.as_str())
            }
            Event::Resume { .. } => {
                self.floor.deferred = true;
                return Ok(());
            }
            _ => false,
        };
        if self.floor.deferred && !completes_pending {
            return Ok(());
        }
        Err(format!(
            "{}: expected a zero give-back of `{expected}`",
            event_at(i)
        ))
    }

    /// A blocked batch emits its admits, the matching zero completions, then its wait.
    /// Recognize that exact sequence so a cancelled waiter can finish without an answer.
    pub(super) fn record_floor_wait(&mut self, i: usize, base: &str) {
        let count = self.l.events[..i]
            .iter()
            .rev()
            .take_while(|event| {
                matches!(event, Event::Complete { key, actual }
                    if open::base(key) == base && actual.0 == Amounts::default())
            })
            .count();
        if count == 0 || self.l.entry_at.contains_key(base) {
            return;
        }
        let givebacks = i - count;
        let Some(start) = givebacks.checked_sub(count) else {
            return;
        };
        let Event::Admit {
            frame,
            model: Some(call),
            ..
        } = &self.l.events[start]
        else {
            return;
        };
        if !is_floor_model(call) {
            return;
        }
        let exact = self.l.events[start..givebacks]
            .iter()
            .zip(&self.l.events[givebacks..i])
            .enumerate()
            .all(|(j, (admit, complete))| {
                matching_admit(admit, base, frame, call, j).is_some_and(|key| {
                    !self.l.entry_at.contains_key(key)
                        && matches!(complete, Event::Complete { key: returned, .. }
                            if returned == key)
                })
            });
        if exact {
            self.floor.returned_for_wait.extend(start..givebacks);
        }
    }

    pub(super) fn returned_for_floor_wait(&self, i: usize) -> bool {
        self.floor.returned_for_wait.contains(&i)
    }

    /// A floor batch's own provisional holds are recorded as ordinary admits immediately
    /// before its refusal. Only discount a contiguous, canonical sequence of those holds,
    /// whose amounts and frame have already been checked by `admit`.
    pub(super) fn floor_refusal(
        &mut self,
        i: usize,
        key: &str,
        frame: &str,
        node: NodeId,
        call: &ModelCall,
    ) -> Option<Refused> {
        if !is_floor_model(call)
            || !self.floor.givebacks.is_empty()
            || self.l.entry_at.contains_key(key)
        {
            return None;
        }
        let (base, suffix) = open::reservation_suffix(key)?;
        let count: u32 = suffix.parse().ok()?;
        if count == 0 || count.to_string() != suffix {
            return None;
        }
        let start = i.checked_sub(count as usize)?;
        let batch: &'a [Event] = &self.l.events[start..i];
        let mut givebacks = VecDeque::new();
        for (j, event) in batch.iter().enumerate() {
            let admitted = matching_admit(event, base, frame, call, j)?;
            if !self.held.contains_key(admitted) || self.l.entry_at.contains_key(admitted) {
                return None;
            }
            givebacks.push_back(admitted);
        }
        let refused = self.ledgers.verify_floor_refusal(node, call, count)?;
        self.floor.deferred = false;
        self.floor.givebacks = givebacks;
        Some(refused)
    }
}

fn is_floor_model(call: &ModelCall) -> bool {
    call.max_tokens == Some(1) && call.min_reply == MIN_REPLY_TOKENS
}

fn matching_admit<'a>(
    event: &'a Event,
    base: &str,
    frame: &str,
    call: &ModelCall,
    index: usize,
) -> Option<&'a str> {
    let Event::Admit {
        key,
        frame: at,
        model: Some(model),
        ..
    } = event
    else {
        return None;
    };
    (at == frame && model == call && floor_key_matches(key, base, index)).then_some(key.as_str())
}

/// Checks the canonical keys of a floor batch without splitting the frame path.
fn floor_key_matches(key: &str, base: &str, index: usize) -> bool {
    if index == 0 {
        return key == base;
    }
    open::reservation_suffix(key)
        .is_some_and(|(stem, suffix)| stem == base && suffix == index.to_string())
}
