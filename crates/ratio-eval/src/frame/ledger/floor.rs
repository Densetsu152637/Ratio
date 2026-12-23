//! Atomic reservation of the model-call floor for an embedding's batches.

use super::{Admission, Amounts, Ledgers, ModelCall, NodeId, Refused, Reservation};

#[derive(Debug)]
pub(crate) enum FloorBlocked {
    Wait(u64),
    Refused(Refused),
}

type Held = (Amounts, Option<u64>);

#[derive(Debug)]
pub(crate) struct FloorFailure {
    pub(crate) provisional: Vec<Held>,
    pub(crate) blocked: FloorBlocked,
}

impl Ledgers {
    /// Check each batch against the budgets left after the preceding batches. Only install
    /// reservations when every batch fits. Failed attempts leave the epoch and wakers alone.
    pub(crate) fn admit_floor_batch(
        &self,
        node: NodeId,
        call: &ModelCall,
        calls: u64,
    ) -> Result<Vec<Reservation>, FloorFailure> {
        let mut tree = self.tree();
        let mut pending = Amounts::default();
        let mut checked = Vec::new();
        for _ in 0..calls {
            let decision = tree.model_decision_after(node, call, pending, 0);
            match decision {
                Ok((path, held, max)) => {
                    pending = pending.plus(held);
                    checked.push((path, held, max));
                }
                Err(blocked) => {
                    let blocked = match blocked {
                        Admission::Wait { epoch, .. } => FloorBlocked::Wait(epoch),
                        Admission::Refused(r) => FloorBlocked::Refused(r),
                        Admission::Admitted(_) => unreachable!("a decision holds no reservation"),
                    };
                    let provisional = checked
                        .into_iter()
                        .map(|(_, held, max)| (held, max))
                        .collect();
                    return Err(FloorFailure {
                        provisional,
                        blocked,
                    });
                }
            }
        }
        Ok(checked
            .into_iter()
            .map(|(path, held, max)| tree.reserve(self.0.id, path, held, max))
            .collect())
    }

    /// The verifier has already installed the preceding recorded admits. They count against
    /// room, but cannot make the batch wait for a release from itself.
    pub(crate) fn verify_floor_refusal(
        &self,
        node: NodeId,
        call: &ModelCall,
        own_holds: u32,
    ) -> Option<Refused> {
        let tree = self.tree();
        match tree.model_decision_after(node, call, Amounts::default(), own_holds) {
            Err(Admission::Refused(r)) => Some(r),
            Ok(_) | Err(Admission::Wait { .. } | Admission::Admitted(_)) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::task::Waker;

    use super::super::{BudgetKind, Caps, Card, MIN_REPLY_TOKENS, Structured};
    use super::{Admission, Amounts, FloorBlocked, Ledgers, ModelCall, Refused};

    const FLOOR: ModelCall = ModelCall {
        input: 30,
        max_tokens: Some(1),
        card: Card {
            max_output: None,
            window: None,
            prices: None,
            local: true,
            structured: Structured::None,
            logprobs: false,
            thinking_cap: false,
            reasoning_stream: false,
        },
        min_reply: MIN_REPLY_TOKENS,
    };

    #[test]
    fn a_batch_cannot_wait_on_its_own_partial_reservation() {
        let (ledgers, root) = Ledgers::new(
            Caps {
                tokens: Some(50),
                ..Caps::NONE
            },
            1,
        );
        let epoch = ledgers.releases();
        let failure = ledgers.admit_floor_batch(root, &FLOOR, 2).unwrap_err();
        assert!(matches!(
            failure.blocked,
            FloorBlocked::Refused(r) if r.node == root && r.which == BudgetKind::Tokens
        ));
        assert_eq!(failure.provisional.len(), 1);
        assert_eq!(failure.provisional[0].0.tokens, 31);
        assert_eq!(ledgers.reserved(root), Amounts::default());
        assert_eq!(ledgers.releases(), epoch);
        for r in ledgers.admit_floor_batch(root, &FLOOR, 1).unwrap() {
            ledgers.cancel(&r).unwrap();
        }
    }

    #[test]
    fn a_failed_batch_can_wait_for_a_real_release() {
        let (ledgers, root) = Ledgers::new(
            Caps {
                tokens: Some(100),
                ..Caps::NONE
            },
            1,
        );
        let foreign = ModelCall { input: 50, ..FLOOR };
        let Admission::Admitted(r) = ledgers.admit_model(root, &foreign) else {
            panic!("the competing call should fit");
        };
        let failed = ledgers.admit_floor_batch(root, &FLOOR, 2).unwrap_err();
        let FloorBlocked::Wait(epoch) = failed.blocked else {
            panic!("the competing hold should cause a wait");
        };
        assert_eq!(failed.provisional.len(), 1);
        assert_eq!(ledgers.reserved(root), r.held);
        assert!(ledgers.register_waker(epoch, Waker::noop()));

        ledgers.cancel(&r).unwrap();
        assert!(!ledgers.register_waker(epoch, Waker::noop()));
        let held = ledgers.admit_floor_batch(root, &FLOOR, 2).unwrap();
        assert_eq!(held.len(), 2);
        assert_eq!(ledgers.reserved(root).tokens, 62);
        for r in held {
            ledgers.cancel(&r).unwrap();
        }
        assert_eq!(ledgers.reserved(root), Amounts::default());
    }

    #[test]
    fn the_tape_can_discount_its_own_holds_only() {
        let (ledgers, root) = Ledgers::new(
            Caps {
                tokens: Some(75),
                ..Caps::NONE
            },
            1,
        );
        let foreign = ModelCall { input: 20, ..FLOOR };
        let Admission::Admitted(external) = ledgers.admit_model(root, &foreign) else {
            panic!("the competing call should fit");
        };
        let Admission::Admitted(first) = ledgers.admit_model(root, &FLOOR) else {
            panic!("the first floor batch should fit");
        };
        assert_eq!(ledgers.verify_floor_refusal(root, &FLOOR, 1), None);
        ledgers.cancel(&external).unwrap();
        assert_eq!(ledgers.verify_floor_refusal(root, &FLOOR, 1), None);
        let Admission::Admitted(second) = ledgers.admit_model(root, &FLOOR) else {
            panic!("the second floor batch should fit");
        };
        assert_eq!(
            ledgers.verify_floor_refusal(root, &FLOOR, 2),
            Some(Refused {
                which: BudgetKind::Tokens,
                node: root,
            })
        );
        ledgers.cancel(&first).unwrap();
        ledgers.cancel(&second).unwrap();
    }
}
