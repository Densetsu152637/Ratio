//! Isolated callback walks with call-specific gate inputs.

use ratio_syntax::ast::{Expr, ExprKind};

use crate::check::Checker;
use crate::lint::{MAX_ROUNDS, St};
use crate::stated::Flow;
use crate::tables::LocalId;

use super::{GateInput, GateMemo};

impl Checker<'_> {
    /// Inline callbacks normally already have their actual parameters. For a closure reached
    /// through an alias, recompute its existing summary rules with the gate's own input.
    pub(super) fn gate_closure_result(
        &self,
        st: &St<'_>,
        key: (usize, usize),
        body: Option<&Expr>,
        input: GateInput,
        memo: &mut GateMemo,
    ) -> Flow {
        if !st.closure_flow.contains_key(&key) {
            return Flow::stated(false);
        }
        let Some(param) = input.param else {
            return Self::cb_closure_result(st, key);
        };
        if input.counter.is_none()
            && st.cb_params.get(&key).and_then(|params| params.first()) == Some(&param)
        {
            return Self::cb_closure_result(st, key);
        }
        let cache_key = (key, input);
        if let Some(known) = memo.closures.get(&cache_key) {
            return *known;
        }
        let Some(body) = body.filter(|_| !st.unsettled && memo.walks_left > 0) else {
            return Flow::stated(false);
        };
        let mut scratch = gate_state(st, key);
        scratch.cb_known.insert(key);
        scratch.cb_params.insert(key, vec![param]);
        if let Some((s, q)) = input.counter
            && let Some(local) = self.round_param(st, body)
        {
            scratch.gate_round_counter = Some((local, Flow { d: false, s, q }));
        }
        let flow = self.walk_gate_closure(&mut scratch, body, key, &mut memo.walks_left);
        memo.closures.insert(cache_key, flow);
        flow
    }

    fn walk_gate_closure(
        &self,
        scratch: &mut St<'_>,
        body: &Expr,
        key: (usize, usize),
        walks_left: &mut usize,
    ) -> Flow {
        for _ in 0..MAX_ROUNDS {
            if *walks_left == 0 {
                break;
            }
            *walks_left -= 1;
            scratch.changed_s = false;
            self.ex(scratch, body);
            if !scratch.changed_s {
                return Self::cb_closure_result(scratch, key);
            }
        }
        Flow::stated(false)
    }

    fn round_param(&self, st: &St<'_>, body: &Expr) -> Option<LocalId> {
        let span = match &body.kind {
            ExprKind::Closure { params, .. } => params.first()?.pattern.span,
            ExprKind::FnExpr { params, .. } => params.first()?.name.span,
            ExprKind::Implicit { hole, .. } => *hole,
            _ => return None,
        };
        self.pattern_local(st, span)
    }
}

fn gate_state<'a>(parent: &St<'a>, (start, end): (usize, usize)) -> St<'a> {
    let mut scratch = St::new(
        parent.module,
        parent.results,
        parent.binds,
        parent.global,
        parent.package,
    );
    scratch.stated = parent.stated.clone();
    scratch.derived = parent.derived.clone();
    scratch.exempt = parent.exempt.clone();
    scratch.reassigned = parent.reassigned.clone();
    scratch.clean_fields = parent.clean_fields.clone();
    scratch.fn_flow = parent.fn_flow.clone();
    scratch.fn_locals = parent.fn_locals.clone();
    let first = parent.binds.partition_point(|(at, _, _)| *at < start);
    for (at, to, local) in &parent.binds[first..] {
        if *at >= end {
            break;
        }
        if *to <= end {
            // The main walk used conservative callback inputs for these bindings.
            scratch.stated.remove(local);
            scratch.derived.remove(local);
            scratch.fn_flow.remove(local);
            scratch.fn_locals.remove(local);
        }
    }
    if let Some(choice) = parent.gate_definition_choices.get(&(start, end)) {
        scratch.sguards.push(*choice);
    }
    scratch
}
