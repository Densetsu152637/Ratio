//! Building the value of a node from its gathered children (the node-kind dispatch).

#[cfg(all(test, feature = "r6-token-pilot"))]
mod checked_token;

use std::sync::Arc;

use ratio_ir::{ArgFrom, BinOp, Loc};

use super::Machine;
use super::fork::control;
use super::helpers::{arrange, field_value, unary_value};
use super::state::{K, Mode, Signal};
use super::types::fault;
use crate::builtins::{Class, Resume};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::frame::SeesItem;
use crate::labels::Labels;
use crate::ops;
use crate::ops::steps_for;
use crate::plist::List;
use crate::pmap::Map;
use crate::prepare::{NodeId, PCallee, PKind, PPart, Prepared};
use crate::value::Layout;
use crate::value::{Fault, Repr, Value};

struct EffectFinish<'a> {
    node: NodeId,
    vals: Vec<Value>,
    name: &'a Arc<str>,
    order: &'a [ArgFrom],
    type_args: &'a [u32],
    trusted_prompt_result: bool,
}

impl Machine {
    /// A binary operator on two values, with its charges beyond the node's step.
    pub(super) fn binary(
        &mut self,
        p: &Prepared,
        op: BinOp,
        a: &Value,
        b: &Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        let labels = a.labels | b.labels;
        let deep = a.quick() | b.quick();
        let err = |m: &str, l: Labels| raise(p, Kind::Invalid, m, l, loc);
        match op {
            BinOp::Eq | BinOp::Ne => {
                if !(ops::is_scalar(a) && ops::is_scalar(b)) {
                    self.charge(a.weight().saturating_add(b.weight()).div_ceil(64), loc)?;
                }
                let same = ops::eq(a, b);
                Ok(Value::bool(if op == BinOp::Eq { same } else { !same }).with_labels(deep))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                if !(ops::is_scalar(a) && ops::is_scalar(b)) {
                    self.charge(a.weight().saturating_add(b.weight()).div_ceil(64), loc)?;
                }
                ops::ordered(op, a, b)
                    .map(|r| Value::bool(r).with_labels(labels))
                    .ok_or_else(|| err("these values are not ordered", labels))
            }
            BinOp::In => {
                let found = match &b.repr {
                    Repr::List(l) => {
                        self.charge(steps_for(b.weight().saturating_add(a.weight())), loc)?;
                        let mut found = false;
                        l.for_each(&mut |x| found = found || ops::eq(x, a));
                        found
                    }
                    Repr::Map(m) => {
                        self.charge(ops::key_charge(m.len(), a), loc)?;
                        m.get_entry(a).is_some()
                    }
                    Repr::Range(r) => a.as_int().is_some_and(|x| ops::in_range(x, r)),
                    Repr::Str(s) => {
                        let part = a
                            .as_text()
                            .ok_or_else(|| err("`in` on text needs text", labels))?;
                        self.charge(steps_for(s.chars().saturating_add(ops::size(a))), loc)?;
                        s.as_str().contains(part)
                    }
                    _ => return Err(err("`in` needs a list, map, range or text", labels)),
                };
                Ok(Value::bool(found).with_labels(deep))
            }
            BinOp::Range | BinOp::RangeInclusive => match (a.as_int(), b.as_int()) {
                (Some(x), Some(y)) => {
                    Value::new_range(&self.heap, x, y, op == BinOp::RangeInclusive)
                        .map(|v| v.with_labels(labels))
                        .map_err(|f| fault(p, f, labels, loc))
                }
                _ => Err(err("a range needs two Ints", labels)),
            },
            BinOp::Add if matches!((&a.repr, &b.repr), (Repr::Str(_), Repr::Str(_))) => {
                let (x, y) = (a.as_text().unwrap_or(""), b.as_text().unwrap_or(""));
                let m = match (&a.repr, &b.repr) {
                    (Repr::Str(s), Repr::Str(t)) => s.chars().saturating_add(t.chars()),
                    _ => 0,
                };
                self.charge(steps_for(m), loc)?;
                if x.len() + y.len() > crate::value::MAX_STR_BYTES {
                    return Err(fault(
                        p,
                        Fault::TooLarge("a string longer than 16 MiB"),
                        labels,
                        loc,
                    ));
                }
                let mut s = String::with_capacity(x.len() + y.len());
                s.push_str(x);
                s.push_str(y);
                Value::new_text(&self.heap, s)
                    .map(|v| v.with_labels(labels))
                    .map_err(|f| fault(p, f, labels, loc))
            }
            BinOp::Add if matches!((&a.repr, &b.repr), (Repr::List(_), Repr::List(_))) => {
                let (Repr::List(x), Repr::List(y)) = (&a.repr, &b.repr) else {
                    return Err(err("list `+`", labels));
                };
                self.charge(
                    steps_for(ops::log_work(x.len().saturating_add(y.len()))),
                    loc,
                )?;
                x.concat(&self.heap, y)
                    .map(|l| Value::new_list(l).with_labels(labels))
                    .map_err(|f| fault(p, f, labels, loc))
            }
            _ => ops::arith(op, a, b)
                .map(|v| v.with_labels(labels))
                .map_err(|e| err(&e.message(op), labels)),
        }
    }

