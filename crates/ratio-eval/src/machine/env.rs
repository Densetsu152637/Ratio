//! Step and heap accounting, and the local-slot environment.

use ratio_ir::Loc;

use super::Machine;
use super::state::{K, Mode, Signal, Slot, slots_of};
use super::types::{CHECKPOINT, fault};
use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::value::{Fault, Value};

impl Machine {
    // ---- accounting ----

    /// Debug builds: the frame credit's use is what the frames on the stack hold, so no path
    /// keeps a charge for values it dropped.
    pub(super) fn check_credit(&self) {
        if cfg!(debug_assertions) {
            let held: u64 = self
                .ctl
                .iter()
                .map(|k| match k {
                    K::Collect { vals, .. } | K::Assign { vals, .. } | K::Section { vals, .. } => {
                        slots_of(vals.len())
                    }
                    K::Fast(state) => crate::heap::cost::SLOT.saturating_mul(state.held),
                    _ => 0,
                })
                .sum();
            assert_eq!(
                self.credit.used, held,
                "the frame credit lost track of a frame"
            );
        }
    }

    /// Debits `n` steps, or raises `Budget { which: steps }` without debiting.
    pub(super) fn charge(&mut self, n: u64, loc: Loc) -> Result<(), RtError> {
        let next = self.steps.saturating_add(n);
        if next > self.frames.step_limit || self.step_cap.is_some_and(|c| next > c) {
            let mut e = raise(
                &self.p,
                Kind::Budget("steps"),
                "the step limit was reached",
                Labels::NONE,
                loc,
            );
            e.scope = self.frames.step_scope;
            return Err(e);
        }
        self.steps = next;
        if self.steps >= self.next_checkpoint {
            self.yield_due = true;
            self.next_checkpoint = (self.steps / CHECKPOINT + 1) * CHECKPOINT;
        }
        Ok(())
    }

    pub(super) fn fail(&mut self, e: RtError) {
        self.mode = Mode::Unwind(Signal::Raise(e));
    }

    pub(super) fn invalid(&mut self, message: &str, labels: Labels, loc: Loc) {
        let e = raise(&self.p, Kind::Invalid, message, labels, loc);
        self.fail(e);
    }

    pub(super) fn fault_at(&mut self, f: Fault, labels: Labels, loc: Loc) {
        let e = fault(&self.p, f, labels, loc);
        self.fail(e);
    }

    // ---- locals ----

    pub(super) fn get(&self, slot: u32) -> Option<Value> {
        self.local(slot).map(|s| s.value.clone())
    }

    /// The current call's slot `slot`, if it has one.
    pub(super) fn local(&self, slot: u32) -> Option<&Slot> {
        if self.bases.is_empty() {
            return None;
        }
        self.slots.get(self.base.checked_add(slot as usize)?)
    }

    pub(super) fn set(&mut self, slot: u32, value: Value) {
        let level = self.level;
        if self.bases.is_empty() {
            return;
        }
        if let Some(s) = self
            .base
            .checked_add(slot as usize)
            .and_then(|i| self.slots.get_mut(i))
        {
            *s = Slot { value, level };
        }
    }

    /// Opens the locals of a call: `n` slots, each holding `()` bound at `level`.
    pub(super) fn push_env(&mut self, n: u32, level: u32) {
        self.bases.push(self.base);
        self.base = self.slots.len();
        self.slots.resize(
            self.base + n as usize,
            Slot {
                value: Value::unit(),
                level,
            },
        );
    }

    /// Closes the current call's locals.
    pub(super) fn pop_env(&mut self) {
        if let Some(below) = self.bases.pop() {
            self.slots.truncate(self.base);
            self.base = below;
        }
    }

    /// The current call's slots.
    pub(super) fn env_slots(&self) -> &[Slot] {
        if self.bases.is_empty() {
            return &[];
        }
        self.slots.get(self.base..).unwrap_or(&[])
    }
}
