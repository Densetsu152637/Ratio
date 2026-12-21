//! Settle a lost attempt before its original request can run again.

use super::{Scheduler, TaskId};
use crate::error::RtError;
use crate::frame::{LedgerError, Ledgers, Reservation};
use crate::machine::EffectRequest;
use crate::tape::Event;

impl Scheduler {
    /// Journals the lost attempt and returns its request for ordinary live admission.
    /// The caller releases the parked task only after all open calls are resolved.
    pub(super) fn record_resume_reissue(
        &self,
        id: TaskId,
        request: EffectRequest,
        reservations: Vec<(String, Reservation)>,
    ) -> Result<EffectRequest, RtError> {
        let key = request.key().to_string();
        if self.tape.is_none() || self.resuming() || self.replaying() {
            return Err(self.diverged(
                id,
                &format!("cannot reissue interrupted effect `{key}` before switching live"),
                request.loc,
            ));
        }
        self.record(Event::Interrupted {
            key: key.clone(),
            how: "reissued".to_owned(),
        });
        complete_interrupted_holds(&request.frame.ledgers, reservations, |event| {
            self.record(event);
        })
        .map_err(|error| {
            self.diverged(
                id,
                &format!("cannot complete interrupted effect `{key}`: {error:?}"),
                request.loc,
            )
        })?;
        Ok(request)
    }

    /// An ordinary budget refusal already closes a reservation-backed call on the tape.
    /// Other prelaunch failures have no refusal line, so withdraw the pending retry.
    pub(super) fn finish_refused_reissue(
        &mut self,
        request: &EffectRequest,
        error: &RtError,
        id: TaskId,
    ) {
        if self.reissuing.is_empty() {
            return;
        }
        let key = request.key().to_string();
        if self.reissuing.contains(&key) {
            if error.kind(self.machine_of(id).prepared()) == "Budget" {
                self.reissuing.remove(&key);
            } else {
                self.withdraw_resume_reissue(request);
            }
        }
    }
}

/// Releases just the outstanding holds, which retain their own subkeys even if an
/// earlier reservation of the same call had already completed before the cut.
pub(super) fn complete_interrupted_holds(
    ledgers: &Ledgers,
    reservations: Vec<(String, Reservation)>,
    mut record: impl FnMut(Event),
) -> Result<(), LedgerError> {
    for (key, reservation) in reservations {
        ledgers.complete(&reservation, reservation.held)?;
        record(Event::Complete {
            key,
            actual: reservation.held.into(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{Amounts, Caps};

    #[test]
    fn the_remaining_hold_is_charged_once_under_its_original_subkey() {
        let caps = Caps {
            tool_calls: Some(2),
            ..Caps::default()
        };
        let (ledgers, root) = Ledgers::new(caps, 1);
        let earlier = ledgers.admit_tool(root).unwrap();
        ledgers.complete(&earlier, earlier.held).unwrap();
        let remaining = ledgers.admit_tool(root).unwrap();

        let mut events = Vec::new();
        complete_interrupted_holds(
            &ledgers,
            vec![("call~1".to_owned(), remaining)],
            |event| events.push(event),
        )
        .unwrap();

        assert_eq!(ledgers.held(), 0);
        assert_eq!(ledgers.spent(root).tool_calls, 2);
        assert!(ledgers.admit_tool(root).is_err());
        let expected = Amounts {
            tool_calls: 1,
            ..Amounts::default()
        };
        assert!(matches!(
            events.as_slice(),
            [Event::Complete { key, actual }] if key == "call~1" && actual.0 == expected
        ));
    }

    #[test]
    fn a_hold_from_another_ledger_does_not_emit_a_completion() {
        let (owner, root) = Ledgers::new(Caps::default(), 1);
        let (other, _) = Ledgers::new(Caps::default(), 1);
        let reservation = owner.admit_tool(root).unwrap();
        assert_eq!(
            complete_interrupted_holds(&other, vec![("call".to_owned(), reservation)], |_| {
                panic!("a failed ledger release must not emit a completion")
            }),
            Err(LedgerError::WrongTree),
        );
        assert_eq!(owner.spent(root).tool_calls, 0);
    }
}