    /// Builds the value of a node from its gathered children.
    pub(super) fn finish(&mut self, p: &Prepared, node: NodeId, vals: Vec<Value>) {
        let n = p.node(node);
        let loc = n.loc;
        match &n.kind {
            PKind::Concat(_) => self.finish_concat(p, loc, &vals),
            PKind::Show(_, spec) => self.finish_show(p, loc, vals, spec.as_deref()),
            PKind::Tuple(_) => self.finished({
                Value::new_tuple(&self.heap, vals).map_err(|f| fault(p, f, Labels::NONE, loc))
            }),
            PKind::List(items) => self.finish_list(p, loc, vals, items),
            PKind::Record { layout, parts } => self.finish_record(p, loc, vals, layout, parts),
            PKind::Map(entries) => self.finish_map(p, loc, vals, entries),
            PKind::Variant { enum_, index, .. } => {
                self.finish_variant(p, loc, vals, *enum_, *index);
            }
            PKind::Unary(op, _) => self.finished({
                unary_value(p, *op, &vals.into_iter().next().unwrap_or_default(), loc)
            }),
            PKind::Binary(op, _, _) => self.finish_binary(p, node, loc, vals, *op),
            PKind::Index(_, _) => self.finish_index(loc, vals),
            PKind::Field(_, name) => self.finished({
                field_value(p, &vals.into_iter().next().unwrap_or_default(), name, loc)
            }),
            PKind::Is(_, e, i) => self.finish_is(vals, *e, *i),
            PKind::Raise(_) => self.finish_raise(vals),
            PKind::Return(_) => self.finish_return(vals),
            PKind::Break(_) => self.finish_break(vals),
            PKind::Par(_) => self.finished({
                Value::new_tuple(&self.heap, vals).map_err(|f| fault(p, f, Labels::NONE, loc))
            }),
            PKind::ToolSet(_) => self.finished(Ok(vals.into_iter().next().unwrap_or_default())),
            PKind::Call {
                callee,
                order,
                config,
                ..
            } => self.finish_call(p, node, vals, callee, order, *config),
            PKind::Effect {
                name,
                order,
                type_args,
                trusted_prompt_result,
                ..
            } => self.finish_effect(
                p,
                EffectFinish {
                    node,
                    vals,
                    name,
                    order,
                    type_args,
                    trusted_prompt_result: *trusted_prompt_result,
                },
            ),
            _ => self.finished(Err(raise(
                p,
                Kind::Invalid,
                "a node the evaluator cannot finish",
                Labels::NONE,
                loc,
            ))),
        }
    }

    /// Completes a node: its value returns to the frame below, an error is raised.
    fn finished(&mut self, result: Result<Value, RtError>) {
        match result {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(e) => self.fail(e),
        }
    }

