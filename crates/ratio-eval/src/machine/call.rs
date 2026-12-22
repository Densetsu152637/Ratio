//! Entering functions and closures: binding parameters, starting bodies, invoking values.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::{K, Mode, Opening};
use crate::builtins::{BUILTINS, CallArgs};
use crate::error::{Kind, raise};
use crate::frame::{FrameKind, SeesItem};
use crate::labels::Labels;
use crate::prepare::{FuncKind, PItemKind, Prepared};
use crate::value::{Repr, Value};

impl Machine {
    // ---- calls ----

    /// Enters function `func` with its arguments (`None` for a default).
    pub(super) fn enter(
        &mut self,
        p: &Prepared,
        func: u32,
        args: CallArgs,
        captured: &[(u32, Value)],
        loc: Loc,
    ) {
        self.enter_as(p, func, args, captured, loc, FrameKind::Harness);
    }

    /// Enters `func`; a harness opens a frame of `kind` once its parameters are bound.
    pub(super) fn enter_as(
        &mut self,
        p: &Prepared,
        func: u32,
        mut args: CallArgs,
        captured: &[(u32, Value)],
        loc: Loc,
        kind: FrameKind,
    ) {
        let overrides = self.pending_override.take();
        let f = &p.funcs[func as usize];
        if self.depth >= self.limits.call_depth {
            let e = raise(
                p,
                Kind::Budget("call_depth"),
                "the call depth limit was reached",
                Labels::NONE,
                loc,
            );
            self.fail(e);
            return;
        }
        let turn = if kind == FrameKind::Entry
            && crate::args::is_turn_entry(p, func)
            && let Some(Some(arg)) = args.first_mut()
        {
            match crate::args::hidden_turn_attachments(&self.heap, arg) {
                Ok(Some(hidden)) => {
                    let original = std::mem::replace(arg, hidden);
                    self.frame()
                        .scope
                        .sees
                        .has(SeesItem::Attachments)
                        .then_some(original)
                }
                Ok(None) => None,
                Err(err) => return self.fault_at(err, arg.labels(), loc),
            }
        } else {
            None
        };
        self.depth += 1;
        self.push_env(f.slots, self.level);
        for (s, v) in captured {
            if let Some(slot) = self.slots.get_mut(self.base + *s as usize) {
                slot.value = v.clone();
            }
        }
        self.ctl.push(K::CallRet);
        if f.kind == FuncKind::Harness {
            // From here until the frame opens, the defaults and the declared configuration
            // run: effect-free (the checker refuses effects there), and refused at run time
            // too (`opening`).
            self.opening = self.opening.saturating_add(1);
            self.ctl.push(K::Open(Box::new(Opening {
                func,
                kind,
                loc,
                site: self.site_hint,
                overrides,
                turn,
            })));
        }
        self.bind_params(p, func, 0, args, loc);
    }

    /// Binds parameters from `next` on, evaluating defaults as needed, then runs the body.
    pub(super) fn bind_params(
        &mut self,
        p: &Prepared,
        func: u32,
        mut next: u32,
        mut args: CallArgs,
        loc: Loc,
    ) {
        let f = &p.funcs[func as usize];
        while let Some((pat, default)) = f.params.get(next as usize) {
            if let Some(v) = args.get_mut(next as usize).and_then(Option::take) {
                match self.matches(p, *pat, &v, loc) {
                    Ok(true) => next += 1,
                    Ok(false) => {
                        return self.invalid(
                            "an argument does not match its parameter",
                            v.labels,
                            loc,
                        );
                    }
                    Err(e) => return self.fail(e),
                }
            } else {
                let Some(d) = default else {
                    return self.invalid("a call without a required argument", Labels::NONE, loc);
                };
                self.ctl.push(K::Entry { func, next, args });
                self.mode = Mode::Eval(*d);
                return;
            }
        }
        self.start_body(p, func);
    }

    /// Runs `func`'s body; a harness first evaluates its declared configuration (with the
    /// parameters bound) and opens its frame.
    fn start_body(&mut self, p: &Prepared, func: u32) {
        let f = &p.funcs[func as usize];
        if f.kind != FuncKind::Harness {
            self.mode = Mode::Eval(f.body);
            return;
        }
        if let Some(c) = f.config {
            // `K::Open` stays on the stack and receives the configuration.
            self.mode = Mode::Eval(c);
            return;
        }
        match self.ctl.pop() {
            Some(K::Open(o)) => {
                self.opening = self.opening.saturating_sub(1);
                self.open_harness(p, &o, None);
            }
            _ => self.invalid(
                "a harness call lost its frame",
                Labels::NONE,
                Loc::default(),
            ),
        }
    }

    /// Calls a function value with its arguments in parameter order.
    pub(super) fn invoke(
        &mut self,
        p: &Prepared,
        f: &Value,
        args: CallArgs,
        type_args: &[u32],
        loc: Loc,
    ) {
        if !f.labels.is_empty() {
            self.ctl.push(K::AddLabels(f.labels));
        }
        match &f.repr {
            Repr::Item(i) => match self.p.items.get(*i as usize).map(|it| &it.kind) {
                Some(PItemKind::Func(func)) => {
                    let func = *func;
                    self.enter(p, func, args, &[], loc);
                }
                Some(PItemKind::Slot { selected, .. }) => {
                    self.enter_slot(p, *selected, args, loc);
                }
                _ => self.invalid("this item is not a function", Labels::NONE, loc),
            },
            Repr::Closure(c) => {
                self.enter(p, c.func, args, &c.captured, loc);
            }
            Repr::Builtin(b) => self.call_builtin(p, *b, &args, type_args, loc),
            Repr::Memo(_) => self.call_memo(p, f, args, loc),
            Repr::Native(n) => {
                let n = Arc::clone(n);
                self.call_native(p, &n, args, loc);
            }
            _ => self.invalid("this value is not a function", f.labels, loc),
        }
    }

    /// Enters the selected harness's ordinary child frame. The checker already types
    /// its result as untrusted; the evaluator's text representation is shared.
    pub(super) fn enter_slot(&mut self, p: &Prepared, selected: u32, args: CallArgs, loc: Loc) {
        let Some(PItemKind::Func(func)) = p.items.get(selected as usize).map(|item| &item.kind)
        else {
            return self.invalid(
                "a delegation slot has no selected harness",
                Labels::NONE,
                loc,
            );
        };
        self.enter(p, *func, args, &[], loc);
    }

    pub(super) fn call_builtin(
        &mut self,
        p: &Prepared,
        b: u16,
        args: &[Option<Value>],
        type_args: &[u32],
        loc: Loc,
    ) {
        // Overrides apply to harness calls only; none may wait for a later call.
        self.pending_override = None;
        let Some(builtin) = BUILTINS.get(b as usize).copied() else {
            return self.invalid("an unknown built-in", Labels::NONE, loc);
        };
        if let Some(paid) = self.pay_builtin(builtin, args, loc) {
            self.run_builtin(p, builtin, args, type_args, loc, paid);
        }
    }
}
