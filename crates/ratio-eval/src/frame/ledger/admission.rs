//! Live admission against all enclosing ledger nodes.

use super::{
    Admission, Amounts, BudgetKind, Ledgers, ModelCall, NodeId, Prices, Refused, Reservation, Tree,
    min_opt,
};

/// Units per million, for prices.
const MILLION: u128 = 1_000_000;

/// The cost of `tokens` at `price` per million, rounded up.
fn cost_of(tokens: u64, price: u64) -> u64 {
    let c = (u128::from(tokens) * u128::from(price)).div_ceil(MILLION);
    u64::try_from(c).unwrap_or(u64::MAX)
}

/// The most tokens `budget` pays for at `price` per million (`None`: unbounded).
fn tokens_for(budget: u64, price: u64) -> Option<u64> {
    if price == 0 {
        return None;
    }
    let t = u128::from(budget) * MILLION / u128::from(price);
    Some(u64::try_from(t).unwrap_or(u64::MAX))
}

impl Ledgers {
    /// Sets a new frame's own agent limit before publishing that frame.
    pub(crate) fn limit_agents(&self, node: NodeId, limit: Option<u64>) {
        let mut tree = self.tree();
        if tree.get(node).is_some() {
            tree.node_mut(node.index).agents_left = limit;
        }
    }

    /// Returns the nearest enclosing agent cap for a recorded refusal.
    pub(crate) fn agent_cap(&self, node: NodeId) -> Option<NodeId> {
        let tree = self.tree();
        tree.open_path(node)?.into_iter().find_map(|index| {
            let frame = tree.node(index);
            frame.agents_left.map(|_| tree.id(index))
        })
    }

    /// Checks that the named limiter is a current, configured cap enclosing the caller.
    pub(crate) fn is_agent_cap_on_path(&self, caller: NodeId, limiter: NodeId) -> bool {
        let tree = self.tree();
        tree.get(limiter)
            .is_some_and(|node| node.agents_left.is_some())
            && tree
                .open_path(caller)
                .is_some_and(|path| path.contains(&limiter.index))
    }

    /// Charges an entire spawn request to all enclosing caps or refuses without charging.
    pub(crate) fn start_agents(&self, node: NodeId, count: Option<u64>) -> Result<(), NodeId> {
        let mut tree = self.tree();
        let path = tree.open_path(node).ok_or(node)?;
        for &index in &path {
            let frame = tree.node(index);
            if frame
                .agents_left
                .is_some_and(|left| count.is_none_or(|n| n > left))
            {
                return Err(tree.id(index));
            }
        }
        if let Some(n) = count {
            for index in path {
                if let Some(left) = &mut tree.node_mut(index).agents_left {
                    *left -= n;
                }
            }
        }
        Ok(())
    }

    /// Admits a tool call: one `tool_calls` on every ledger of the path.
    ///
    /// # Errors
    ///
    /// `tool_calls` when a ledger on the path has none left (or the frame is closed).
    pub fn admit_tool(&self, node: NodeId) -> Result<Reservation, Refused> {
        let mut t = self.tree();
        let refuse = |n: NodeId| Refused {
            which: BudgetKind::ToolCalls,
            node: n,
        };
        let path = t.open_path(node).ok_or(refuse(node))?;
        if let Some(i) = t.short_of_one(&path, BudgetKind::ToolCalls) {
            return Err(refuse(t.id(i)));
        }
        let held = Amounts {
            tool_calls: 1,
            ..Amounts::default()
        };
        Ok(t.reserve(self.0.id, path, held, None))
    }

    /// Admits a model call by reservation (see the module documentation).
    #[must_use]
    pub fn admit_model(&self, node: NodeId, call: &ModelCall) -> Admission {
        let mut t = self.tree();
        match t.model_decision(node, call) {
            Ok((path, held, effective)) => {
                Admission::Admitted(t.reserve(self.0.id, path, held, effective))
            }
            Err(a) => a,
        }
    }

    /// Admits a model call on `node`, a cascade's `budget` node under `outer` (its frame's),
    /// against `node` and its ancestors as [`Ledgers::admit_model`] does; but when `node`
    /// itself would refuse, a refusal by `outer` or an ancestor is reported instead, so a call
    /// both would refuse is the frame's refusal. Under one lock.
    #[must_use]
    pub fn admit_model_within(&self, node: NodeId, outer: NodeId, call: &ModelCall) -> Admission {
        let mut t = self.tree();
        match t.model_decision(node, call) {
            Ok((path, held, effective)) => {
                Admission::Admitted(t.reserve(self.0.id, path, held, effective))
            }
            Err(Admission::Refused(r)) if r.node == node => match t.model_decision(outer, call) {
                Err(Admission::Refused(o)) => Admission::Refused(o),
                _ => Admission::Refused(r),
            },
            Err(a) => a,
        }
    }
}