    /// The `Concat` arm of [`Machine::finish`].
    fn finish_concat(&mut self, p: &Prepared, loc: Loc, vals: &Vec<Value>) {
        let result: Result<Value, RtError> = {
            let m: u64 = vals.iter().map(ops::size).sum();
            if let Err(e) = self.charge(steps_for(m), loc) {
                return self.fail(e);
            }
            let labels = vals.iter().fold(Labels::NONE, |l, v| l | v.labels);
            let bytes: usize = vals.iter().map(|v| v.as_text().map_or(0, str::len)).sum();
            if bytes > crate::value::MAX_STR_BYTES {
                return self.fault_at(Fault::TooLarge("a string longer than 16 MiB"), labels, loc);
            }
            let mut s = String::with_capacity(bytes);
            for v in vals {
                s.push_str(v.as_text().unwrap_or(""));
            }
            Value::new_text(&self.heap, s)
                .map(|v| v.with_labels(labels))
                .map_err(|f| fault(p, f, labels, loc))
        };
        self.finished(result);
    }

    /// The `Show` arm of [`Machine::finish`].
    fn finish_show(&mut self, p: &Prepared, loc: Loc, vals: Vec<Value>, spec: Option<&str>) {
        let result: Result<Value, RtError> = {
            let v = vals.into_iter().next().unwrap_or_default();
            let n_in = v.weight();
            if let Err(e) = self.charge(steps_for(n_in), loc) {
                return self.fail(e);
            }
            let text = match spec {
                Some(spec) => ops::format(p, &v, spec),
                None => Ok(ops::show(p, &v)),
            };
            match text {
                Ok(t) => {
                    if let Err(e) = self.charge_output(n_in, t.chars().count() as u64, loc) {
                        return self.fail(e);
                    }
                    Value::new_text(&self.heap, t)
                        .map(|x| x.with_labels(v.quick()))
                        .map_err(|f| fault(p, f, v.quick(), loc))
                }
                Err(m) => Err(raise(p, Kind::Invalid, &m, Labels::NONE, loc)),
            }
        };
        self.finished(result);
    }

    /// The `List` arm of [`Machine::finish`].
    fn finish_list(&mut self, p: &Prepared, loc: Loc, vals: Vec<Value>, items: &[(bool, NodeId)]) {
        let result: Result<Value, RtError> = {
            let mut list = List::empty();
            let mut own = Labels::NONE;
            let mut out: Result<(), Fault> = Ok(());
            for ((spread, _), v) in items.iter().zip(vals) {
                if out.is_err() {
                    break;
                }
                if *spread {
                    let Repr::List(l) = &v.repr else {
                        out = Err(Fault::Invalid(
                            "a spread of something that is not a list".to_owned(),
                        ));
                        break;
                    };
                    // The spliced list's own labels decide the result's shape.
                    own |= v.labels;
                    if let Err(e) = self.charge(
                        steps_for(ops::log_work(list.len().saturating_add(l.len()))),
                        loc,
                    ) {
                        return self.fail(e);
                    }
                    match list.concat(&self.heap, l) {
                        Ok(x) => list = x,
                        Err(f) => out = Err(f),
                    }
                } else {
                    match list.push(&self.heap, v) {
                        Ok(x) => list = x,
                        Err(f) => out = Err(f),
                    }
                }
            }
            out.map(|()| Value::new_list(list).with_labels(own))
                .map_err(|f| fault(p, f, own, loc))
        };
        self.finished(result);
    }

    /// The `Record` arm of [`Machine::finish`].
    fn finish_record(
        &mut self,
        p: &Prepared,
        loc: Loc,
        vals: Vec<Value>,
        layout: &Arc<Layout>,
        parts: &[PPart],
    ) {
        let result: Result<Value, RtError> = {
            let mut items = vec![Value::none(); layout.names.len()];
            for (part, v) in parts.iter().zip(vals) {
                match part {
                    PPart::Field(slot, _) => {
                        if let Some(x) = items.get_mut(*slot as usize) {
                            *x = v;
                        }
                    }
                    PPart::Spread(_) => {
                        for (i, name) in layout.names.iter().enumerate() {
                            if let Some(x) = v.field(name) {
                                items[i] = x;
                            }
                        }
                    }
                }
            }
            Value::new_record(&self.heap, Arc::clone(layout), items)
                .map_err(|f| fault(p, f, Labels::NONE, loc))
        };
        self.finished(result);
    }

