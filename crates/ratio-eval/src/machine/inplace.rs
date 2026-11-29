//! Last-use moves and in-place updates (design `loops-and-vector-ops`, LV-8).
//!
//! In `xs = list.push(xs, x)`, `m = map.set(m, k, v)`, `s = s + t` and `s += t` (on lists) the
//! operation is the last use of the value the local held: the statement overwrites the local
//! with its result, and nothing is evaluated in between ([`crate::prepare::InPlace`]). Every
//! operand is evaluated first, as always, and the operation pays its charge; then, when it is
//! safe, the local gives up its copy of the value (the move: the operand that read it is now its
//! only holder), and the update is made on it in place wherever no one else holds its nodes
//! ([`List::push_in_place`], [`Map::insert_in_place`], [`List::concat_in_place`]).
//!
//! Nothing observable changes. The value, labels and errors are the operation's (`list_push`,
//! `map_set`, [`Machine::binary`]'s list `+`), computed from the same parts. The steps are its
//! own: the in-place update is made after the same charges, and makes none. The heap's charges
//! are the copy's: the in-place update makes every allocation the copy would, in its order,
//! before changing anything (made as one when the ledger has room for the run, which gives the
//! same live total and peak), and what the old value held alone is not given back where it is
//! displaced but kept ([`Retired`]) until the assignment, where the general walk drops the old
//! value. A value anything else holds (another local, a closure, a concurrent branch, a cache,
//! the package state, the session store, a tape, the host) is never written: its nodes are
//! shared, so the update copies them.
//!
//! Every condition is checked when the call is made, and any doubt makes the call as any other
//! (the local keeping its value): the fast paths are on ([`Prepared::fast_paths`]); the local
//! still holds the very value of the argument (the same tree and labels); no checkpoint is due
//! (so no yield and no cancellation can fall between the call and the assignment); the
//! assignment's gathering of the result touches no ledger (the frame credit covers its slot)
//! and its branch restriction holds; and nothing displaced by an earlier update is waiting.
//! On an error the update has changed nothing (it is all or nothing) and the local gets its
//! value back, so a `try`, a `defer` or a `catch` sees what the general walk leaves.
//!
//! [`List::push_in_place`]: crate::plist::List::push_in_place
//! [`Map::insert_in_place`]: crate::pmap::Map::insert_in_place
//! [`List::concat_in_place`]: crate::plist::List::concat_in_place

use ratio_ir::{BinOp, Loc};

use super::{Machine, Ran, fault};
use crate::builtins::{BUILTINS, CallArgs, Imp};
use crate::error::{Kind, RtError, raise};
use crate::heap::cost;
use crate::labels::Labels;
use crate::ops::{self, steps_for};
use crate::plist::Retired;
use crate::prepare::{InPlace, InPlaceOp, NodeId, Prepared};
use crate::value::{Repr, Value};

impl Machine {
    /// The in-place update call `node` may be (LV-8), when the fast paths are on.
    pub(super) fn in_place_target(p: &Prepared, node: NodeId) -> Option<InPlace> {
        if !p.fast_paths() || p.in_place.is_empty() {
            return None;
        }
        p.in_place.get(&node).copied()
    }

    /// Makes the call `target` marks (`list.push` or `map.set` on a local the statement
    /// overwrites): charged as any built-in call, then made on the local's own value when
    /// [`Machine::in_place_ready`] holds, else as any other call.
    pub(super) fn call_in_place(
        &mut self,
        p: &Prepared,
        b: u16,
        target: InPlace,
        mut args: CallArgs,
        type_args: &[u32],
        loc: Loc,
    ) {
        self.pending_override = None;
        let Some(builtin) = BUILTINS.get(b as usize).copied() else {
            return self.invalid("an unknown built-in", Labels::NONE, loc);
        };
        let Some(paid) = self.pay_builtin(builtin, &args, loc) else {
            return;
        };
        let operands = match target.op {
            InPlaceOp::Push => 2,
            InPlaceOp::Set => 3,
            InPlaceOp::Concat => 0,
        };
        let ready = matches!(builtin.imp, Imp::Pure(_))
            && !builtin.offloadable()
            && args.len() == operands
            && args.iter().all(Option::is_some)
            && args
                .first()
                .and_then(Option::as_ref)
                .is_some_and(|arg| self.in_place_ready(target, arg, true));
        if !ready {
            return self.run_builtin(p, builtin, &args, type_args, loc, paid);
        }
        // The local gives up its copy (the argument holds the same tree, so nothing is given
        // back), then the argument is moved out of the call.
        if let Some(s) = self.local_mut(target.slot) {
            drop(std::mem::take(&mut s.value));
        }
        let Some(mut value) = args.first_mut().and_then(Option::take) else {
            return self.invalid(
                "a built-in was called without a required argument",
                Labels::NONE,
                loc,
            );
        };
        crate::work::reset();
        let mut retired = std::mem::take(&mut self.retired);
        let result = update(
            p,
            &self.heap,
            target.op,
            &mut value,
            &args,
            loc,
            &mut retired,
        );
        self.retired = retired;
        let result = match result {
            Ok(()) => {
                self.in_place_count += 1;
                Ok(value)
            }
            Err(e) => {
                // Nothing changed: the local holds what it held.
                if let Some(s) = self.local_mut(target.slot) {
                    s.value = value;
                }
                Err(e)
            }
        };
        drop(paid.scratch);
        let ran = Ran {
            result,
            debit: 0,
            work: crate::work::total(),
        };
        self.finish_pure(builtin, paid.n, paid.pre, loc, ran, false);
    }

