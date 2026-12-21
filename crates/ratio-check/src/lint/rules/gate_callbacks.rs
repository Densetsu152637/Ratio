//! Callback results exposed to the acceptance-gate lint.

use std::collections::HashMap;

use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, FieldInit, Lit};

use crate::check::Checker;
use crate::lint::{St, bare, span_key, stated};
use crate::stated::{Dep, Flow, Row};
use crate::tables::{Key, LocalId, Res};
use crate::types::Ty;

use super::Call;

/// The callback positions of a gate argument. Immutable locals keep this shape so we can
/// resolve the callback itself independently of the container's data.
pub(in crate::lint) enum GateValue {
    Absent,
    Closure((usize, usize)),
    Named(Span),
    List(Vec<Self>),
    Record {
        fields: Vec<(&'static str, Self)>,
        spread: Option<Box<Self>>,
    },
    Unknown,
}

impl Checker<'_> {
    /// Exposes the result at the entire argument span. The checker's call-result rules keep
    /// using their existing joins of callbacks and container data.
    pub(super) fn record_gate_callback(
        &self,
        st: &mut St<'_>,
        call: &Call<'_>,
        builtin: (&str, &str),
        row: Option<Row>,
    ) {
        let (name, field) = match builtin {
            ("model", "cascade") => ("accept", None),
            ("model", "verify_example") | ("think", "check") => ("checks", Some("run")),
            ("think", "until" | "refine") => ("stop", Some("until")),
            ("think", "best_of") => ("score", None),
            _ => return,
        };
        let Some(arg) = Self::param_named(call.sig, name)
            .and_then(|i| Self::param_expr(call.info, i, call.args, call.receiver))
        else {
            return;
        };
        let params: Option<Vec<_>> = match row {
            Some(Row::Callbacks(callbacks, _)) => callbacks
                .iter()
                .find(|cb| cb.param == name && cb.field == field)
                .map(|cb| {
                    cb.params
                        .iter()
                        .map(|src| self.src_flow(st, call, *src).bits())
                        .collect()
                }),
            _ => None,
        };
        let value = self.gate_value(arg, 0);
        let mut cache = HashMap::new();
        let flow = self.gate_result(st, &value, (field, params.as_deref()), 0, &mut cache);
        st.stated_callbacks.insert(Key::from(arg.span), stated(flow));
    }

    /// Tracks callback values in whole immutable bindings, with declaration references kept
    /// as spans so their parameter dependencies can be substituted at each use.
    pub(in crate::lint) fn remember_gate_binding(
        &self,
        st: &mut St<'_>,
        local: LocalId,
        value: &Expr,
    ) {
        let table = self.table_of(st.module);
        let possible_container = table.locals.get(local.0 as usize).is_some_and(|info| {
            // A record inferred without its optional callback can still fill `Stop`.
            matches!(self.types.get(info.ty), Ty::Record(_)) || self.holds_fn(info.ty, 0)
        });
        if possible_container || matches!(bare(value).kind, ExprKind::Lit(Lit::None)) {
            st.gate_bindings.insert(local, self.gate_value(value, 0));
        }
    }

    fn gate_value(&self, expr: &Expr, depth: usize) -> GateValue {
        if depth >= self.max_depth {
            return GateValue::Unknown;
        }
        let expr = bare(expr);
        match &expr.kind {
            ExprKind::Lit(Lit::None) => GateValue::Absent,
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => {
                GateValue::Closure(span_key(expr))
            }
            ExprKind::List(items) => GateValue::List(
                items
                    .iter()
                    .map(|item| self.gate_value(&item.expr, depth + 1))
                    .collect(),
            ),
            ExprKind::Record(record) => self.gate_record(&record.fields, depth + 1),
            _ => GateValue::Named(expr.span),
        }
    }

    fn gate_record(&self, fields: &[FieldInit], depth: usize) -> GateValue {
        let mut callbacks = Vec::new();
        let mut spread = None;
        for field in fields {
            match field {
                FieldInit::Field { name, value } => {
                    if let Some(name) = callback_field(&name.name) {
                        callbacks.push((name, self.gate_value(value, depth)));
                    }
                }
                FieldInit::Shorthand(name) => {
                    if let Some(field) = callback_field(&name.name) {
                        callbacks.push((field, GateValue::Named(name.span)));
                    }
                }
                FieldInit::Spread(value) => {
                    spread = Some(Box::new(self.gate_value(value, depth)));
                }
            }
        }
        GateValue::Record {
            fields: callbacks,
            spread,
        }
    }

    fn gate_result(
        &self,
        st: &St<'_>,
        value: &GateValue,
        (field, params): (Option<&'static str>, Option<&[(Dep, Dep)]>),
        depth: usize,
        cache: &mut HashMap<(LocalId, Option<&'static str>), Flow>,
    ) -> Flow {
        if depth >= self.max_depth {
            return Flow::stated(false);
        }
        match value {
            GateValue::Absent => Flow::CLEAN,
            GateValue::Closure(key) => Self::cb_closure_result(st, *key),
            GateValue::Named(span) => {
                if let Some(Res::Local(local)) = self.table_of(st.module).res.get(&Key::from(*span))
                    && let Some(value) = st.gate_bindings.get(local)
                {
                    let key = (*local, field);
                    if let Some(known) = cache.get(&key) {
                        return *known;
                    }
                    let flow = self.gate_result(st, value, (field, params), depth + 1, cache);
                    cache.insert(key, flow);
                    flow
                } else {
                    self.cb_named_result(st, *span, params)
                }
            }
            GateValue::List(items) => items.iter().fold(Flow::CLEAN, |acc, item| {
                acc | self.gate_result(st, item, (field, params), depth + 1, cache)
            }),
            GateValue::Record { fields, spread } => {
                if let Some((_, value)) = fields.iter().find(|(name, _)| Some(*name) == field) {
                    self.gate_result(st, value, (None, params), depth + 1, cache)
                } else {
                    spread.as_deref().map_or(Flow::CLEAN, |value| {
                        self.gate_result(st, value, (field, params), depth + 1, cache)
                    })
                }
            }
            GateValue::Unknown => Flow::stated(false),
        }
    }
}

fn callback_field(name: &str) -> Option<&'static str> {
    match name {
        "run" => Some("run"),
        "until" => Some("until"),
        _ => None,
    }
}