    /// The `Map` arm of [`Machine::finish`].
    fn finish_map(
        &mut self,
        p: &Prepared,
        loc: Loc,
        vals: Vec<Value>,
        entries: &[(Value, NodeId)],
    ) {
        let result: Result<Value, RtError> = {
            let mut m = Map::empty();
            let mut out = Ok(());
            for ((k, _), v) in entries.iter().zip(vals) {
                match m.insert(&self.heap, k.clone(), v) {
                    Ok(x) => m = x,
                    Err(f) => {
                        out = Err(f);
                        break;
                    }
                }
            }
            out.map(|()| Value::new_map(m))
                .map_err(|f| fault(p, f, Labels::NONE, loc))
        };
        self.finished(result);
    }

    /// The `Variant` arm of [`Machine::finish`].
    fn finish_variant(&mut self, p: &Prepared, loc: Loc, vals: Vec<Value>, enum_: u32, index: u32) {
        let result: Result<Value, RtError> = {
            Value::new_variant(
                &self.heap,
                enum_,
                index,
                p.variant_weight(enum_, index),
                vals.into_iter().next(),
            )
            .map_err(|f| fault(p, f, Labels::NONE, loc))
        };
        self.finished(result);
    }

    /// The `Binary` arm of [`Machine::finish`].
    fn finish_binary(&mut self, p: &Prepared, node: NodeId, loc: Loc, vals: Vec<Value>, op: BinOp) {
        let result: Result<Value, RtError> = {
            let mut it = vals.into_iter();
            let (a, b) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
            match Machine::in_place_target(p, node) {
                Some(t) if op == BinOp::Add => self.add_in_place(p, t.slot, a, &b, loc, true),
                _ => self.binary(p, op, &a, &b, loc),
            }
        };
        self.finished(result);
    }

    /// The `Index` arm of [`Machine::finish`].
    fn finish_index(&mut self, loc: Loc, vals: Vec<Value>) {
        let result: Result<Value, RtError> = {
            let mut it = vals.into_iter();
            let (c, k) = (it.next().unwrap_or_default(), it.next().unwrap_or_default());
            self.index_node(&c, &k, loc)
        };
        self.finished(result);
    }

    /// The `Is` arm of [`Machine::finish`].
    fn finish_is(&mut self, vals: Vec<Value>, e: u32, i: u32) {
        let result: Result<Value, RtError> = {
            let v = vals.into_iter().next().unwrap_or_default();
            let is = match &v.repr {
                Repr::Variant(e2, i2, _) => (*e2, *i2) == (e, i),
                Repr::VariantP(vd) => (vd.enum_, vd.index) == (e, i),
                _ => false,
            };
            Ok(Value::bool(is).with_labels(v.labels))
        };
        self.finished(result);
    }

    /// The `Raise` arm of [`Machine::finish`].
    fn finish_raise(&mut self, vals: Vec<Value>) {
        let v = vals.into_iter().next().unwrap_or_default();
        self.fail(RtError {
            value: v,
            class: ErrClass::Catchable,
            scope: 0,
        });
    }

    /// The `Return` arm of [`Machine::finish`].
    fn finish_return(&mut self, vals: Vec<Value>) {
        let v = vals.into_iter().next().unwrap_or_default();
        self.mode = Mode::Unwind(Signal::Return(v));
    }

    /// The `Break` arm of [`Machine::finish`].
    fn finish_break(&mut self, vals: Vec<Value>) {
        let v = vals.into_iter().next().unwrap_or_default();
        self.mode = Mode::Unwind(Signal::Break(v));
    }

    /// The `Call` arm of [`Machine::finish`].
    fn finish_call(
        &mut self,
        p: &Prepared,
        node: NodeId,
        vals: Vec<Value>,
        callee: &PCallee,
        order: &[ArgFrom],
        config: Option<NodeId>,
    ) {
        let loc = p.node(node).loc;
        let mut vals = vals;
        let f = match callee {
            PCallee::Value(_) => {
                if vals.is_empty() {
                    return self.invalid("a call without its callee", Labels::NONE, loc);
                }
                Some(vals.remove(0))
            }
            _ => None,
        };
        let args = arrange(order, vals);
        if let Some(c) = config {
            // The overrides are evaluated after the arguments, in the caller's frame.
            self.ctl.push(K::Override { node, f, args });
            self.mode = Mode::Eval(c);
            return;
        }
        self.dispatch(p, node, f, args);
    }

