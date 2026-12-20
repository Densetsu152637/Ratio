//! `model.cascade::<T>` (slice R): cheap tiers first, escalating on a failed check.
//!
//! For each tier in order the cascade runs one attempt, `model.generate_rated::<T>` with
//! `opts.model` set to the tier ([`super::jobs::rated_job`], an inner [`ModelTask`] whose model
//! calls are effects at the cascade's own site, numbered by occurrence, with attempt numbers
//! continuing from tier to tier). A **candidate** (an attempt that produced a validated value)
//! is **accepted** when its confidence is at least `min_confidence` and `accept`, when given,
//! returns `true`; `accept` is called only for a candidate that passed the threshold, and a
//! candidate without a confidence fails it (until slice D's card says which backends give
//! log probabilities, a tier without them is not refused before its call).
//!
//! **Outcomes.** The first accepted candidate is returned (`stopped: accepted`). Once every
//! tier was tried, the most recent candidate is returned unaccepted (`stopped: exhausted`),
//! also when later tiers failed; with no candidate at all, the last tier's error is raised.
//!
//! **Errors.** `SchemaMismatch` (after the attempt's repairs), `ModelFailed` and the attempt's
//! own `Timeout` (the host's answer to the call) are recorded in `attempts[].error` and
//! escalate. Every other error propagates: an enclosing scope's timeout and a branch's
//! cancellation are not catchable here at all, and neither is a `Budget` of the frame or an
//! ancestor; `Denied`, `Unsupported`, `Invalid` and `accept`'s own errors are raised again.
//!
//! **`budget`** is a child ledger node ([`CapNode`]) under the frame's, with the caps
//! `budget` gives (`tokens`, `cost`, `model_calls`). Every attempt's calls are admitted against
//! it and its ancestors by reservation: the scheduler opens it at the first call, records the
//! tape's `cap` event, and marks a refusal that the node itself gave. Then the cascade stops
//! with the most recent candidate (`stopped: budget`), or, with none, raises that
//! `Budget { which }`, catchable by the cascade's caller (the node is the call's own). The node
//! is closed when the cascade's last reference to it goes.
//!
//! **Labels.** The result carries the labels of the prompt and every argument, every reply
//! examined and every `accept` result; its value keeps its own. Errors raised carry them all.

use std::sync::{Arc, Mutex, PoisonError};

use super::ask::{Ctx, ModelTask};
use super::util::{self, arg, invalid, rec};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::{Class, RtError};
use crate::frame::{BudgetKind, Caps, Ledgers, NodeId};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::{Repr, Value};

/// The most tiers a cascade may have.
pub const MAX_TIERS: usize = 8;

/// A cascade's `budget` node, shared by the cascade and the model calls it makes.
#[derive(Debug)]
pub(crate) struct CapNode {
    caps: Caps,
    st: Mutex<CapState>,
}

#[derive(Debug, Default)]
struct CapState {
    /// The node's name on the tape (the key of the cascade's first call), once opened.
    name: Option<Arc<str>>,
    /// Its ledger node (live; a replay takes every admission from the tape).
    node: Option<(Ledgers, NodeId)>,
    /// The last refusal was the node's own.
    refused: bool,
}

