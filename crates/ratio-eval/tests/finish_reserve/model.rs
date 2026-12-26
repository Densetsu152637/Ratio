//! Single-owner, offline ledger. Each fixture event is one linearization point.

use std::collections::BTreeMap;

#[path = "model/budget.rs"]
mod budget;
#[path = "model/lifecycle.rs"]
mod lifecycle;

/// A stable fixture identifier.
pub(super) type Id = &'static str;
/// Tokens, cost, steps, model calls and tool calls, in that order.
pub(super) type Charge = [u64; 5];

/// Limits set at one node. A missing limit inherits any limits on the path.
#[derive(Clone, Copy)]
pub(super) struct Node {
    pub(super) parent: Option<Id>,
    pub(super) caps: [Option<u64>; 5],
    pub(super) slots: Option<u64>,
    pub(super) deadline: Option<u64>,
}

/// Required checks, prompt growth and answer space. Each has its own bound.
pub(super) type Forecast = [Option<Charge>; 3];

struct Requirement {
    node: Id,
    forecast: Forecast,
    done: bool,
}

/// Host controls for the simulated work.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Control {
    Guarded,
    Unguarded,
    Unsupported,
}

/// Worst-case ticks in queue, approval, execution and settlement.
pub(super) type Durations = [u64; 4];

/// A request to hold resources for one physical attempt.
#[derive(Clone, Copy)]
pub(super) struct Request {
    pub(super) node: Id,
    pub(super) requirement: Option<Id>,
    pub(super) held: Charge,
    pub(super) durations: Option<Durations>,
    pub(super) control: Control,
    pub(super) needs_approval: bool,
}

/// Absolute limits for each phase, fixed before a hold can be used.
#[derive(Clone, Copy)]
struct Deadlines {
    queue: u64,
    approval: u64,
    execution: u64,
    settlement: u64,
}

impl Deadlines {
    fn admit(now: u64, durations: Durations) -> Option<Self> {
        let [queue, approval, execution, settlement] = durations;
        let queue = now.checked_add(queue)?;
        let approval = queue.checked_add(approval)?;
        let execution = approval.checked_add(execution)?;
        let settlement = execution.checked_add(settlement)?;
        Some(Self {
            queue,
            approval,
            execution,
            settlement,
        })
    }
}

#[derive(Clone, Copy)]
struct Dispatch {
    event: Id,
    at: u64,
    cancelled: bool,
    missing: bool,
}

/// A provider receipt after the fixture has identified its sending event.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct Receipt {
    pub(super) node: Id,
    pub(super) send: Id,
    pub(super) finished: u64,
    pub(super) actual: Charge,
    pub(super) disposition: Disposition,
}

/// Whether a receipt can complete a requirement or requests a distinct attempt.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Disposition {
    Success,
    Failed,
    Retry,
}

/// The next physical attempt and the requirement it takes over.
#[derive(Clone, Copy)]
pub(super) struct Transfer {
    pub(super) attempt: Id,
    pub(super) requirement: Id,
    pub(super) held: Charge,
}

#[derive(Clone, Copy)]
enum Phase {
    Queued,
    Approval,
    Ready,
    Sent(Dispatch),
    Settled(Receipt),
    Released,
}

impl Phase {
    fn holds(self) -> bool {
        matches!(
            self,
            Self::Queued | Self::Approval | Self::Ready | Self::Sent(_)
        )
    }
}

#[derive(Clone, Copy)]
struct Attempt {
    request: Request,
    deadlines: Deadlines,
    phase: Phase,
}

/// The event log owns identities. This ledger derives ancestor balances from attempt records.
#[derive(Default)]
pub(super) struct Ledger {
    nodes: BTreeMap<Id, Node>,
    requirements: BTreeMap<Id, Requirement>,
    attempts: BTreeMap<Id, Attempt>,
    epoch: u64,
    breach: bool,
}

impl Ledger {
    /// Setup permits a single rooted tree with parents preceding their children.
    pub(super) fn add_node(&mut self, id: Id, node: Node) {
        assert!(!self.nodes.contains_key(id), "duplicate node {id}");
        match node.parent {
            None => assert!(self.nodes.is_empty(), "second root {id}"),
            Some(parent) => assert!(self.nodes.contains_key(parent), "unknown parent {parent}"),
        }
        self.nodes.insert(id, node);
    }

    /// Setup freezes the identity and path of each required review or answer.
    pub(super) fn require(&mut self, id: Id, node: Id, forecast: Forecast) {
        assert!(self.nodes.contains_key(node), "unknown node {node}");
        assert!(
            !self.requirements.contains_key(id),
            "duplicate requirement {id}"
        );
        self.requirements.insert(
            id,
            Requirement {
                node,
                forecast,
                done: false,
            },
        );
    }

    /// A changed bound can affect blocked decisions without moving a physical hold.
    pub(super) fn forecast(&mut self, id: Id, forecast: Forecast) -> &'static str {
        let Some(required) = self.requirements.get_mut(id).filter(|required| !required.done) else {
            return "bad-binding";
        };
        if required.forecast == forecast {
            return "duplicate";
        }
        required.forecast = forecast;
        self.epoch += 1;
        "forecast"
    }

    /// The release epoch is observable only after each complete transaction.
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Open requirements and unknown physical outcomes keep the turn incomplete.
    pub(super) fn finish(&self, now: u64) -> &'static str {
        let root_expired = self.nodes.values().any(|node| {
            node.parent.is_none() && node.deadline.is_some_and(|deadline| now > deadline)
        });
        if self.breach
            || root_expired
            || self.attempts.values().any(|attempt| attempt.phase.holds())
            || self.requirements.values().any(|required| !required.done)
        {
            "incomplete"
        } else {
            "complete"
        }
    }

    fn ancestors(&self, node: Id) -> impl Iterator<Item = Id> + '_ {
        std::iter::successors(Some(node), |id| self.nodes[id].parent)
    }

    fn coverage(&self) -> BTreeMap<Id, Charge> {
        self.attempts
            .values()
            .filter(|attempt| attempt.phase.holds())
            .filter_map(|attempt| {
                attempt
                    .request
                    .requirement
                    .map(|id| (id, attempt.request.held))
            })
            .collect()
    }
}