    fn reject_opening_effect(&mut self, p: &Prepared, name: &str, loc: Loc) {
        let error = raise(
            p,
            Kind::Invalid,
            &format!(
                "`{name}` in a harness's parameter defaults or configuration, \
                             which run before its frame opens and must be effect-free"
            ),
            Labels::NONE,
            loc,
        );
        self.fail(error);
    }

    /// The `Effect` arm of [`Machine::finish`].
    fn finish_effect(&mut self, p: &Prepared, effect: EffectFinish<'_>) {
        let EffectFinish {
            node,
            vals,
            name,
            order,
            type_args,
            trusted_prompt_result,
        } = effect;
        let n = p.node(node);
        let loc = n.loc;
        let args = arrange(order, vals).into_vec();
        if self.opening > 0 {
            return self.reject_opening_effect(p, name, loc);
        }
        #[cfg(all(test, feature = "r6-token-pilot"))]
        let (pilot_name, args) = match checked_token::route(name, args) {
            Ok(routed) => routed,
            Err(labels) => return self.invalid(checked_token::PROOF_REQUIRED, labels, loc),
        };
        #[cfg(all(test, feature = "r6-token-pilot"))]
        let name = &pilot_name;
        if crate::frame::meta::answers(name) {
            let limit = self.limits.heap;
            match crate::frame::meta::answer(p, &self.heap, &self.frames, limit, name) {
                Ok(v) => self.mode = Mode::Ret(v),
                Err(f) => self.fault_at(f, Labels::NONE, loc),
            }
            return;
        }
        if let Some(item) = crate::frame::gate(name)
            && !self.frames.top().ctx.scope.sees.has(item)
        {
            let e = raise(
                p,
                Kind::Denied("sees"),
                &format!("this frame's `sees` lacks `{}`", item.name()),
                Labels::NONE,
                loc,
            );
            return self.fail(e);
        }
        if let Some(kind) = control(name) {
            return self.fork_call(p, node, kind, &args, loc);
        }
        if let Some(i) = crate::control::internal(name) {
            return self.internal(p, node, i, args, type_args, loc);
        }
        if let Some(e) = self.outside_conversation(name, &args, loc) {
            return self.fail(e);
        }
        if let Some(e) = self.authored_main(name, &args, loc) {
            return self.fail(e);
        }
        // A dispatch of calls that include Ratio tools (R-HL/S1) runs as a routing task.
        if let Some(task) = self.route_task(name, &args, n.site) {
            self.park_task(task, Class::Const, 0, loc);
            return self.drive_task(p, Resume::Start);
        }
        if let Err(e) =
            crate::model::agent_reports::check_delegate(p, &self.frames.top().ctx, name, loc)
        {
            return self.fail(e);
        }
        // A `model` or `think` built-in that asks a model runs as a task (stage 12).
        let frame = &self.frames.top().ctx;
        let secrets = frame.scope.sees.has(SeesItem::Secrets);
        match crate::model::effect_task(
            &self.p,
            &self.heap,
            name,
            &args,
            type_args,
            trusted_prompt_result,
            node,
            n.site,
            secrets,
            Some(&frame.settings),
            Some(&frame.scope.budget),
            loc,
        ) {
            Ok(Some(task)) => {
                self.park_task(task, Class::Const, 0, loc);
                return self.drive_task(p, Resume::Start);
            }
            Ok(None) => {}
            // The rendering a refused call did is paid for: at least its arguments'
            // weight, so a request refused as too long costs what rendering it did.
            Err(e) => {
                let w = args
                    .iter()
                    .flatten()
                    .fold(0u64, |w, v| w.saturating_add(v.weight()));
                if let Err(b) = self.charge(steps_for(w), loc) {
                    return self.fail(b);
                }
                return self.fail(e);
            }
        }
        let req = self.effect_request(Arc::clone(name), args, n.site, loc, None);
        self.mode = Mode::Effect(req);
    }
}