    /// `s + t` on lists, for `s = s + t` (`gathered`: the assignment's frame gathers the result)
    /// or `s += t` (made by the assignment itself), on the local's own value when
    /// [`Machine::in_place_ready`] holds: the value, labels, errors and charges of
    /// [`Machine::binary`]'s list `+`. Anything but two lists is `binary` itself.
    pub(super) fn add_in_place(
        &mut self,
        p: &Prepared,
        slot: u32,
        mut a: Value,
        b: &Value,
        loc: Loc,
        gathered: bool,
    ) -> Result<Value, RtError> {
        let (Repr::List(x), Repr::List(y)) = (&a.repr, &b.repr) else {
            return self.binary(p, BinOp::Add, &a, b, loc);
        };
        let labels = a.labels | b.labels;
        self.charge(
            steps_for(ops::log_work(x.len().saturating_add(y.len()))),
            loc,
        )?;
        if !self.in_place_ready(
            InPlace {
                slot,
                op: InPlaceOp::Concat,
            },
            &a,
            gathered,
        ) {
            return x
                .concat(&self.heap, y)
                .map(|l| Value::new_list(l).with_labels(labels))
                .map_err(|f| fault(p, f, labels, loc));
        }
        if let Some(s) = self.local_mut(slot) {
            drop(std::mem::take(&mut s.value));
        }
        let Repr::List(l) = &mut a.repr else {
            unreachable!("checked to be a list");
        };
        match l.concat_in_place(&self.heap, y, &mut self.retired) {
            Ok(()) => {
                self.in_place_count += 1;
                a.labels |= labels;
                Ok(a)
            }
            Err(f) => {
                if let Some(s) = self.local_mut(slot) {
                    s.value = a;
                }
                Err(fault(p, f, labels, loc))
            }
        }
    }

    /// Whether the update `target` may be made on the local's own value, given the operand
    /// `arg` that read it (see the module comment); `gathered` when the assignment's frame
    /// still has to gather the result. Any doubt is a no.
    fn in_place_ready(&self, target: InPlace, arg: &Value, gathered: bool) -> bool {
        let Some(slot) = self.local(target.slot) else {
            return false;
        };
        let same = slot.value.labels == arg.labels
            && match (&slot.value.repr, &arg.repr, target.op) {
                (Repr::List(a), Repr::List(b), InPlaceOp::Push | InPlaceOp::Concat) => a.same(b),
                (Repr::Map(a), Repr::Map(b), InPlaceOp::Set) => a.same(b),
                _ => false,
            };
        same && self.p.fast_paths()
            && slot.level == self.level
            && self.retired.is_empty()
            // No checkpoint before the assignment: no yield, no cancellation between them; and
            // the assignment gathers the result without touching a ledger.
            && (!gathered || (!self.yield_due && self.credit.covers(cost::SLOT)))
    }

    /// The current call's slot `slot`, to write.
    fn local_mut(&mut self, slot: u32) -> Option<&mut super::Slot> {
        if self.bases.is_empty() {
            return None;
        }
        let i = self.base.checked_add(slot as usize)?;
        self.slots.get_mut(i)
    }
}

/// `list.push(xs, x)` or `map.set(m, k, v)` made on `value` itself: the value, labels and
/// errors of `list_push` and `map_set`.
fn update(
    p: &Prepared,
    heap: &crate::heap::Heap,
    op: InPlaceOp,
    value: &mut Value,
    args: &[Option<Value>],
    loc: Loc,
    retired: &mut Retired,
) -> Result<(), RtError> {
    let operand = |i: usize| {
        args.get(i).and_then(Option::as_ref).ok_or_else(|| {
            raise(
                p,
                Kind::Invalid,
                "a built-in was called without a required argument",
                Labels::NONE,
                loc,
            )
        })
    };
    match (op, &mut value.repr) {
        (InPlaceOp::Push, Repr::List(l)) => {
            let x = operand(1)?;
            l.push_in_place(heap, x, retired)
                .map_err(|f| fault(p, f, value.labels, loc))
        }
        (InPlaceOp::Set, Repr::Map(m)) => {
            let (k, v) = (operand(1)?, operand(2)?);
            // Whether the key set grew depends on the key, and on the keys it was compared with.
            let (_, path) = m.probe(k);
            let labels = value.labels | k.labels | path;
            m.insert_in_place(heap, k, v, retired)
                .map_err(|f| fault(p, f, labels, loc))?;
            value.labels |= labels;
            Ok(())
        }
        _ => Err(raise(
            p,
            Kind::Invalid,
            "an in-place update of the wrong kind of value",
            value.labels,
            loc,
        )),
    }
}
