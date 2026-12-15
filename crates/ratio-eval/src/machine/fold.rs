//! `par_fold`: the fold state a join carries and its step machine.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::control::{record, variant};
use super::state::{K, Mode};
use super::types::fault;
use crate::error::RtError;
use crate::fork::Joined;
use crate::labels::Labels;
use crate::prepare::{NodeId, Prepared};
use crate::value::Value;

impl Machine {
    pub(super) fn par_fold(&mut self, node: NodeId, args: &[Option<Value>], loc: Loc) {
        let arg = |i: usize| args.get(i).cloned().flatten();
        let xs = arg(0).unwrap_or_default();
        let Some(items) = xs.elements() else {
            return self.invalid("`par_fold` takes a list", xs.labels, loc);
        };
        let f = arg(1).unwrap_or_default();
        let init = arg(2).unwrap_or_default();
        let step = arg(3).unwrap_or_default();
        let limit = match super::fork::branch_limit(arg(4)) {
            Ok(l) => l.or(Some(4)),
            Err(l) => return self.invalid("`limit` must be at least 1", l, loc),
        };
        let mut own = xs.labels;
        let completion = match arg(5) {
            None => false,
            Some(o) => {
                own |= o.labels;
                match variant(self, &o).map(|(_, n, _)| n).as_deref() {
                    Some("index") => false,
                    Some("completion") => true,
                    _ => return self.invalid("a malformed `FoldOrder`", o.labels, loc),
                }
            }
        };
        let items: Vec<Value> = items.into_iter().map(|x| x.with_labels(own)).collect();
        if items.is_empty() {
            return match self.folded(init, 0, false, own) {
                Ok(v) => self.mode = Mode::Ret(v),
                Err(e) => self.fail(e),
            };
        }
        self.fork_fold(node, f, items, limit, own, loc, init, step, completion);
    }

    /// `Folded { value, delivered, stopped }`, with the labels of what shaped it.
    pub(crate) fn folded(
        &self,
        acc: Value,
        delivered: u32,
        stopped: bool,
        own: Labels,
    ) -> Result<Value, RtError> {
        record(
            &self.heap,
            vec![
                ("value", acc),
                (
                    "delivered",
                    Value::int(i64::from(delivered)).with_labels(own),
                ),
                ("stopped", Value::bool(stopped).with_labels(own)),
            ],
        )
        .map_err(|f| fault(&self.p, f, own, Loc::default()))
    }

    /// A `par_fold`'s step machine: the caller's frames with the `.fold` element on the top
    /// frame's branch path, the same program, heap and limits, a level more (the branch
    /// restrictions hold in `step`), and its own step count. It runs `step` once per outcome
    /// ([`Machine::fold_call`]).
    #[must_use]
    pub(crate) fn spawn_step(&self) -> Option<Machine> {
        let Some(K::Join(fs)) = self.ctl.last() else {
            return None;
        };
        fs.fold.as_ref()?;
        let mut m = self.spawn_with(self.frames.child(
            fs.info.site,
            fs.info.occurrence,
            crate::frame::stack::FOLD,
        ));
        m.ctl.clear();
        m.credit.reset();
        Some(m)
    }

    /// The construct's `step` function, from the fold this machine waits for.
    pub(crate) fn fold_step(&self) -> Option<Value> {
        match self.ctl.last() {
            Some(K::Join(fs)) => fs.fold.as_ref().map(|f| f.step.clone()),
            _ => None,
        }
    }

    /// The construct's initial accumulator.
    pub(crate) fn fold_init(&self) -> Option<Value> {
        match self.ctl.last() {
            Some(K::Join(fs)) => fs.fold.as_ref().map(|f| f.init.clone()),
            _ => None,
        }
    }

    /// Calls `step(acc, index, outcome)` in this step machine; its result is the machine's
    /// next outcome (`Suspend::Done`).
    pub(crate) fn fold_call(
        &mut self,
        step: &Value,
        acc: Value,
        index: u32,
        outcome: Result<Value, RtError>,
        loc: Loc,
    ) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        self.outcome = None;
        self.ctl.clear();
        self.credit.reset();
        self.ctl.push(K::BranchRoot);
        // Conversations made in one call of `step` are its own, not the next call's.
        self.convs.clear();
        let (ok, v) = match outcome {
            Ok(v) => (true, v),
            Err(e) => (false, e.value),
        };
        match crate::builtins::result_variant(&self.p, &self.heap, ok, v, loc) {
            Ok(r) => {
                let args = vec![Some(acc), Some(Value::int(i64::from(index))), Some(r)];
                self.invoke(p, step, args.into(), &[], loc);
            }
            Err(e) => self.fail(e),
        }
    }

    /// The `Fold` a call of `step` returned: whether it is `Stop`, its accumulator, and the
    /// labels of the variant (which decided whether the fold stopped).
    pub(crate) fn read_fold(&self, v: &Value) -> Option<(bool, Value, Labels)> {
        let (e, name, payload) = variant(self, v)?;
        if e != "Fold" {
            return None;
        }
        let acc = payload?.field("acc")?.with_labels(v.labels);
        Some((name == "Stop", acc, v.labels))
    }

    /// Answers a `par_fold` this machine waits for.
    pub(crate) fn join_fold(&mut self, r: Result<(Value, u32, bool, Labels), RtError>, steps: u64) {
        let own = match self.ctl.last() {
            Some(K::Join(fs)) => fs.own,
            _ => Labels::NONE,
        };
        let joined = match r.and_then(|(acc, delivered, stopped, labels)| {
            self.folded(acc, delivered, stopped, own | labels)
        }) {
            Ok(v) => Joined::Won(v),
            Err(e) => Joined::Failed(e),
        };
        self.join(joined, steps);
    }

    /// Shares `shared` with every machine of the evaluation (set before the first `run`).
    pub(crate) fn set_shared(&mut self, shared: Arc<crate::control::Shared>) {
        self.shared = shared;
    }

    pub(crate) fn shared(&self) -> &Arc<crate::control::Shared> {
        &self.shared
    }
}

/// The fold a `par_fold` construct carries for its step machine.
#[derive(Debug)]
pub(crate) struct FoldState {
    pub step: Value,
    pub init: Value,
}
