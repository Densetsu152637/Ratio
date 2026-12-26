//! Ancestor projection and admission. No balance is copied between ledgers.

use super::{Charge, Deadlines, Forecast, Id, Ledger, Phase, Request};

const RESOURCES: [&str; 5] = ["tokens", "cost", "steps", "model-calls", "tool-calls"];

type WideCharge = [u128; 5];

#[derive(Default)]
struct Balance {
    spent: WideCharge,
    held: WideCharge,
    uncovered: WideCharge,
    active: u128,
    needed: u128,
    unknown: u128,
}

/// Binding reason for a denied admission.
pub(super) enum Refusal {
    Binding,
    Breach,
    Cap(Id, &'static str),
    Capacity(Id),
    Deadline(Id),
    Denied,
    Forecast(Id),
    TooSmall,
    Timing,
    Unguarded,
    Unsupported,
}

impl Refusal {
    pub(super) fn wire(&self) -> String {
        match self {
            Self::Binding => "bad-binding".into(),
            Self::Breach => "denied-breach".into(),
            Self::Cap(node, kind) => format!("denied-cap:{node}:{kind}"),
            Self::Capacity(node) => format!("denied-slots:{node}"),
            Self::Deadline(node) => format!("denied-deadline:{node}"),
            Self::Denied => "approval-denied".into(),
            Self::Forecast(node) => format!("denied-forecast:{node}"),
            Self::TooSmall => "denied-reserve".into(),
            Self::Timing => "denied-timing".into(),
            Self::Unguarded => "denied-guard".into(),
            Self::Unsupported => "denied-control".into(),
        }
    }
}

fn add(total: &mut WideCharge, charge: Charge) {
    for (total, amount) in total.iter_mut().zip(charge) {
        *total += u128::from(amount);
    }
}

fn forecast_total(forecast: Forecast) -> WideCharge {
    let mut total = WideCharge::default();
    for amount in forecast.into_iter().flatten() {
        add(&mut total, amount);
    }
    total
}

pub(super) fn covers(forecast: Forecast, hold: Charge) -> bool {
    !forecast.contains(&None)
        && forecast_total(forecast)
            .into_iter()
            .zip(hold)
            .all(|(required, held)| required <= u128::from(held))
}

fn amounts_wire(amounts: WideCharge) -> String {
    let [tokens, cost, steps, model, tool] = amounts;
    format!("{tokens},{cost},{steps},{model},{tool}")
}

impl Ledger {
    fn balance(&self, node: Id, skip_attempt: Option<Id>, skip_requirement: Option<Id>) -> Balance {
        let mut balance = Balance::default();
        for (&id, attempt) in &self.attempts {
            if skip_attempt == Some(id)
                || !self.ancestors(attempt.request.scope.node).any(|at| at == node)
            {
                continue;
            }
            if let Phase::Settled(receipt) = attempt.phase {
                add(&mut balance.spent, receipt.actual);
            } else if attempt.phase.holds() {
                add(&mut balance.held, attempt.request.held);
                balance.active += 1;
            }
        }

        let coverage = self.coverage();
        for (&id, required) in &self.requirements {
            if required.done
                || skip_requirement == Some(id)
                || !self.ancestors(required.node).any(|at| at == node)
            {
                continue;
            }
            if coverage.contains(id) {
                continue;
            }
            balance.needed += 1;
            if required.forecast.contains(&None) {
                balance.unknown += 1;
            }
            for amount in required.forecast.into_iter().flatten() {
                add(&mut balance.uncovered, amount);
            }
        }
        balance
    }

    /// Export the actual, held and uncovered balances plus their separate slot counts.
    pub(crate) fn balances(&self, node: Id) -> String {
        if !self.nodes.contains_key(node) {
            return "bad-binding".into();
        }
        let balance = self.balance(node, None, None);
        format!(
            "ledger:{}/{}/{}/{}/{}/{}",
            amounts_wire(balance.spent),
            amounts_wire(balance.held),
            amounts_wire(balance.uncovered),
            balance.active,
            balance.needed,
            balance.unknown
        )
    }

    pub(super) fn check(
        &self,
        request: Request,
        skip_attempt: Option<Id>,
        deadlines: Deadlines,
    ) -> Result<(), Refusal> {
        if self.denied.contains(request.subject) {
            return Err(Refusal::Denied);
        }
        if request
            .scope
            .forecast_target
            .is_some_and(|id| self.requirements[id].done)
        {
            return Err(Refusal::Binding);
        }
        if request.scope.requirement.is_none() && self.breach {
            return Err(Refusal::Breach);
        }
        self.check_requirement(request, skip_attempt)?;
        for at in self.ancestors(request.scope.node) {
            self.check_node(at, request, skip_attempt, deadlines)?;
        }
        Ok(())
    }

    fn check_requirement(&self, request: Request, skip_attempt: Option<Id>) -> Result<(), Refusal> {
        let Some(id) = request.scope.requirement else {
            return Ok(());
        };
        let required = self.requirements.get(id).ok_or(Refusal::Binding)?;
        if required.done
            || required.node != request.scope.node
            || self.attempts.iter().any(|(&attempt_id, held)| {
                Some(attempt_id) != skip_attempt
                    && held.phase.holds()
                    && held.request.scope.requirement == Some(id)
            })
        {
            return Err(Refusal::Binding);
        }
        if required.forecast.contains(&None) {
            return Err(Refusal::Forecast(required.node));
        }
        if !covers(required.forecast, request.held) {
            return Err(Refusal::TooSmall);
        }
        Ok(())
    }

    fn check_node(
        &self,
        node: Id,
        request: Request,
        skip_attempt: Option<Id>,
        deadlines: Deadlines,
    ) -> Result<(), Refusal> {
        let limits = self.nodes[node];
        let balance = self.balance(node, skip_attempt, request.scope.requirement);
        if limits
            .deadline
            .is_some_and(|deadline| deadlines.settlement > deadline)
        {
            return Err(Refusal::Deadline(node));
        }
        if request.scope.requirement.is_none() && balance.unknown > 0 {
            return Err(Refusal::Forecast(node));
        }
        if limits
            .slots
            .is_some_and(|slots| balance.active + balance.needed + 1 > u128::from(slots))
        {
            return Err(Refusal::Capacity(node));
        }
        for (index, cap) in limits.caps.into_iter().enumerate() {
            let projected = balance.spent[index]
                + balance.held[index]
                + balance.uncovered[index]
                + u128::from(request.held[index]);
            if cap.is_some_and(|cap| projected > u128::from(cap)) {
                return Err(Refusal::Cap(node, RESOURCES[index]));
            }
        }
        Ok(())
    }
}
