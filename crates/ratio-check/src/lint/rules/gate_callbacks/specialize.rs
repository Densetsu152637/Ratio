//! Isolated callback walks with call-specific gate inputs.

use ratio_syntax::ast::{Expr, ExprKind, ItemKind};

use crate::check::Checker;
use crate::lint::{MAX_ROUNDS, St};
use crate::stated::Flow;
use crate::tables::{ItemRef, LocalId, Origin};

use super::{GateInput, GateMemo, MAX_GATE_CAPTURE_BYTES};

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
    ) -> Option<Flow> {
        if !st.closure_flow.contains_key(&key) {
            return None;
        }
        let Some(param) = input.param else {
            return Some(Self::cb_closure_result(st, key));
        };
        if !input.clean_counter
            && st.cb_params.get(&key).and_then(|params| params.first()) == Some(&param)
        {
            return Some(Self::cb_closure_result(st, key));
        }
        let cache_key = (key, input);
        if let Some(known) = memo.closures.get(&cache_key) {
            return Some(*known);
        }
        let body = body?;
        memo.walk()?;
        let mut scratch = gate_state(st, key);
        scratch.cb_known.insert(key);
        scratch.cb_params.insert(key, vec![param]);
        if input.clean_counter
            && let Some(local) = self.round_param(st, body)
        {
            scratch.gate_round_records.insert(local);
        }
        let flow = settle_gate(&mut scratch, memo, |scratch| {
            self.ex(scratch, body);
            Self::cb_closure_result(scratch, key)
        })?;
        memo.closures.insert(cache_key, flow);
        Some(flow)
    }

    /// Gives a named stopping function the same field-sensitive round input as a closure.
    pub(super) fn gate_declared_result(
        &self,
        st: &St<'_>,
        item: ItemRef,
        input: GateInput,
        ordinary: Flow,
        memo: &mut GateMemo,
    ) -> Option<Flow> {
        let Origin::Module(module) = item.origin else {
            return Some(ordinary);
        };
        let declaration = self.item(item);
        let ItemKind::Fn(decl) = &declaration.kind else {
            return Some(ordinary);
        };
        let [param] = decl.params.as_slice() else {
            return Some(ordinary);
        };
        let cache_key = (item, input);
        if let Some(known) = memo.declarations.get(&cache_key) {
            return Some(*known);
        }
        if declaration.span.end.saturating_sub(declaration.span.start) > MAX_GATE_CAPTURE_BYTES {
            return None;
        }
        let (s, q) = input.param?;
        memo.walk()?;
        let mut scratch = St::new(
            module,
            st.results,
            st.module_bindings,
            st.global,
            st.global.packages[module.0],
        );
        let local = self.pattern_local(&scratch, param.name.span)?;
        scratch.add_local(local, s, q);
        scratch.gate_round_records.insert(local);
        let flow = settle_gate(&mut scratch, memo, |scratch| {
            scratch.returned.push(Flow::CLEAN);
            let body = self.lint_body(scratch, &decl.body, decl.where_.as_ref());
            let ret = scratch.returned.pop().unwrap_or(Flow::ALL);
            body | ret
        })?;
        memo.declarations.insert(cache_key, flow);
        Some(flow)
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

/// The first walk was charged before constructing scratch state.
fn settle_gate(
    scratch: &mut St<'_>,
    memo: &mut GateMemo,
    mut walk: impl FnMut(&mut St<'_>) -> Flow,
) -> Option<Flow> {
    for round in 0..MAX_ROUNDS {
        if round != 0 {
            memo.walk()?;
        }
        scratch.changed_s = false;
        let flow = walk(scratch);
        if !scratch.changed_s {
            return Some(flow);
        }
    }
    None
}

fn gate_state<'a>(parent: &St<'a>, (start, end): (usize, usize)) -> St<'a> {
    let mut scratch = St::new(
        parent.module,
        parent.results,
        parent.module_bindings,
        parent.global,
        parent.package,
    );
    scratch.stated.clone_from(&parent.stated);
    scratch.derived.clone_from(&parent.derived);
    scratch.exempt.clone_from(&parent.exempt);
    scratch.reassigned.clone_from(&parent.reassigned);
    scratch.clean_fields.clone_from(&parent.clean_fields);
    scratch.fn_flow.clone_from(&parent.fn_flow);
    scratch.fn_locals.clone_from(&parent.fn_locals);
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
