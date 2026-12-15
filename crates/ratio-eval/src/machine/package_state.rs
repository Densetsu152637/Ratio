//! Package `state`: loading, updating and storing it.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::control::StateOp;
use super::state::{K, Mode};
use super::types::fault;
use crate::builtins::CallArgs;
use crate::control::{Changed, Internal, StateSlot, digest};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::frame::{FrameKind, SeesItem};
use crate::labels::Labels;
use crate::ops::steps_for;
use crate::prepare::{PItemKind, Prepared};
use crate::value::Value;

impl Machine {
    /// Whether the frames allow a state write: the top frame, past `with` blocks, is an
    /// entry's own frame or a `fork` frame of one (chapter 06, `state`).
    pub(super) fn may_write_state(&self) -> bool {
        for (kind, context) in self.frames.kinds().into_iter().rev() {
            match kind {
                FrameKind::Block => {}
                FrameKind::Entry => return true,
                FrameKind::Harness if context == crate::frame::scope::Context::Fork => {}
                FrameKind::Harness => return false,
            }
        }
        false
    }

    pub(super) fn state_call(
        &mut self,
        which: Internal,
        args: Vec<Option<Value>>,
        type_args: &[u32],
        loc: Loc,
    ) {
        let Some(&item) = self.p.states.get(&self.package_of(loc)) else {
            return self.invalid("the package declares no `state`", Labels::NONE, loc);
        };
        let package = self.namespace_of(loc);
        if which != Internal::StateGet {
            // Writes: `sees.state`, outside concurrent branches, in an entry's frame.
            if !self.frames.top().ctx.scope.sees.has(SeesItem::State) {
                let e = raise(
                    &self.p,
                    Kind::Denied("sees"),
                    "this frame's `sees` lacks `state`",
                    Labels::NONE,
                    loc,
                );
                return self.fail(e);
            }
            if self.level > 0 {
                let mut e = raise(
                    &self.p,
                    Kind::Invalid,
                    "package state cannot be written inside a concurrent branch or `par_fold`'s step",
                    Labels::NONE,
                    loc,
                );
                // A program defect (chapter 03, branch restrictions).
                e.class = ErrClass::Fatal;
                return self.fail(e);
            }
            if !self.may_write_state() {
                let e = raise(
                    &self.p,
                    Kind::Denied("attenuation"),
                    "package state is written only in an entry's own frame or its `fork` frames",
                    Labels::NONE,
                    loc,
                );
                return self.fail(e);
            }
        }
        let ty = type_args.first().copied();
        match which {
            Internal::StateSet => {
                let v = args.into_iter().next().flatten().unwrap_or_default();
                match self.state_store(&package, v, ty.unwrap_or(0), loc) {
                    Ok(()) => self.mode = Mode::Ret(Value::unit()),
                    Err(e) => self.fail(e),
                }
            }
            Internal::StateGet => self.with_state(item, package, StateOp::Get, ty, loc),
            Internal::StateUpdate => {
                let f = args.into_iter().next().flatten().unwrap_or_default();
                let op = StateOp::Update {
                    f,
                    ty: ty.unwrap_or(0),
                };
                self.with_state(item, package, op, ty, loc);
            }
            _ => self.init_state(item, package, StateOp::Reset, loc),
        }
    }

