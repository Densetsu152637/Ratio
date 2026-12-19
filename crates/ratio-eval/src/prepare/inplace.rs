//! The calls that may update a local's own value in place.

use std::collections::HashMap;

use ratio_ir::{ArgFrom, AssignOp, BinOp};

use crate::builtins;

use super::nodes::{NodeId, PCallee, PKind, PStmt};
use super::program::Prepared;

/// A call that may update a local's own value in place:
/// the value of the statement `s = list.push(s, x)`, `s = map.set(s, k, v)` or `s = s + t` (a
/// plain `=` to the whole of `s`, the call written directly, without overrides). Its first
/// operand reads `s`, which the statement then overwrites with the result, and nothing is
/// evaluated between the operation and that write: it is the last use of the value `s` held.
/// (`s += t` needs no mark: the assignment reads and writes `s` itself.) The
/// machine checks the rest when the call is made (that the slot still holds the very value of
/// the argument, that nothing else holds it, that nothing can fail or yield before the write)
/// and otherwise makes the call as any other.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InPlace {
    /// The local slot the updated collection lives in.
    pub slot: u32,
    /// The update.
    pub op: InPlaceOp,
}

/// The update a call makes in place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InPlaceOp {
    /// `list.push(s, x)`.
    Push,
    /// `map.set(s, k, v)`.
    Set,
    /// `s + t` (on lists).
    Concat,
}

/// Every call of the program that may update a local's value in place ([`InPlace`]).
pub(super) fn in_place_calls(p: &Prepared) -> HashMap<NodeId, InPlace> {
    let (push, set) = (builtins::lookup("list.push"), builtins::lookup("map.set"));
    let mut out = HashMap::new();
    for n in &p.nodes {
        let PKind::Block(stmts) = &n.kind else {
            continue;
        };
        for stmt in stmts {
            let PStmt::Assign {
                slot,
                path,
                op: AssignOp::Set,
                value,
                ..
            } = stmt
            else {
                continue;
            };
            let reads = |a: NodeId| {
                p.nodes
                    .get(a as usize)
                    .is_some_and(|a| matches!(a.kind, PKind::Local(s) if s == *slot))
            };
            let value_kind = p.nodes.get(*value as usize).map(|v| &v.kind);
            if let Some(PKind::Binary(BinOp::Add, a, _)) = value_kind {
                if path.is_empty() && reads(*a) {
                    out.insert(
                        *value,
                        InPlace {
                            slot: *slot,
                            op: InPlaceOp::Concat,
                        },
                    );
                }
                continue;
            }
            let Some(PKind::Call {
                callee: PCallee::Builtin(b),
                args,
                order,
                config: None,
                ..
            }) = value_kind
            else {
                continue;
            };
            let op = if Some(*b) == push {
                InPlaceOp::Push
            } else if Some(*b) == set {
                InPlaceOp::Set
            } else {
                continue;
            };
            // The parameter the list or map is passed as, wherever it is written.
            let Some(ArgFrom::Written(first)) = order.first() else {
                continue;
            };
            if path.is_empty() && args.get(*first as usize).is_some_and(|a| reads(*a)) {
                out.insert(*value, InPlace { slot: *slot, op });
            }
        }
    }
    out
}
