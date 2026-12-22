//! Callback results exposed to the acceptance-gate lint.

use std::collections::HashMap;

use ratio_syntax::Span;
use ratio_syntax::ast::{Expr, ExprKind, FieldInit, Lit};

use crate::check::Checker;
use crate::lint::{MAX_WALKS_PER_ITEM, St, bare, span_key, stated};
use crate::stated::{Dep, Flow, Row};
use crate::tables::{ItemRef, Key, LocalId, Res};
use crate::types::Ty;

use super::Call;

mod specialize;

type Bits = (Dep, Dep);

/// Additional work in one reporting walk. Exhaustion leaves the gate's result unknown.
const MAX_GATE_VISITS: usize = 4_096;
/// A fixed allowance per gate keeps a large gate from blocking later simple findings.
const GATE_START_VISITS: usize = 32;
const MAX_GATE_CAPTURE_BYTES: usize = 128 * 1024;

/// The callback positions of a gate argument. Immutable locals keep this shape so we can
/// resolve the callback independently of the container's data.
pub(in crate::lint) enum GateValue {
    Absent,
    Closure {
        key: (usize, usize),
        body: Option<Box<Expr>>,
    },
    Named(Span),
    List(Vec<Self>),
    Record {
        fields: Vec<(&'static str, Self)>,
        spread: Option<Box<Self>>,
    },
    Unknown,
}

#[derive(Clone, Copy, Default, Eq, Hash, PartialEq)]
struct GateInput {
    param: Option<Bits>,
    /// A stated field can be the optional score, but the round counter is engine-computed.
    clean_counter: bool,
}

impl GateInput {
    fn from_param(param: Bits) -> Self {
        Self {
            param: Some(param),
            clean_counter: false,
        }
    }

    fn stopping_round(score: Flow) -> Self {
        Self {
            param: Some(score.bits()),
            clean_counter: !score.choice().is_empty(),
        }
    }
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct GateQuery {
    field: Option<&'static str>,
    input: GateInput,
}

/// Reuses the same immutable binding and closure summaries across gates with equal inputs.
pub(in crate::lint) struct GateMemo {
    bindings: HashMap<(LocalId, GateQuery), Flow>,
    closures: HashMap<((usize, usize), GateInput), Flow>,
    declarations: HashMap<(ItemRef, GateInput), Flow>,
    start_visits: usize,
    visits_left: usize,
    walks_left: usize,
    capture_bytes: usize,
}

impl Default for GateMemo {
    fn default() -> Self {
        Self {
            bindings: HashMap::new(),
            closures: HashMap::new(),
            declarations: HashMap::new(),
            start_visits: 0,
            visits_left: MAX_GATE_VISITS,
            walks_left: MAX_WALKS_PER_ITEM,
            capture_bytes: MAX_GATE_CAPTURE_BYTES,
        }
    }
}

impl GateMemo {
    fn start_gate(&mut self) {
        self.start_visits = GATE_START_VISITS;
    }

    fn visit(&mut self) -> Option<()> {
        let budget = if self.start_visits > 0 {
            &mut self.start_visits
        } else {
            &mut self.visits_left
        };
        *budget = budget.checked_sub(1)?;
        Some(())
    }

    /// Scratch walks are shared by all gates in an item. The first ticket also pays
    /// for constructing or copying the scratch state.
    fn walk(&mut self) -> Option<()> {
        self.walks_left = self.walks_left.checked_sub(1)?;
        Some(())
    }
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
        let Some(arg) = gate_argument(call, name) else {
            return;
        };
        let mut memo = std::mem::take(&mut st.gate_memo);
        memo.start_gate();
        let flow = if st.unsettled {
            None
        } else {
            self.gate_input(st, call, (builtin, name, field), row, &mut memo)
                .and_then(|input| {
                    self.gate_argument_result(st, arg, GateQuery { field, input }, &mut memo)
                })
        };
        st.gate_memo = memo;
        let key = Key::from(arg.span);
        if let Some(flow) = flow {
            st.stated_callbacks.insert(key, stated(flow));
        } else {
            st.gate_budget_exhausted = true;
            st.stated_callbacks.remove(&key);
        }
    }

    fn gate_input(
        &self,
        st: &St<'_>,
        call: &Call<'_>,
        (builtin, name, field): ((&str, &str), &str, Option<&str>),
        row: Option<Row>,
        memo: &mut GateMemo,
    ) -> Option<GateInput> {
        let from_row = match row {
            Some(Row::Callbacks(callbacks, _)) => callbacks
                .iter()
                .find(|cb| cb.param == name && cb.field == field)
                .and_then(|cb| cb.params.first())
                .map(|src| GateInput::from_param(self.src_flow(st, call, *src).bits()))
                .unwrap_or_default(),
            _ => GateInput::default(),
        };
        match builtin {
            ("think", "best_of") => gate_argument(call, "sample").map_or(Some(from_row), |arg| {
                let query = GateQuery {
                    field: None,
                    input: GateInput::default(),
                };
                self.gate_argument_result(st, arg, query, memo)
                    .map(|sample| GateInput::from_param(sample.bits()))
            }),
            ("think", "until") => gate_argument(call, "score")
                .map_or(Some(Flow::CLEAN), |arg| {
                    let query = GateQuery {
                        field: None,
                        input: from_row,
                    };
                    self.gate_argument_result(st, arg, query, memo)
                })
                .map(GateInput::stopping_round),
            ("think", "refine") => Some(GateInput::stopping_round(Flow::CLEAN)),
            _ => Some(from_row),
        }
    }