impl CapNode {
    fn new(caps: Caps) -> Arc<CapNode> {
        Arc::new(CapNode {
            caps,
            st: Mutex::new(CapState::default()),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, CapState> {
        self.st.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The caps `budget` gave.
    pub(crate) fn caps(&self) -> Caps {
        self.caps
    }

    /// The node's name, once it was opened.
    pub(crate) fn name(&self) -> Option<Arc<str>> {
        self.lock().name.clone()
    }

    /// Records the node's opening: its name, and (live) its ledger node.
    pub(crate) fn opened(&self, name: Arc<str>, node: Option<(Ledgers, NodeId)>) {
        let mut st = self.lock();
        st.name = Some(name);
        st.node = node;
    }

    /// Its ledger node (live).
    pub(crate) fn node(&self) -> Option<NodeId> {
        self.lock().node.as_ref().map(|(_, n)| *n)
    }

    /// Marks the last refusal as the node's own.
    pub(crate) fn set_refused(&self) {
        self.lock().refused = true;
    }

    fn take_refused(&self) -> bool {
        std::mem::take(&mut self.lock().refused)
    }
}

impl Drop for CapNode {
    fn drop(&mut self) {
        let st = self.st.get_mut().unwrap_or_else(PoisonError::into_inner);
        if let Some((l, n)) = st.node.take() {
            l.close(n);
        }
    }
}

#[derive(Debug)]
enum St {
    Begin,
    /// An attempt runs.
    Attempt,
    /// `accept` runs on this candidate.
    Accepting(Value),
    Over,
}

/// See the module documentation.
#[derive(Debug)]
pub(crate) struct Cascade {
    c: Ctx,
    heap: Heap,
    p: Value,
    opts: Option<Value>,
    tiers: Vec<Value>,
    accept: Option<Value>,
    min: Option<f64>,
    carry: bool,
    cap: Option<Arc<CapNode>>,
    st: St,
    tier: usize,
    inner: Option<ModelTask>,
    next_attempt: u32,
    attempts: Vec<Value>,
    /// The most recent candidate and its tier.
    candidate: Option<(usize, Value)>,
    /// The most recent rejected candidate's reply text (`carry`).
    carried: Option<Value>,
    last_error: Option<RtError>,
    labels: Labels,
}

/// A `budget` record's caps: `tokens`, `cost` and `model_calls` only.
fn caps_of(c: &Ctx, b: &Value) -> Result<Caps, RtError> {
    let mut caps = Caps::NONE;
    for k in BudgetKind::ALL {
        let Some(x) = b.field(k.name()).filter(|x| !x.is_none()) else {
            continue;
        };
        if !matches!(
            k,
            BudgetKind::Tokens | BudgetKind::Cost | BudgetKind::ModelCalls
        ) {
            return Err(invalid(
                c,
                &format!(
                    "a cascade's `budget` caps `tokens`, `cost` and `model_calls`, not `{}`",
                    k.name()
                ),
                b.quick(),
            ));
        }
        let n = match &x.repr {
            Repr::Int(i) | Repr::Money(i) => u64::try_from(*i).ok(),
            _ => None,
        };
        let Some(n) = n else {
            return Err(invalid(
                c,
                &format!("`budget.{}` must not be negative", k.name()),
                b.quick(),
            ));
        };
        caps.set(k, Some(n));
    }
    Ok(caps)
}

/// The model a tier names, for an attempt that got no answer: a text or `Named`'s id, else the
/// reference's variant name.
fn tier_name(c: &Ctx, tier: &Value) -> Value {
    if tier.as_text().is_some() {
        return Value::text(tier.as_text().unwrap_or_default());
    }
    match util::variant_of(&c.p, tier) {
        Some((_, name, payload)) => payload
            .and_then(|p| p.field("id"))
            .filter(|id| id.as_text().is_some())
            .unwrap_or_else(|| Value::text(&name)),
        None => Value::text(""),
    }
}

/// `opts` with `model` set to `tier` (its other fields kept).
fn with_model(
    heap: &Heap,
    opts: Option<&Value>,
    tier: &Value,
) -> Result<Value, crate::value::Fault> {
    let Some(Repr::Record(r)) = opts.map(|o| &o.repr) else {
        return rec(heap, vec![("model", tier.clone())]);
    };
    let mut fields: Vec<(&str, Value)> = r
        .layout
        .names
        .iter()
        .zip(r.items.iter())
        .filter(|(n, _)| &***n != "model")
        .map(|(n, x)| (&**n, x.clone()))
        .collect();
    fields.push(("model", tier.clone()));
    let labels = opts.map_or(Labels::NONE, Value::labels);
    Ok(rec(heap, fields)?.with_labels(labels))
}

/// The `min_confidence` argument: none, or a float from 0 to 1.
fn min_confidence(c: &Ctx) -> Result<Option<f64>, RtError> {
    match arg(c, "min_confidence").filter(|m| !m.is_none()) {
        None => Ok(None),
        Some(m) => match m.as_float() {
            Some(x) if (0.0..=1.0).contains(&x) => Ok(Some(x)),
            _ => Err(invalid(
                c,
                "`min_confidence` must be from 0 to 1",
                m.quick(),
            )),
        },
    }
}

/// Starts `model.cascade`: its arguments checked before any model call.
///
/// # Errors
///
/// `Invalid`: no tiers or more than [`MAX_TIERS`], `min_confidence` outside 0 to 1, neither
/// `accept` nor `min_confidence`, or a `budget` cap other than `tokens`, `cost` and
/// `model_calls`.
pub(crate) fn start(c: Ctx, heap: &Heap) -> Result<Box<dyn Task>, RtError> {
    let tiers = arg(&c, "tiers")
        .and_then(|t| t.elements())
        .unwrap_or_default();
    if tiers.is_empty() || tiers.len() > MAX_TIERS {
        return Err(invalid(
            &c,
            &format!("a cascade needs from 1 to {MAX_TIERS} tiers"),
            Labels::NONE,
        ));
    }
    let min = min_confidence(&c)?;
    let accept = arg(&c, "accept").filter(|a| !a.is_none());
    if accept.is_none() && min.is_none() {
        return Err(invalid(
            &c,
            "a cascade needs `accept`, `min_confidence` or both: without either it would \
             accept its first tier always",
            Labels::NONE,
        ));
    }
    let cap = match arg(&c, "budget").filter(|b| !b.is_none()) {
        None => None,
        Some(b) => Some(CapNode::new(caps_of(&c, &b)?)),
    };
    let p =
        arg(&c, "p").ok_or_else(|| invalid(&c, "a cascade without its prompt", Labels::NONE))?;
    let carry = arg(&c, "carry").and_then(|x| x.as_bool()).unwrap_or(false);
    let opts = arg(&c, "opts").filter(|o| !o.is_none());
    let labels = util::args_labels(&c.args);
    Ok(Box::new(Cascade {
        c,
        heap: heap.clone(),
        p,
        opts,
        tiers,
        accept,
        min,
        carry,
        cap,
        st: St::Begin,
        tier: 0,
        inner: None,
        next_attempt: 0,
        attempts: Vec::new(),
        candidate: None,
        carried: None,
        last_error: None,
        labels,
    }))
}

/// Whether an attempt's error moves the cascade to its next tier.
fn escalates(p: &crate::prepare::Prepared, e: &RtError) -> bool {
    e.class == Class::Catchable
        && matches!(
            e.kind(p).as_str(),
            "SchemaMismatch" | "ModelFailed" | "Timeout"
        )
}

impl Cascade {
    fn fault(&self, f: crate::value::Fault) -> RtError {
        util::fault(&self.c, f, self.labels)
    }

    fn raise(&self, mut e: RtError) -> RtError {
        e.value = e.value.with_labels(self.labels);
        e
    }

    /// Starts the next tier's attempt, or ends the cascade when every tier was tried.
    fn next_tier(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        let Some(tier) = self.tiers.get(self.tier).cloned() else {
            return self.finish();
        };
        let opts = with_model(&self.heap, self.opts.as_ref(), &tier).map_err(|f| self.fault(f))?;
        let c = Ctx {
            builtin: Arc::from("model.generate_rated"),
            args: vec![Some(self.p.clone()), Some(opts)],
            type_args: self.c.type_args.iter().take(1).copied().collect(),
            ..self.c.clone()
        };
        let carried = if self.carry {
            self.carried.as_ref()
        } else {
            None
        };
        let job = super::jobs::rated_job(&c, &self.heap, carried).map_err(|e| self.raise(e))?;
        let mut task = ModelTask::new(c, job);
        task.set_attempt(self.next_attempt);
        task.set_cap(self.cap.clone());
        self.inner = Some(task);
        self.attempt(cx, Resume::Start)
    }

    /// Drives the running attempt.
    fn attempt(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let Some(inner) = self.inner.as_mut() else {
            return Err(invalid(
                &self.c,
                "a cascade without its attempt",
                self.labels,
            ));
        };
        let r = inner.resume(cx, input);
        self.next_attempt = inner.next_attempt();
        self.labels |= inner.labels();
        match r {
            Ok(TaskStep::Done(rated)) => self.candidate(cx, rated),
            Ok(step) => {
                self.st = St::Attempt;
                Ok(step)
            }
            Err(e) => self.failed(cx, e),
        }
    }

    /// An attempt produced a candidate: the threshold, then `accept`.
    fn candidate(&mut self, cx: &mut Cx<'_>, rated: Value) -> Result<TaskStep, RtError> {
        self.labels |= rated.quick();
        let conf = rated.field("confidence").and_then(|x| x.as_float());
        let passes = self.min.is_none_or(|m| conf.is_some_and(|x| x >= m));
        match &self.accept {
            Some(f) if passes => {
                let f = f.clone();
                self.st = St::Accepting(rated.clone());
                Ok(TaskStep::Call(f, vec![rated]))
            }
            _ => self.decide(cx, rated, passes),
        }
    }

    fn record(
        &mut self,
        model: Value,
        conf: Value,
        accepted: bool,
        error: Value,
        usage: Value,
    ) -> Result<(), RtError> {
        let a = rec(
            &self.heap,
            vec![
                ("tier", Value::int(i64::try_from(self.tier).unwrap_or(0))),
                ("model", model),
                ("confidence", conf),
                ("accepted", Value::bool(accepted)),
                ("error", error),
                ("usage", usage),
            ],
        )
        .map_err(|f| self.fault(f))?;
        self.attempts.push(a);
        Ok(())
    }

    /// A candidate was accepted or not.
    fn decide(
        &mut self,
        cx: &mut Cx<'_>,
        rated: Value,
        accepted: bool,
    ) -> Result<TaskStep, RtError> {
        let field = |n: &str| rated.field(n).unwrap_or_default();
        self.record(
            field("model"),
            field("confidence"),
            accepted,
            Value::none(),
            field("usage"),
        )?;
        if accepted {
            self.st = St::Over;
            return self.result(self.tier, &rated, true, "accepted");
        }
        if self.carry {
            self.carried = self.inner.as_ref().and_then(ModelTask::last_text);
        }
        self.candidate = Some((self.tier, rated));
        self.inner = None;
        self.tier += 1;
        self.next_tier(cx)
    }

    /// An attempt failed.
    fn failed(&mut self, cx: &mut Cx<'_>, e: RtError) -> Result<TaskStep, RtError> {
        self.labels |= e.value.quick();
        let Some(inner) = self.inner.take() else {
            return Err(self.raise(e));
        };
        let (usage, model) = inner.spent();
        let model = model.unwrap_or_else(|| tier_name(&self.c, &self.tiers[self.tier]));
        let usage =
            super::jobs::usage_value(&self.heap, usage, &model).map_err(|f| self.fault(f))?;
        let kind = e.value.field("kind").unwrap_or_default();
        let refused = e.kind(&self.c.p) == "Budget"
            && self.cap.as_ref().is_some_and(|cap| cap.take_refused());
        if refused {
            // The cascade's own `budget` refused the attempt's call.
            self.record(model, Value::none(), false, kind, usage)?;
            self.st = St::Over;
            return match self.candidate.take() {
                Some((tier, rated)) => self.result(tier, &rated, false, "budget"),
                None => Err(self.raise(e)),
            };
        }
        if !escalates(&self.c.p, &e) {
            return Err(self.raise(e));
        }
        self.record(model, Value::none(), false, kind, usage)?;
        self.last_error = Some(e);
        self.tier += 1;
        self.next_tier(cx)
    }

    /// Every tier was tried.
    fn finish(&mut self) -> Result<TaskStep, RtError> {
        self.st = St::Over;
        if let Some((tier, rated)) = self.candidate.take() {
            return self.result(tier, &rated, false, "exhausted");
        }
        match self.last_error.take() {
            Some(e) => Err(self.raise(e)),
            None => Err(invalid(
                &self.c,
                "a cascade ended with nothing",
                self.labels,
            )),
        }
    }

    fn result(
        &self,
        tier: usize,
        rated: &Value,
        accepted: bool,
        stopped: &str,
    ) -> Result<TaskStep, RtError> {
        let l = self.labels;
        let stopped = util::unit(&self.c.p, "CascadeStop", stopped).map_err(|f| self.fault(f))?;
        let attempts = Value::list(self.attempts.clone())
            .map_err(|f| self.fault(f))?
            .with_labels(l);
        let conf = rated.field("confidence").unwrap_or_default();
        let v = rec(
            &self.heap,
            vec![
                ("value", rated.field("value").unwrap_or_default()),
                ("accepted", Value::bool(accepted).with_labels(l)),
                (
                    "tier",
                    Value::int(i64::try_from(tier).unwrap_or(0)).with_labels(l),
                ),
                ("confidence", conf.with_labels(l)),
                ("attempts", attempts),
                ("stopped", stopped.with_labels(l)),
            ],
        )
        .map_err(|f| self.fault(f))?;
        Ok(TaskStep::Done(v.with_labels(l)))
    }
}

impl Task for Cascade {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, St::Over);
        match (st, input) {
            (St::Begin, Resume::Start) => self.next_tier(cx),
            (St::Attempt, input) => self.attempt(cx, input),
            (St::Accepting(rated), Resume::Value(ok)) => {
                self.labels |= ok.quick();
                let accepted = ok.as_bool() == Some(true);
                self.decide(cx, rated, accepted)
            }
            // `accept` raised: its error propagates.
            (St::Accepting(_), Resume::Raised(e)) => Err(self.raise(e)),
            (_, Resume::Raised(e)) => Err(self.raise(e)),
            _ => Err(invalid(
                &self.c,
                "a cascade resumed out of order",
                self.labels,
            )),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}