    /// Runs `op` on the package's state, loading it first (from the session's store, or the
    /// initialiser) when the turn has not read it yet.
    pub(super) fn with_state(
        &mut self,
        item: u32,
        package: Arc<str>,
        op: StateOp,
        ty: Option<u32>,
        loc: Loc,
    ) {
        let current = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&package)
            .map(|s| s.value.clone());
        if let Some(v) = current {
            return self.state_op(&package, op, v, loc);
        }
        if let Some(ty) = ty
            && let Some(v) = self.state_from_store(&package, ty, loc)
        {
            self.shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    Arc::clone(&package),
                    StateSlot {
                        value: v.clone(),
                        changed: Changed::No,
                    },
                );
            return self.state_op(&package, op, v, loc);
        }
        self.init_state(item, package, op, loc);
    }

    /// The stored state of `package` at type `ty`: as stored when its type digest is `ty`'s;
    /// decoded at `ty` when it is not but `ty` holds no trusted text; otherwise (or when it no
    /// longer decodes) none, with a notice, so the initialiser is used.
    pub(super) fn state_from_store(&mut self, package: &str, ty: u32, loc: Loc) -> Option<Value> {
        let store = self.shared.store.clone()?;
        let r = store.state_get(package)?;
        let text = r.value?;
        let want = digest::digest(&self.p, ty).map(|d| crate::tape::hex(&d));
        let same = want.as_deref() == Some(r.ty.as_str());
        if !same && digest::holds_trusted_text(&self.p, ty) {
            self.shared.notice(format!(
                "the state of `{package}` was stored at another type and holds trusted text: \
                 it is reset to its initialiser"
            ));
            return None;
        }
        if self.charge(steps_for(text.len() as u64), loc).is_err() {
            return None;
        }
        if let Ok(v) = self.decode_stored(&text, ty, loc) {
            Some(v)
        } else {
            self.shared.notice(format!(
                "the stored state of `{package}` does not decode at its type: it is reset to \
                 its initialiser"
            ));
            None
        }
    }

    /// Evaluates the package's `state` initialiser, then runs `op` on it.
    pub(super) fn init_state(&mut self, item: u32, package: Arc<str>, op: StateOp, loc: Loc) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let Some(PItemKind::State { node, slots }) = p.items.get(item as usize).map(|i| &i.kind)
        else {
            return self.invalid("the package's `state` is missing", Labels::NONE, loc);
        };
        self.push_env(*slots, 0);
        self.ctl.push(K::StateInit {
            package,
            op: Box::new(op),
            loc,
        });
        self.mode = Mode::Eval(*node);
    }

    /// The initialiser's value (from `ret`).
    pub(super) fn state_initialised(
        &mut self,
        package: &Arc<str>,
        op: StateOp,
        v: Value,
        loc: Loc,
    ) {
        self.pop_env();
        let reset = matches!(op, StateOp::Reset);
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                Arc::clone(package),
                StateSlot {
                    value: v.clone(),
                    changed: if reset { Changed::Reset } else { Changed::No },
                },
            );
        self.state_op(package, op, v, loc);
    }

    pub(super) fn state_op(&mut self, package: &Arc<str>, op: StateOp, current: Value, loc: Loc) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        match op {
            StateOp::Get => self.deliver_hit(current, loc),
            StateOp::Reset => self.mode = Mode::Ret(Value::unit()),
            StateOp::Update { f, ty } => {
                self.ctl.push(K::StateUpdate {
                    package: Arc::clone(package),
                    ty,
                    loc,
                });
                self.invoke(p, &f, CallArgs::one(current), &[], loc);
            }
        }
    }

    /// `state.update`'s function returned the new value (from `ret`).
    pub(super) fn state_updated(&mut self, package: &Arc<str>, ty: u32, v: Value, loc: Loc) {
        match self.state_store(package, v.clone(), ty, loc) {
            Ok(()) => self.deliver_hit(v, loc),
            Err(e) => self.fail(e),
        }
    }

    /// Replaces the package's state with `v` of type `ty`, refusing more than 64 KiB of JSON.
    pub(super) fn state_store(
        &mut self,
        package: &Arc<str>,
        v: Value,
        ty: u32,
        loc: Loc,
    ) -> Result<(), RtError> {
        self.charge(steps_for(v.weight()), loc)?;
        let j = crate::json::encode(&self.p, &self.heap, &v, ty, &[], 0)
            .map_err(|f| fault(&self.p, f, v.quick(), loc))?;
        let mut text = String::new();
        crate::json::write(&self.p, &j, &mut text);
        // A number weighs 1 and may write 24 bytes: what was written is paid for too.
        self.charge(steps_for(text.len() as u64), loc)?;
        if text.len() > crate::control::store::MAX_STATE_BYTES {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "package state is at most 64 KiB of JSON",
                v.quick(),
                loc,
            ));
        }
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                Arc::clone(package),
                StateSlot {
                    value: v,
                    changed: Changed::Set(ty),
                },
            );
        Ok(())
    }

    // ---- par_fold ----
}