    fn gate_argument_result(
        &self,
        st: &St<'_>,
        arg: &Expr,
        query: GateQuery,
        memo: &mut GateMemo,
    ) -> Option<Flow> {
        let value = self.gate_value(arg, 0, &mut memo.capture_bytes);
        self.gate_result(st, &value, query, 0, memo)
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
            let value = self.gate_value(value, 0, &mut st.gate_memo.capture_bytes);
            st.gate_bindings.insert(local, value);
        }
    }

    fn gate_value(&self, expr: &Expr, depth: usize, budget: &mut usize) -> GateValue {
        if depth >= self.max_depth {
            return GateValue::Unknown;
        }
        let expr = bare(expr);
        match &expr.kind {
            ExprKind::Lit(Lit::None) => GateValue::Absent,
            ExprKind::Closure { .. } | ExprKind::FnExpr { .. } | ExprKind::Implicit { .. } => {
                let body = budget
                    .checked_sub(expr.span.end.saturating_sub(expr.span.start))
                    .map(|remaining| {
                        *budget = remaining;
                        Box::new(expr.clone())
                    });
                GateValue::Closure {
                    key: span_key(expr),
                    body,
                }
            }
            ExprKind::List(items) => GateValue::List(
                items
                    .iter()
                    .map(|item| self.gate_value(&item.expr, depth + 1, budget))
                    .collect(),
            ),
            ExprKind::Record(record) => self.gate_record(&record.fields, depth + 1, budget),
            _ => GateValue::Named(expr.span),
        }
    }

    fn gate_record(&self, fields: &[FieldInit], depth: usize, budget: &mut usize) -> GateValue {
        let mut callbacks = Vec::new();
        let mut spread = None;
        for field in fields {
            match field {
                FieldInit::Field { name, value } => {
                    if let Some(name) = callback_field(&name.name) {
                        callbacks.push((name, self.gate_value(value, depth, budget)));
                    }
                }
                FieldInit::Shorthand(name) => {
                    if let Some(field) = callback_field(&name.name) {
                        callbacks.push((field, GateValue::Named(name.span)));
                    }
                }
                FieldInit::Spread(value) => {
                    spread = Some(Box::new(self.gate_value(value, depth, budget)));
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
        query: GateQuery,
        depth: usize,
        memo: &mut GateMemo,
    ) -> Option<Flow> {
        if depth >= self.max_depth {
            return None;
        }
        memo.visit()?;
        match value {
            GateValue::Absent => Some(Flow::CLEAN),
            GateValue::Closure { key, body } => {
                self.gate_closure_result(st, *key, body.as_deref(), query.input, memo)
            }
            GateValue::Named(span) => self.gate_named_result(st, *span, query, depth + 1, memo),
            GateValue::List(items) => items.iter().try_fold(Flow::CLEAN, |acc, item| {
                self.gate_result(st, item, query, depth + 1, memo)
                    .map(|flow| acc | flow)
            }),
            GateValue::Record { fields, spread } => {
                if let Some((_, value)) = fields.iter().find(|(name, _)| Some(*name) == query.field)
                {
                    let query = GateQuery {
                        field: None,
                        ..query
                    };
                    self.gate_result(st, value, query, depth + 1, memo)
                } else {
                    spread.as_deref().map_or(Some(Flow::CLEAN), |value| {
                        self.gate_result(st, value, query, depth + 1, memo)
                    })
                }
            }
            GateValue::Unknown => None,
        }
    }

    fn gate_named_result(
        &self,
        st: &St<'_>,
        span: Span,
        query: GateQuery,
        depth: usize,
        memo: &mut GateMemo,
    ) -> Option<Flow> {
        if let Some(Res::Local(local)) = self.table_of(st.module).res.get(&Key::from(span))
            && let Some(value) = st.gate_bindings.get(local)
        {
            let key = (*local, query);
            if let Some(known) = memo.bindings.get(&key) {
                return Some(*known);
            }
            let flow = self.gate_result(st, value, query, depth, memo)?;
            memo.bindings.insert(key, flow);
            Some(flow)
        } else {
            let input = query.input;
            let params = input.param.as_ref().map(std::slice::from_ref);
            let ordinary = self.cb_named_result(st, span, params);
            if input.clean_counter
                && !ordinary.choice().is_empty()
                && let Some(Res::Item(item)) = self.table_of(st.module).res.get(&Key::from(span))
            {
                let clean_param = [(Dep::NONE, Dep::NONE)];
                if self
                    .cb_named_result(st, span, Some(&clean_param))
                    .s
                    .is_stated()
                {
                    // The whole-record summary already proves a source other than the score.
                    Some(ordinary)
                } else {
                    self.gate_declared_result(st, *item, input, ordinary, memo)
                }
            } else {
                Some(ordinary)
            }
        }
    }
}

fn gate_argument<'a>(call: &Call<'a>, name: &str) -> Option<&'a Expr> {
    Checker::param_named(call.sig, name)
        .and_then(|i| Checker::param_expr(call.info, i, call.args, call.receiver))
}

fn callback_field(name: &str) -> Option<&'static str> {
    match name {
        "run" => Some("run"),
        "until" => Some("until"),
        _ => None,
    }
}