/// What a path leaves for a call's output: the room every ledger covers after the input, the
/// first ledger that cannot cover the input itself, and the ledger that binds the room.
struct Room {
    out: Option<u64>,
    short: Option<(BudgetKind, u32)>,
    binding: Option<(BudgetKind, u32)>,
}

impl Tree {
    /// The prices `call` is charged at; a hosted model without prices is refused under any cost
    /// cap on the path.
    fn prices_for(&self, path: &[u32], call: &ModelCall) -> Result<Prices, Admission> {
        let prices = if call.card.local {
            Some(Prices::default())
        } else {
            call.card.prices
        };
        if let Some(p) = prices {
            return Ok(p);
        }
        match path.iter().find(|&&i| self.node(i).caps.cost.is_some()) {
            Some(&i) => Err(Admission::Refused(Refused {
                which: BudgetKind::Cost,
                node: self.id(i),
            })),
            None => Ok(Prices::default()),
        }
    }

    fn room_along(
        &self,
        path: &[u32],
        input: u64,
        in_cost: u64,
        out_price: u64,
        pending: Amounts,
    ) -> Room {
        let mut r = Room {
            out: None,
            short: None,
            binding: None,
        };
        for &i in path {
            if let Some(avail) = self.avail(i, BudgetKind::Tokens) {
                match avail.saturating_sub(pending.tokens).checked_sub(input) {
                    Some(out) => r.bind(out, BudgetKind::Tokens, i),
                    None => {
                        r.short.get_or_insert((BudgetKind::Tokens, i));
                    }
                }
            }
            if let Some(avail) = self.avail(i, BudgetKind::Cost) {
                match avail.saturating_sub(pending.cost).checked_sub(in_cost) {
                    Some(left) => {
                        if let Some(out) = tokens_for(left, out_price) {
                            r.bind(out, BudgetKind::Cost, i);
                        }
                    }
                    None => {
                        r.short.get_or_insert((BudgetKind::Cost, i));
                    }
                }
            }
        }
        r
    }
}

impl Room {
    fn bind(&mut self, out: u64, kind: BudgetKind, i: u32) {
        if self.out.is_none_or(|r| out < r) {
            self.out = Some(out);
            self.binding = Some((kind, i));
        }
    }
}

impl Tree {
    /// What admitting `call` on `node` would do: the path, the amounts to hold and the
    /// effective `max_tokens`, or the wait or refusal (see the module documentation).
    fn model_decision(
        &self,
        node: NodeId,
        call: &ModelCall,
    ) -> Result<(Vec<u32>, Amounts, Option<u64>), Admission> {
        self.model_decision_after(node, call, Amounts::default(), 0)
    }

    pub(super) fn model_decision_after(
        &self,
        node: NodeId,
        call: &ModelCall,
        pending: Amounts,
        own_holds: u32,
    ) -> Result<(Vec<u32>, Amounts, Option<u64>), Admission> {
        let t = self;
        let Some(path) = t.open_path(node) else {
            return Err(Admission::Refused(Refused {
                which: BudgetKind::ModelCalls,
                node,
            }));
        };
        let prices = t.prices_for(&path, call)?;
        if let Some(&i) = path.iter().find(|&&i| {
            t.avail(i, BudgetKind::ModelCalls)
                .is_some_and(|avail| avail <= pending.model_calls)
        }) {
            return Err(Admission::Refused(Refused {
                which: BudgetKind::ModelCalls,
                node: t.id(i),
            }));
        }
        let in_cost = cost_of(call.input, prices.input);
        let Room {
            out: room,
            short,
            binding,
        } = t.room_along(&path, call.input, in_cost, prices.output, pending);
        let model_max = call
            .card
            .max_output
            .or_else(|| call.card.window.map(|w| w.saturating_sub(call.input)));
        let effective = min_opt(min_opt(call.max_tokens, model_max), room);
        let floor = call
            .min_reply
            .min(call.max_tokens.unwrap_or(u64::MAX))
            .min(model_max.unwrap_or(u64::MAX))
            .max(1);
        let below = effective.is_some_and(|e| e < floor);
        if short.is_some() || below {
            // Only a release on the ledger that binds can make room there.
            let (which, i) = short
                .or(binding)
                .unwrap_or((BudgetKind::Tokens, node.index));
            let at = t.id(i);
            if t.node(i).held > own_holds {
                return Err(Admission::Wait {
                    epoch: t.releases,
                    node: at,
                });
            }
            return Err(Admission::Refused(Refused { which, node: at }));
        }
        let out = effective.unwrap_or(0);
        let held = Amounts {
            tokens: call.input.saturating_add(out),
            cost: in_cost.saturating_add(cost_of(out, prices.output)),
            model_calls: 1,
            ..Amounts::default()
        };
        Ok((path, held, effective))
    }
}
