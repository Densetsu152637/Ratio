//! Loops, branches, short-circuit operators and match arms.

use ratio_ir::Loc;

use super::Machine;
use super::helpers::{Pair, Short, arm_of, pair_pattern};
use super::state::{Iter, K, Mode, Phase};
use crate::error::{Class as ErrClass, RtError};
use crate::labels::Labels;
use crate::prepare::{NodeId, PKind, PatId, Prepared};
use crate::value::Value;

impl Machine {
    /// The next iteration of the loop on top of the stack.
    pub(super) fn loop_next(&mut self, p: &Prepared, loc: Loc) {
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        let Some(K::Loop { node, iter, phase }) = self.ctl.last_mut() else {
            return;
        };
        let node = *node;
        let pn = p.node(node);
        let item = match iter {
            Iter::List(c, labels) => c.next().map(|v| v.with_labels(*labels)),
            Iter::Map(c, labels) => {
                let labels = *labels;
                match c.next() {
                    Some((k, v)) => {
                        let (k, v) = (k.with_labels(labels), v.with_labels(labels));
                        if let Some(pair) = pair_pattern(p, pn)
                            && crate::value::Meta::of([&k, &v]).check().is_ok()
                        {
                            return self.bind_pair(p, pair, &k, &v, labels, loc);
                        }
                        match Value::new_tuple(&self.heap, vec![k, v]) {
                            Ok(t) => Some(t),
                            Err(f) => return self.fault_at(f, labels, loc),
                        }
                    }
                    None => None,
                }
            }
            Iter::Range { next, end, labels } => {
                if *next < *end {
                    let v = i64::try_from(*next).unwrap_or(i64::MAX);
                    *next += 1;
                    Some(Value::int(v).with_labels(*labels))
                } else {
                    None
                }
            }
            Iter::Repeat(left) => {
                if *left > 0 {
                    *left -= 1;
                    Some(Value::unit())
                } else {
                    None
                }
            }
            Iter::Forever => Some(Value::unit()),
            Iter::While(_) => {
                *phase = Phase::Cond;
                let cond = match &pn.kind {
                    PKind::While(c, _) => *c,
                    PKind::WhileLet { value, .. } => *value,
                    _ => return,
                };
                self.mode = Mode::Eval(cond);
                return;
            }
        };
        let Some(item) = item else {
            self.ctl.pop();
            self.mode = Mode::Ret(Value::unit());
            return;
        };
        match &pn.kind {
            PKind::For(pat, _, body) => match self.matches(p, *pat, &item, loc) {
                Ok(true) => self.mode = Mode::Eval(*body),
                Ok(false) => self.invalid("a `for` pattern did not match", item.labels, loc),
                Err(e) => self.fail(e),
            },
            PKind::Repeat(_, body) | PKind::Loop(body) => self.mode = Mode::Eval(*body),
            _ => self.invalid("a loop frame on something else", Labels::NONE, loc),
        }
    }

    /// Binds a map entry to a `for` loop's pattern of two bindings or `_` without building the
    /// tuple the walk would build to destructure: the tuple's heap is charged from the
    /// frame credit while the pattern is tested, then the tuple pattern's step and each part's
    /// ([`Machine::test`], as [`Machine::matches`] would), each part carrying the map's own
    /// labels, as the tuple's elements do.
    pub(super) fn bind_pair(
        &mut self,
        p: &Prepared,
        pair: Pair,
        k: &Value,
        v: &Value,
        labels: Labels,
        loc: Loc,
    ) {
        self.fast_count += 1;
        let tuple = crate::heap::cost::AGG + 2 * crate::heap::cost::SLOT;
        if let Err(f) = self.credit.take(&self.heap, tuple) {
            return self.fault_at(f, labels, loc);
        }
        let mut seen = Labels::NONE;
        let bound = self
            .charge(1, loc)
            .and_then(|()| self.test(p, pair.key, k, loc, &mut seen))
            .and_then(|_| self.test(p, pair.value, v, loc, &mut seen));
        self.credit.give(tuple);
        match bound {
            Ok(_) => self.mode = Mode::Eval(pair.body),
            Err(e) => self.fail(e),
        }
    }

    /// The left side `v` of an `and`, `or` or `??` has returned: it is the value, or the right
    /// side `b` is evaluated and gets its labels (which side was taken depends on it).
    pub(super) fn short(&mut self, short: Short, b: NodeId, v: Value) {
        if short.decides(&v) {
            self.mode = Mode::Ret(v);
        } else {
            self.ctl.push(K::AddLabels(v.labels));
            self.mode = Mode::Eval(b);
        }
    }

    /// Evaluates the branch `body`, whose value gets `labels`: what decided that it was taken
    /// (chapter 03, "What the guarantee covers"). With no labels, no frame is pushed.
    pub(super) fn branch(&mut self, body: NodeId, labels: Labels) {
        if !labels.is_empty() {
            self.ctl.push(K::AddLabels(labels));
        }
        self.mode = Mode::Eval(body);
    }

    /// Tests the pattern of an `if let` or `while let`, adding the examined labels to `seen`.
    /// With `unwrap`, the scrutinee is an option, and whether it is present is examined first.
    pub(super) fn test_let(
        &mut self,
        p: &Prepared,
        pat: PatId,
        unwrap: bool,
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        if unwrap {
            *seen |= v.labels;
            if v.is_none() {
                return Ok(false);
            }
        }
        self.test(p, pat, v, loc, seen)
    }

    /// Tries arms from `arm` on, for a `match` or a `catch`; `seen` holds the labels the arms
    /// already tried examined and the guards they evaluated, which the chosen arm's value
    /// carries (chapter 03).
    pub(super) fn match_arm(
        &mut self,
        p: &Prepared,
        node: NodeId,
        value: Value,
        mut arm: u32,
        catch: bool,
        mut seen: Labels,
    ) {
        let loc = p.node(node).loc;
        loop {
            let Some(a) = arm_of(p, node, arm, catch) else {
                if catch {
                    // No arm caught it: it propagates.
                    let e = RtError {
                        value,
                        class: ErrClass::Catchable,
                        scope: 0,
                    };
                    return self.fail(e);
                }
                return self.invalid("no `match` arm matched", value.labels, loc);
            };
            match self.test(p, a.pat, &value, loc, &mut seen) {
                Ok(true) => {
                    if let Some(g) = a.guard {
                        self.ctl.push(K::Guard {
                            node,
                            value,
                            arm,
                            catch,
                            seen,
                        });
                        self.mode = Mode::Eval(g);
                    } else {
                        self.branch(a.body, seen);
                    }
                    return;
                }
                Ok(false) => arm += 1,
                Err(e) => return self.fail(e),
            }
        }
    }
}
