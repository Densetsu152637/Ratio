//! The `think` built-ins that call back into the program (chapter 06, `think`): voting,
//! sampling with early stopping, debate, critique-and-revise loops, iteration, checks and
//! search. Each is a task; those that run callbacks concurrently start the scheduler's
//! constructs (`par` over bound calls, `par_fold` for early stopping), so their branches are
//! admitted, keyed and taped like a program's own.
//!
//! Choices chapter 06 leaves open (proposed errata): `n` for sampling is at most
//! [`MAX_SAMPLES`]; an early-stopping fold runs at most `n − m` samples at once (`m` the
//! majority) for `self_consistency` and `⌈n / 2⌉` for `best_of`, in completion order, so it can
//! stop before every sample has started; a loop with no `max_rounds` stops at
//! [`MAX_ROUNDS`]; `Stop.budget` is not read (a frame's own budget still bounds the loop).

use std::fmt::Debug;

use super::ask::{Ctx, Decode, Job, Next, Reply, Req};
use super::util::{self, Prompt, arg, invalid, rec, reraise, result_of, unit, variant_of};
use super::{Fork, NativeKind};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::{Kind, RtError, raise};
use crate::fork::ForkKind;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::{Cx, fault_pub};
use crate::pmap::Map;
use crate::prepare::NodeId;
use crate::value::{Fault, Value};

/// The most samples `self_consistency` and `best_of` take.
pub const MAX_SAMPLES: i64 = 256;
/// The most rounds a loop without `max_rounds` runs.
pub const MAX_ROUNDS: i64 = 10_000;
/// The most rounds of a debate.
pub const MAX_DEBATE_ROUNDS: i64 = 20;

type Args = [Option<Value>];

fn at(args: &Args, i: usize) -> Option<Value> {
    args.get(i).cloned().flatten()
}

fn bad(cx: &Cx<'_>, msg: &str, labels: Labels) -> RtError {
    raise(cx.p, Kind::Invalid, msg, labels, cx.loc)
}

fn fault(cx: &Cx<'_>, f: Fault) -> RtError {
    fault_pub(cx.p, f, Labels::NONE, cx.loc)
}

fn int_arg(
    cx: &Cx<'_>,
    args: &Args,
    i: usize,
    default: i64,
    lo: i64,
    hi: i64,
    name: &str,
) -> Result<i64, RtError> {
    match at(args, i) {
        None => Ok(default),
        Some(v) if v.is_none() => Ok(default),
        Some(v) => match v.as_int() {
            Some(x) if (lo..=hi).contains(&x) => Ok(x),
            _ => Err(bad(
                cx,
                &format!("`{name}` must be from {lo} to {hi}"),
                v.quick(),
            )),
        },
    }
}

fn bool_arg(args: &Args, i: usize, default: bool) -> bool {
    at(args, i).and_then(|v| v.as_bool()).unwrap_or(default)
}

fn float_of(v: &Value) -> Option<f64> {
    #[allow(clippy::cast_precision_loss, reason = "a score")]
    v.as_float().or_else(|| v.as_int().map(|i| i as f64))
}

fn list(cx: &Cx<'_>, items: Vec<Value>, labels: Labels) -> Result<Value, RtError> {
    Value::list(items)
        .map(|l| l.with_labels(labels))
        .map_err(|f| fault(cx, f))
}

fn round(cx: &Cx<'_>, round: i64, score: Option<f64>) -> Result<Value, RtError> {
    rec(
        cx.heap,
        vec![
            ("round", Value::int(round)),
            ("score", score.map_or_else(Value::none, Value::float)),
        ],
    )
    .map_err(|f| fault(cx, f))
}

// ---- labels ----

/// Gives a task's result (and its errors) the labels of everything its callbacks returned:
/// what decided the result (a score, a key, a critique's pass, a goal test) labels it.
#[derive(Debug)]
struct Labelling<T> {
    inner: T,
    labels: Labels,
}

impl<T> Labelling<T> {
    fn new(inner: T) -> Labelling<T> {
        Labelling {
            inner,
            labels: Labels::NONE,
        }
    }
}

impl<T: Task> Task for Labelling<T> {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match &input {
            Resume::Value(v) => self.labels |= v.quick(),
            Resume::Raised(e) => self.labels |= e.value.quick(),
            _ => {}
        }
        match self.inner.resume(cx, input) {
            Ok(TaskStep::Done(v)) => Ok(TaskStep::Done(v.with_labels(self.labels))),
            Err(mut e) => {
                e.value = e.value.with_labels(self.labels);
                Err(e)
            }
            s => s,
        }
    }

    fn catches(&self) -> bool {
        self.inner.catches()
    }

    fn bind(&mut self, node: NodeId, site: u32) {
        self.inner.bind(node, site);
    }
}

// ---- think.vote, think.self_consistency ----

/// A sample that returned: its index, key and value.
#[derive(Debug, Clone)]
struct Sample {
    index: i64,
    key: Value,
    value: Value,
}

/// `Vote { winner, key, counts, agreement, failures }` over the samples, grouped by key in
/// order of their first member's index; the largest group wins, ties to the earliest.
fn tally(cx: &Cx<'_>, mut samples: Vec<Sample>, failures: i64) -> Result<Value, RtError> {
    samples.sort_by_key(|s| s.index);
    let mut groups: Vec<(usize, i64)> = Vec::new(); // (first sample, count)
    let mut work = 0u64;
    for (i, s) in samples.iter().enumerate() {
        work = work.saturating_add(s.key.weight().saturating_mul(groups.len() as u64 + 1));
        match groups
            .iter_mut()
            .find(|(f, _)| crate::ops::eq(&samples[*f].key, &s.key))
        {
            Some(g) => g.1 += 1,
            None => groups.push((i, 1)),
        }
    }
    let _ = work;
    let Some(&(first, count)) =
        groups
            .iter()
            .fold(None, |best: Option<&(usize, i64)>, g| match best {
                Some(b) if b.1 >= g.1 => Some(b),
                _ => Some(g),
            })
    else {
        return Err(bad(cx, "a vote with no candidates", Labels::NONE));
    };
    let keys = samples.iter().fold(Labels::NONE, |l, s| l | s.key.quick());
    let mut counts = Map::empty();
    for (f, n) in &groups {
        counts = counts
            .insert(cx.heap, samples[*f].key.clone(), Value::int(*n))
            .map_err(|f| fault(cx, f))?;
    }
    #[allow(clippy::cast_precision_loss, reason = "a share")]
    let agreement = count as f64 / samples.len() as f64;
    let w = &samples[first];
    rec(
        cx.heap,
        vec![
            ("winner", w.value.clone().with_labels(keys)),
            ("key", w.key.clone()),
            ("counts", Value::new_map(counts).with_labels(keys)),
            ("agreement", Value::float(agreement).with_labels(keys)),
            ("failures", Value::int(failures)),
        ],
    )
    .map(|v| v.with_labels(keys))
    .map_err(|f| fault(cx, f))
}

/// `think.vote(candidates, key)`.
pub(crate) fn vote(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let xs = at(args, 0).unwrap_or_default();
    let items = xs.elements().unwrap_or_default();
    if items.is_empty() {
        return Err(bad(cx, "`think.vote` needs candidates", xs.quick()));
    }
    let own = xs.labels();
    Ok(Box::new(Labelling::new(Keyed {
        key: at(args, 1).unwrap_or_default(),
        pending: items
            .into_iter()
            .map(|x| x.with_labels(own))
            .enumerate()
            .collect(),
        done: Vec::new(),
        current: None,
        failures: 0,
        first_error: None,
        charged: false,
    })))
}

/// Calls `key` on each sample, then tallies.
#[derive(Debug)]
struct Keyed {
    key: Value,
    pending: std::collections::VecDeque<(usize, Value)>,
    done: Vec<Sample>,
    current: Option<(usize, Value)>,
    failures: i64,
    first_error: Option<Value>,
    /// The grouping's comparisons were charged.
    charged: bool,
}

impl Keyed {
    fn go(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if let Some((i, v)) = self.pending.pop_front() {
            self.current = Some((i, v.clone()));
            return Ok(TaskStep::Call(self.key.clone(), vec![v]));
        }
        if self.done.is_empty() {
            return Err(match self.first_error.take() {
                Some(e) => reraise(e),
                None => bad(cx, "a vote with no candidates", Labels::NONE),
            });
        }
        if !self.charged {
            // Grouping compares each key with each group's: charged before it runs.
            self.charged = true;
            let w: u64 = self.done.iter().map(|s| s.key.weight()).sum();
            return Ok(TaskStep::Charge(
                w.saturating_mul(self.done.len() as u64).div_ceil(64),
            ));
        }
        let samples = std::mem::take(&mut self.done);
        Ok(TaskStep::Done(tally(cx, samples, self.failures)?))
    }
}

impl Task for Keyed {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start | Resume::Charged => self.go(cx),
            Resume::Value(k) => {
                if let Some((i, v)) = self.current.take() {
                    self.done.push(Sample {
                        index: i64::try_from(i).unwrap_or(0),
                        key: k,
                        value: v,
                    });
                }
                self.go(cx)
            }
            Resume::Raised(e) => Err(e),
        }
    }
}

/// `think.self_consistency(n, sample, key, parallel, early_stop)`.
pub(crate) fn self_consistency(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let n = int_arg(cx, args, 0, 1, 1, MAX_SAMPLES, "n")?;
    Ok(Box::new(Labelling::new(Sampling::new(
        n,
        args,
        bool_arg(args, 4, false),
        None,
        false,
    ))))
}

/// `think.best_of(n, sample, score, parallel, early_stop, good_enough)`.
pub(crate) fn best_of(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let n = int_arg(cx, args, 0, 1, 1, MAX_SAMPLES, "n")?;
    let early = bool_arg(args, 4, false);
    let good = at(args, 5)
        .filter(|g| !g.is_none())
        .and_then(|g| float_of(&g));
    if early && good.is_none() {
        return Err(bad(
            cx,
            "`think.best_of` with `early_stop` needs `good_enough`",
            Labels::NONE,
        ));
    }
    Ok(Box::new(Labelling::new(Sampling::new(
        n, args, early, good, true,
    ))))
}

/// Sampling `n` times, then a vote (`self_consistency`) or the best score (`best_of`).
///
/// The samples run in **batches**, each a `par_map_settled`-like construct of its own (so its
/// branches are admitted, keyed and taped like a program's), and each sample is measured
/// (`key` or `score`) in sample order once its batch has settled. Without `early_stop` there is
/// one batch of `n` (or, without `parallel`, batches of one). With `early_stop`, batches of
/// `n − m` for a vote (`m` the strict majority of `n`; at most `⌈n / 2⌉` for `best_of`), or of
/// one without `parallel`; after each batch the stop rule is checked, so the samples after the
/// stop never start and make no model call. The batches make the number of calls the same
/// whatever the completion order, live and in replay.
#[derive(Debug)]
struct Sampling {
    n: u32,
    sample: Value,
    measure: Value,
    batch: u32,
    early: bool,
    good: Option<f64>,
    best: bool,
    node: NodeId,
    /// Samples started so far.
    started: u32,
    /// The current batch's returned samples, waiting to be measured (index, value).
    to_measure: std::collections::VecDeque<(i64, Value)>,
    measuring: Option<(i64, Value)>,
    samples: Vec<Sample>,
    failures: i64,
    first_error: Option<Value>,
    labels: Labels,
    charging: bool,
}

impl Sampling {
    fn new(n: i64, args: &Args, early: bool, good: Option<f64>, best: bool) -> Sampling {
        let n = u32::try_from(n).unwrap_or(1);
        let parallel = bool_arg(args, 3, true);
        let batch = match (parallel, early) {
            (false, _) => 1,
            (true, false) => n,
            (true, true) if best => n.div_ceil(2),
            (true, true) => n - (n / 2 + 1),
        }
        .max(1);
        Sampling {
            n,
            sample: at(args, 1).unwrap_or_default(),
            measure: at(args, 2).unwrap_or_default(),
            batch,
            early,
            good,
            best,
            node: 0,
            started: 0,
            to_measure: std::collections::VecDeque::new(),
            measuring: None,
            samples: Vec::new(),
            failures: 0,
            first_error: None,
            labels: Labels::NONE,
            charging: false,
        }
    }

    /// Starts the next batch, or ends.
    fn next_batch(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.started >= self.n || (self.early && self.stop()) {
            return self.finish(cx);
        }
        let k = self.batch.min(self.n - self.started);
        self.started += k;
        Ok(TaskStep::Fork(Box::new(Fork {
            node: self.node,
            kind: ForkKind::Settled,
            thunks: vec![self.sample.clone(); k as usize],
            limit: None,
            own: Labels::NONE,
            fold: None,
        })))
    }

    /// Whether the stop rule holds over the samples measured so far.
    fn stop(&self) -> bool {
        if self.best {
            let g = self.good.unwrap_or(f64::INFINITY);
            return self
                .samples
                .iter()
                .any(|s| float_of(&s.key).is_some_and(|x| x >= g));
        }
        self.samples.iter().any(|s| {
            let same = self
                .samples
                .iter()
                .filter(|o| crate::ops::eq(&o.key, &s.key))
                .count() as u64;
            same.saturating_mul(2) > u64::from(self.n)
        })
    }

    /// Measures the next returned sample of the batch, or starts the next batch.
    #[allow(clippy::unnecessary_wraps, reason = "the shape of every step")]
    fn next_measure(&mut self, _cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if let Some((i, v)) = self.to_measure.pop_front() {
            self.measuring = Some((i, v.clone()));
            return Ok(TaskStep::Call(self.measure.clone(), vec![v]));
        }
        // The stop rule compares every pair of keys: charged before it runs.
        let w: u64 = self.samples.iter().map(|s| s.key.weight()).sum();
        self.charging = true;
        Ok(TaskStep::Charge(
            w.saturating_mul(self.samples.len() as u64).div_ceil(64),
        ))
    }

    fn finish(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.samples.is_empty() {
            return Err(match self.first_error.take() {
                Some(e) => reraise(e),
                None => bad(cx, "no samples", Labels::NONE),
            });
        }
        let samples = std::mem::take(&mut self.samples);
        let v = if self.best {
            best(cx, samples, self.failures)?
        } else {
            tally(cx, samples, self.failures)?
        };
        Ok(TaskStep::Done(v.with_labels(self.labels)))
    }
}

/// `Scored { value, score, reasons, samples }` of the highest-scoring sample (the first on
/// ties); `samples` is the number taken, failures included.
fn best(cx: &Cx<'_>, mut samples: Vec<Sample>, failures: i64) -> Result<Value, RtError> {
    samples.sort_by_key(|s| s.index);
    let mut top: Option<(f64, &Sample)> = None;
    for s in &samples {
        let Some(score) = float_of(&s.key) else {
            return Err(bad(cx, "a score that is not a number", s.key.quick()));
        };
        if top.is_none_or(|(t, _)| score > t) {
            top = Some((score, s));
        }
    }
    let (score, s) = top.ok_or_else(|| bad(cx, "no samples", Labels::NONE))?;
    let labels = samples.iter().fold(Labels::NONE, |l, s| l | s.key.quick());
    rec(
        cx.heap,
        vec![
            ("value", s.value.clone().with_labels(labels)),
            ("score", Value::float(score).with_labels(labels)),
            ("reasons", Value::none()),
            (
                "samples",
                Value::int(
                    i64::try_from(samples.len())
                        .unwrap_or(i64::MAX)
                        .saturating_add(failures),
                ),
            ),
        ],
    )
    .map(|v| v.with_labels(labels))
    .map_err(|f| fault(cx, f))
}

impl Task for Sampling {
    fn bind(&mut self, node: NodeId, _site: u32) {
        self.node = node;
    }

    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.next_batch(cx),
            Resume::Value(v) => {
                self.labels |= v.quick();
                if let Some((i, s)) = self.measuring.take() {
                    self.samples.push(Sample {
                        index: i,
                        key: v,
                        value: s,
                    });
                    return self.next_measure(cx);
                }
                // A batch settled: its samples that returned are measured in order.
                let settled = v.elements().map_or(0, |e| e.len());
                let first = i64::from(self.started) - i64::try_from(settled).unwrap_or(0);
                for (k, r) in v.elements().unwrap_or_default().iter().enumerate() {
                    let index = first + i64::try_from(k).unwrap_or(0);
                    match result_of(cx.p, r) {
                        Ok(x) => self.to_measure.push_back((index, x)),
                        Err(e) => {
                            self.failures += 1;
                            if self.first_error.is_none() {
                                self.first_error = Some(e);
                            }
                        }
                    }
                }
                self.next_measure(cx)
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged if self.charging => {
                self.charging = false;
                self.next_batch(cx)
            }
            Resume::Charged => Err(bad(cx, "sampling resumed out of order", Labels::NONE)),
        }
    }
}

// ---- think.debate ----

/// `think.debate(question, sides, judge, rounds)`.
pub(crate) fn debate(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let sides = at(args, 1).unwrap_or_default();
    let list = sides.elements().unwrap_or_default();
    if list.len() < 2 {
        return Err(bad(
            cx,
            "`think.debate` needs at least 2 sides",
            sides.quick(),
        ));
    }
    let rounds = int_arg(cx, args, 3, 2, 1, MAX_DEBATE_ROUNDS, "rounds")?;
    Ok(Box::new(Labelling::new(Debate {
        question: at(args, 0).unwrap_or_default(),
        sides: list,
        judge: at(args, 2).unwrap_or_default(),
        rounds,
        record: Vec::new(),
        node: 0,
        judged: false,
        record_value: None,
    })))
}

#[derive(Debug)]
struct Debate {
    question: Value,
    sides: Vec<Value>,
    judge: Value,
    rounds: i64,
    record: Vec<Value>,
    node: NodeId,
    judged: bool,
    record_value: Option<Value>,
}

impl Debate {
    fn record(&self, cx: &Cx<'_>) -> Result<Value, RtError> {
        let rounds = list(cx, self.record.clone(), Labels::NONE)?;
        rec(
            cx.heap,
            vec![("question", self.question.clone()), ("rounds", rounds)],
        )
        .map_err(|f| fault(cx, f))
    }

    fn round(&self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        let r = i64::try_from(self.record.len()).unwrap_or(0) + 1;
        let turn = rec(
            cx.heap,
            vec![
                ("question", self.question.clone()),
                ("round", Value::int(r)),
                ("record", self.record(cx)?),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        let mut thunks = Vec::with_capacity(self.sides.len());
        for s in &self.sides {
            thunks.push(
                Value::new_native(cx.heap, NativeKind::Bind, vec![s.clone(), turn.clone()])
                    .map_err(|f| fault(cx, f))?,
            );
        }
        Ok(TaskStep::Fork(Box::new(Fork {
            node: self.node,
            kind: ForkKind::All,
            thunks,
            limit: None,
            own: Labels::NONE,
            fold: None,
        })))
    }
}

impl Task for Debate {
    fn bind(&mut self, node: NodeId, _site: u32) {
        self.node = node;
    }

    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.round(cx),
            Resume::Value(v) if self.judged => {
                let record = self.record_value.take().unwrap_or_default();
                let r = rec(
                    cx.heap,
                    vec![
                        ("record", record),
                        ("verdict", v),
                        ("winner", Value::none()),
                    ],
                )
                .map_err(|f| fault(cx, f))?;
                Ok(TaskStep::Done(r))
            }
            Resume::Value(arguments) => {
                self.record.push(arguments);
                if i64::try_from(self.record.len()).unwrap_or(i64::MAX) < self.rounds {
                    return self.round(cx);
                }
                self.judged = true;
                let record = self.record(cx)?;
                self.record_value = Some(record.clone());
                Ok(TaskStep::Call(self.judge.clone(), vec![record]))
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged => Err(bad(cx, "a debate resumed out of order", Labels::NONE)),
        }
    }
}

// ---- think.refine, think.until ----

/// A `Stop` record's fields.
#[derive(Debug, Clone)]
struct Stopping {
    max_rounds: i64,
    until: Option<Value>,
    no_progress: Option<i64>,
    converged: Option<f64>,
}

fn stopping(cx: &Cx<'_>, stop: Option<&Value>, default_max: i64) -> Result<Stopping, RtError> {
    let f = |n: &str| stop.and_then(|s| s.field(n)).filter(|v| !v.is_none());
    let max_rounds = match f("max_rounds") {
        Some(m) => match m.as_int() {
            Some(x) if (1..=MAX_ROUNDS).contains(&x) => x,
            _ => {
                return Err(bad(
                    cx,
                    &format!("`max_rounds` must be from 1 to {MAX_ROUNDS}"),
                    m.quick(),
                ));
            }
        },
        None => default_max,
    };
    Ok(Stopping {
        max_rounds,
        until: f("until"),
        no_progress: f("no_progress").and_then(|v| v.as_int()),
        converged: f("converged").and_then(|v| float_of(&v)),
    })
}

/// `think.refine(draft, critique, revise, stop)`.
pub(crate) fn refine(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let stop = stopping(cx, at(args, 3).as_ref(), 3)?;
    Ok(Box::new(Labelling::new(Refine {
        value: at(args, 0).unwrap_or_default(),
        critique: at(args, 1).unwrap_or_default(),
        revise: at(args, 2).unwrap_or_default(),
        stop,
        rounds: 0,
        history: Vec::new(),
        st: RefineSt::Critique,
    })))
}

#[derive(Debug)]
enum RefineSt {
    Critique,
    /// Asked `until` about the critique.
    Until(Value),
    Revise,
}

#[derive(Debug)]
struct Refine {
    value: Value,
    critique: Value,
    revise: Value,
    stop: Stopping,
    rounds: i64,
    history: Vec<Value>,
    st: RefineSt,
}

impl Refine {
    fn done(&mut self, cx: &Cx<'_>, why: &str) -> Result<TaskStep, RtError> {
        let history = list(cx, std::mem::take(&mut self.history), Labels::NONE)?;
        let r = rec(
            cx.heap,
            vec![
                ("value", self.value.clone()),
                ("rounds", Value::int(self.rounds)),
                ("history", history),
                (
                    "stopped",
                    unit(cx.p, "StopReason", why).map_err(|f| fault(cx, f))?,
                ),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    fn after_critique(&mut self, cx: &mut Cx<'_>, c: &Value) -> Result<TaskStep, RtError> {
        if c.field("pass").and_then(|p| p.as_bool()) == Some(true) {
            return self.done(cx, "until");
        }
        if self.rounds >= self.stop.max_rounds {
            return self.done(cx, "max_rounds");
        }
        self.st = RefineSt::Revise;
        Ok(TaskStep::Call(
            self.revise.clone(),
            vec![self.value.clone(), c.clone()],
        ))
    }
}

impl Task for Refine {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => {
                self.rounds = 1;
                return Ok(TaskStep::Call(
                    self.critique.clone(),
                    vec![self.value.clone()],
                ));
            }
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => return Err(bad(cx, "refine resumed out of order", Labels::NONE)),
        };
        match std::mem::replace(&mut self.st, RefineSt::Critique) {
            RefineSt::Critique => {
                self.history.push(v.clone());
                if let Some(u) = self.stop.until.clone() {
                    self.st = RefineSt::Until(v);
                    return Ok(TaskStep::Call(u, vec![round(cx, self.rounds, None)?]));
                }
                self.after_critique(cx, &v)
            }
            RefineSt::Until(c) => {
                if v.as_bool() == Some(true) {
                    return self.done(cx, "until");
                }
                self.after_critique(cx, &c)
            }
            RefineSt::Revise => {
                self.value = v;
                self.rounds += 1;
                Ok(TaskStep::Call(
                    self.critique.clone(),
                    vec![self.value.clone()],
                ))
            }
        }
    }
}

/// `think.until(init, step, stop, score)`.
pub(crate) fn until(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let stop = stopping(cx, at(args, 2).as_ref(), MAX_ROUNDS)?;
    Ok(Box::new(Labelling::new(Until {
        value: at(args, 0).unwrap_or_default(),
        step: at(args, 1).unwrap_or_default(),
        score: at(args, 3).filter(|s| !s.is_none()),
        stop,
        rounds: 0,
        best: None,
        last_score: None,
        since_best: 0,
        st: 0,
        pending_score: None,
    })))
}

#[derive(Debug)]
struct Until {
    value: Value,
    step: Value,
    score: Option<Value>,
    stop: Stopping,
    rounds: i64,
    best: Option<(f64, Value)>,
    last_score: Option<f64>,
    since_best: i64,
    /// 0 stepping, 1 scoring, 2 asking `until`.
    st: u8,
    pending_score: Option<f64>,
}

impl Until {
    fn done(&self, cx: &Cx<'_>, why: &str) -> Result<TaskStep, RtError> {
        let value = match &self.best {
            Some((_, v)) => v.clone(),
            None => self.value.clone(),
        };
        let best_score = self
            .best
            .as_ref()
            .map_or_else(Value::none, |(s, _)| Value::float(*s));
        let r = rec(
            cx.heap,
            vec![
                ("value", value),
                ("rounds", Value::int(self.rounds)),
                (
                    "stopped",
                    unit(cx.p, "StopReason", why).map_err(|f| fault(cx, f))?,
                ),
                ("best_score", best_score),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    /// After a round is measured: the stop criteria, in order.
    fn decide(&mut self, cx: &mut Cx<'_>, score: Option<f64>) -> Result<TaskStep, RtError> {
        if let Some(u) = self.stop.until.clone() {
            self.st = 2;
            self.pending_score = score;
            return Ok(TaskStep::Call(u, vec![round(cx, self.rounds, score)?]));
        }
        self.rest(cx, score)
    }

    fn rest(&mut self, cx: &mut Cx<'_>, score: Option<f64>) -> Result<TaskStep, RtError> {
        if let (Some(c), Some(s), Some(prev)) = (self.stop.converged, score, self.last_score)
            && (s - prev).abs() < c
        {
            return self.done(cx, "converged");
        }
        if let Some(k) = self.stop.no_progress
            && score.is_some()
            && self.since_best >= k
        {
            return self.done(cx, "no_progress");
        }
        self.last_score = score.or(self.last_score);
        if self.rounds >= self.stop.max_rounds {
            return self.done(cx, "max_rounds");
        }
        self.st = 0;
        Ok(TaskStep::Call(self.step.clone(), vec![self.value.clone()]))
    }
}

impl Task for Until {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => {
                return Ok(TaskStep::Call(self.step.clone(), vec![self.value.clone()]));
            }
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => return Err(bad(cx, "until resumed out of order", Labels::NONE)),
        };
        match self.st {
            0 => {
                self.rounds += 1;
                self.value = v;
                match &self.score {
                    Some(s) => {
                        self.st = 1;
                        Ok(TaskStep::Call(s.clone(), vec![self.value.clone()]))
                    }
                    None => self.decide(cx, None),
                }
            }
            1 => {
                let s = float_of(&v)
                    .ok_or_else(|| bad(cx, "a score that is not a number", v.quick()))?;
                if self.best.as_ref().is_none_or(|(b, _)| s > *b) {
                    self.best = Some((s, self.value.clone()));
                    self.since_best = 0;
                } else {
                    self.since_best += 1;
                }
                self.decide(cx, Some(s))
            }
            _ => {
                if v.as_bool() == Some(true) {
                    return self.done(cx, "until");
                }
                let s = self.pending_score.take();
                self.rest(cx, s)
            }
        }
    }
}

// ---- think.check ----

/// `think.check(value, checks)`: every check runs; one that raises fails with its error.
#[allow(
    clippy::unnecessary_wraps,
    reason = "the shape of every task built-in's constructor"
)]
pub(crate) fn check(_cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    Ok(Box::new(Labelling::new(Checks {
        value: at(args, 0).unwrap_or_default(),
        todo: at(args, 1)
            .and_then(|c| c.elements())
            .unwrap_or_default()
            .into(),
        current: None,
        results: Vec::new(),
        passed: true,
    })))
}

#[derive(Debug)]
struct Checks {
    value: Value,
    todo: std::collections::VecDeque<Value>,
    current: Option<Value>,
    results: Vec<Value>,
    passed: bool,
}

impl Checks {
    fn record(&mut self, cx: &Cx<'_>, ok: bool, error: Value) -> Result<(), RtError> {
        let name = self
            .current
            .take()
            .and_then(|c| c.field("name"))
            .unwrap_or_default();
        self.passed &= ok;
        self.results.push(
            rec(
                cx.heap,
                vec![("name", name), ("ok", Value::bool(ok)), ("error", error)],
            )
            .map_err(|f| fault(cx, f))?,
        );
        Ok(())
    }
}

impl Task for Checks {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Value(v) => {
                let ok = v.as_bool() == Some(true);
                self.record(cx, ok, Value::none())?;
            }
            Resume::Raised(e) => self.record(cx, false, e.value)?,
            Resume::Start | Resume::Charged => {}
        }
        if let Some(c) = self.todo.pop_front() {
            let run = c.field("run").unwrap_or_default();
            self.current = Some(c);
            return Ok(TaskStep::Call(run, vec![self.value.clone()]));
        }
        let results = list(cx, std::mem::take(&mut self.results), Labels::NONE)?;
        let r = rec(
            cx.heap,
            vec![("passed", Value::bool(self.passed)), ("results", results)],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    fn catches(&self) -> bool {
        true
    }
}

// ---- search ----

/// `think.beam_search(init, expand, score, width, depth)`: each level's expansions run in
/// parallel.
pub(crate) fn beam_search(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let width = int_arg(cx, args, 3, 3, 1, 64, "width")?;
    let depth = int_arg(cx, args, 4, 4, 0, 64, "depth")?;
    let init = at(args, 0).and_then(|i| i.elements()).unwrap_or_default();
    if init.is_empty() {
        return Err(bad(
            cx,
            "`think.beam_search` needs initial states",
            Labels::NONE,
        ));
    }
    Ok(Box::new(Labelling::new(Beam {
        expand: at(args, 1).unwrap_or_default(),
        score: at(args, 2).unwrap_or_default(),
        width: usize::try_from(width).unwrap_or(3),
        depth,
        level: 0,
        kept: Vec::new(),
        to_score: init.into(),
        scored: Vec::new(),
        current: None,
        node: 0,
        expanding: false,
    })))
}

#[derive(Debug)]
struct Beam {
    expand: Value,
    score: Value,
    width: usize,
    depth: i64,
    level: i64,
    kept: Vec<(f64, Value)>,
    to_score: std::collections::VecDeque<Value>,
    scored: Vec<(f64, Value)>,
    current: Option<Value>,
    node: NodeId,
    expanding: bool,
}

impl Beam {
    fn next(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if let Some(n) = self.to_score.pop_front() {
            self.current = Some(n.clone());
            return Ok(TaskStep::Call(self.score.clone(), vec![n]));
        }
        // A level is scored: keep the best `width`, best first (stable).
        let mut all = std::mem::take(&mut self.scored);
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        all.truncate(self.width);
        if !all.is_empty() {
            self.kept = all;
        }
        if self.level >= self.depth || self.kept.is_empty() {
            return self.done(cx);
        }
        self.level += 1;
        self.expanding = true;
        let mut thunks = Vec::new();
        for (_, n) in &self.kept {
            thunks.push(
                Value::new_native(
                    cx.heap,
                    NativeKind::Bind,
                    vec![self.expand.clone(), n.clone()],
                )
                .map_err(|f| fault(cx, f))?,
            );
        }
        Ok(TaskStep::Fork(Box::new(Fork {
            node: self.node,
            kind: ForkKind::All,
            thunks,
            limit: None,
            own: Labels::NONE,
            fold: None,
        })))
    }

    fn done(&self, cx: &Cx<'_>) -> Result<TaskStep, RtError> {
        let mut out = Vec::new();
        for (s, n) in &self.kept {
            out.push(
                rec(
                    cx.heap,
                    vec![
                        ("value", n.clone()),
                        ("score", Value::float(*s)),
                        ("reasons", Value::none()),
                    ],
                )
                .map_err(|f| fault(cx, f))?,
            );
        }
        Ok(TaskStep::Done(list(cx, out, Labels::NONE)?))
    }
}

impl Task for Beam {
    fn bind(&mut self, node: NodeId, _site: u32) {
        self.node = node;
    }

    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match input {
            Resume::Start => self.next(cx),
            Resume::Value(v) if self.expanding => {
                self.expanding = false;
                for children in v.elements().unwrap_or_default() {
                    self.to_score
                        .extend(children.elements().unwrap_or_default());
                }
                if self.to_score.is_empty() {
                    return self.done(cx);
                }
                self.next(cx)
            }
            Resume::Value(s) => {
                let s = float_of(&s)
                    .ok_or_else(|| bad(cx, "a score that is not a number", s.quick()))?;
                if let Some(n) = self.current.take() {
                    self.scored.push((s, n));
                }
                self.next(cx)
            }
            Resume::Raised(e) => Err(e),
            Resume::Charged => Err(bad(cx, "beam search resumed out of order", Labels::NONE)),
        }
    }
}

/// `think.tree_search(root, expand, score, is_goal, strategy, beam, max_nodes, max_depth)`.
pub(crate) fn tree_search(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let strategy = at(args, 4)
        .and_then(|s| variant_of(cx.p, &s).map(|v| v.1))
        .unwrap_or_else(|| "best_first".to_owned());
    let beam = at(args, 5)
        .filter(|b| !b.is_none())
        .map(|b| {
            b.as_int()
                .filter(|x| *x >= 1)
                .ok_or_else(|| bad(cx, "`beam` must be at least 1", b.quick()))
        })
        .transpose()?;
    let max_nodes = int_arg(cx, args, 6, 64, 1, 100_000, "max_nodes")?;
    let max_depth = int_arg(cx, args, 7, 6, 0, 1_000, "max_depth")?;
    let root = at(args, 0).unwrap_or_default();
    Ok(Box::new(Labelling::new(Tree {
        expand: at(args, 1).unwrap_or_default(),
        score: at(args, 2).unwrap_or_default(),
        is_goal: at(args, 3).unwrap_or_default(),
        strategy,
        beam: beam.and_then(|b| usize::try_from(b).ok()),
        max_nodes,
        max_depth,
        nodes: vec![TNode {
            value: root,
            parent: None,
            depth: 0,
            score: 0.0,
        }],
        frontier: Vec::new(),
        expanded: 0,
        st: TreeSt::Goal(0),
        children: Vec::new(),
        child_scores: Vec::new(),
        expanding: 0,
    })))
}

#[derive(Debug)]
struct TNode {
    value: Value,
    parent: Option<usize>,
    depth: i64,
    score: f64,
}

#[derive(Debug)]
enum TreeSt {
    /// Asked whether node `i` is a goal.
    Goal(usize),
    /// Asked node `i`'s score.
    Score(usize),
    /// Asked for the children of the node being expanded.
    Expand,
}

#[derive(Debug)]
struct Tree {
    expand: Value,
    score: Value,
    is_goal: Value,
    strategy: String,
    beam: Option<usize>,
    max_nodes: i64,
    max_depth: i64,
    nodes: Vec<TNode>,
    frontier: Vec<usize>,
    expanded: i64,
    st: TreeSt,
    /// Children of the node being expanded, waiting for their goal test and score.
    children: Vec<usize>,
    child_scores: Vec<usize>,
    expanding: usize,
}

impl Tree {
    fn result(&self, cx: &Cx<'_>, at: usize, goal: bool, why: &str) -> Result<TaskStep, RtError> {
        let best = if goal {
            at
        } else {
            // The highest-scoring node (the first on ties).
            self.nodes.iter().enumerate().fold(
                0,
                |b, (i, n)| if n.score > self.nodes[b].score { i } else { b },
            )
        };
        let mut path = Vec::new();
        let mut cur = Some(best);
        while let Some(i) = cur {
            path.push(self.nodes[i].value.clone());
            cur = self.nodes[i].parent;
        }
        path.reverse();
        let r = rec(
            cx.heap,
            vec![
                ("best", self.nodes[best].value.clone()),
                ("path", list(cx, path, Labels::NONE)?),
                ("goal_reached", Value::bool(goal)),
                ("expanded", Value::int(self.expanded)),
                (
                    "stopped",
                    unit(cx.p, "SearchStop", why).map_err(|f| fault(cx, f))?,
                ),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }

    /// Picks the next node to expand, by the strategy.
    fn pop(&mut self) -> Option<usize> {
        if self.frontier.is_empty() {
            return None;
        }
        let i = match self.strategy.as_str() {
            "bfs" => 0,
            "dfs" => self.frontier.len() - 1,
            _ => {
                let mut b = 0;
                for (k, n) in self.frontier.iter().enumerate() {
                    if self.nodes[*n].score > self.nodes[self.frontier[b]].score {
                        b = k;
                    }
                }
                b
            }
        };
        Some(self.frontier.remove(i))
    }

    fn step(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        // Children of the last expansion still to test.
        if let Some(&c) = self.children.first() {
            self.st = TreeSt::Goal(c);
            return Ok(TaskStep::Call(
                self.is_goal.clone(),
                vec![self.nodes[c].value.clone()],
            ));
        }
        if !self.child_scores.is_empty() {
            // Keep the best `beam` children of the level, best first.
            let mut kids = std::mem::take(&mut self.child_scores);
            kids.sort_by(|a, b| self.nodes[*b].score.total_cmp(&self.nodes[*a].score));
            if let Some(b) = self.beam {
                kids.truncate(b);
            }
            self.frontier.extend(kids);
        }
        if self.expanded >= self.max_nodes {
            return self.result(cx, 0, false, "max_nodes");
        }
        let Some(n) = self.pop() else {
            return self.result(cx, 0, false, "exhausted");
        };
        if self.nodes[n].depth >= self.max_depth {
            return self.step(cx);
        }
        self.expanded += 1;
        self.expanding = n;
        self.st = TreeSt::Expand;
        Ok(TaskStep::Call(
            self.expand.clone(),
            vec![self.nodes[n].value.clone()],
        ))
    }
}

impl Task for Tree {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => {
                return Ok(TaskStep::Call(
                    self.is_goal.clone(),
                    vec![self.nodes[0].value.clone()],
                ));
            }
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => {
                return Err(bad(cx, "tree search resumed out of order", Labels::NONE));
            }
        };
        match std::mem::replace(&mut self.st, TreeSt::Expand) {
            TreeSt::Goal(i) => {
                if v.as_bool() == Some(true) {
                    return self.result(cx, i, true, "goal");
                }
                self.st = TreeSt::Score(i);
                Ok(TaskStep::Call(
                    self.score.clone(),
                    vec![self.nodes[i].value.clone()],
                ))
            }
            TreeSt::Score(i) => {
                let s = float_of(&v)
                    .ok_or_else(|| bad(cx, "a score that is not a number", v.quick()))?;
                self.nodes[i].score = s;
                if i == 0 {
                    self.frontier.push(0);
                } else {
                    self.children.retain(|c| *c != i);
                    self.child_scores.push(i);
                }
                self.step(cx)
            }
            TreeSt::Expand => {
                let parent = self.expanding;
                let depth = self.nodes[parent].depth + 1;
                for c in v.elements().unwrap_or_default() {
                    self.nodes.push(TNode {
                        value: c,
                        parent: Some(parent),
                        depth,
                        score: 0.0,
                    });
                    self.children.push(self.nodes.len() - 1);
                }
                self.step(cx)
            }
        }
    }
}

/// `think.mcts(root, expand, rollout, iterations, exploration)`: UCT selection, ties by child
/// order, so a run is replayable.
pub(crate) fn mcts(cx: &mut Cx<'_>, args: &Args) -> Result<Box<dyn Task>, RtError> {
    let iterations = int_arg(cx, args, 3, 32, 1, 100_000, "iterations")?;
    let exploration = at(args, 4).and_then(|e| float_of(&e)).unwrap_or(1.4);
    Ok(Box::new(Labelling::new(Mcts {
        expand: at(args, 1).unwrap_or_default(),
        rollout: at(args, 2).unwrap_or_default(),
        iterations,
        exploration,
        nodes: vec![MNode {
            value: at(args, 0).unwrap_or_default(),
            parent: None,
            children: None,
            visits: 0,
            total: 0.0,
        }],
        done: 0,
        expanded: 0,
        leaf: 0,
        expanding: false,
    })))
}

#[derive(Debug)]
struct MNode {
    value: Value,
    parent: Option<usize>,
    children: Option<Vec<usize>>,
    visits: u64,
    total: f64,
}

#[derive(Debug)]
struct Mcts {
    expand: Value,
    rollout: Value,
    iterations: i64,
    exploration: f64,
    nodes: Vec<MNode>,
    done: i64,
    expanded: i64,
    leaf: usize,
    expanding: bool,
}

impl Mcts {
    #[allow(clippy::cast_precision_loss, reason = "visit counts")]
    fn select(&self) -> usize {
        let mut i = 0;
        while let Some(kids) = &self.nodes[i].children {
            if kids.is_empty() {
                return i;
            }
            let parent = self.nodes[i].visits.max(1) as f64;
            let mut best = kids[0];
            let mut best_u = f64::NEG_INFINITY;
            for &k in kids {
                let n = &self.nodes[k];
                let u = if n.visits == 0 {
                    f64::INFINITY
                } else {
                    n.total / n.visits as f64
                        + self.exploration * (parent.ln() / n.visits as f64).sqrt()
                };
                if u > best_u {
                    best_u = u;
                    best = k;
                }
            }
            i = best;
            if self.nodes[i].visits == 0 {
                return i;
            }
        }
        i
    }

    fn iterate(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        if self.done >= self.iterations {
            return self.finish(cx);
        }
        let i = self.select();
        self.leaf = i;
        if self.nodes[i].children.is_none() {
            self.expanding = true;
            self.expanded += 1;
            return Ok(TaskStep::Call(
                self.expand.clone(),
                vec![self.nodes[i].value.clone()],
            ));
        }
        Ok(TaskStep::Call(
            self.rollout.clone(),
            vec![self.nodes[i].value.clone()],
        ))
    }

    fn finish(&self, cx: &Cx<'_>) -> Result<TaskStep, RtError> {
        let kids = self.nodes[0].children.clone().unwrap_or_default();
        let best = kids
            .iter()
            .fold(None, |b: Option<usize>, &k| match b {
                Some(x) if self.nodes[x].visits >= self.nodes[k].visits => Some(x),
                _ => Some(k),
            })
            .unwrap_or(0);
        let mut path = vec![self.nodes[0].value.clone()];
        if best != 0 {
            path.push(self.nodes[best].value.clone());
        }
        let r = rec(
            cx.heap,
            vec![
                ("best", self.nodes[best].value.clone()),
                ("path", list(cx, path, Labels::NONE)?),
                ("goal_reached", Value::bool(false)),
                ("expanded", Value::int(self.expanded)),
                (
                    "stopped",
                    unit(cx.p, "SearchStop", "iterations").map_err(|f| fault(cx, f))?,
                ),
            ],
        )
        .map_err(|f| fault(cx, f))?;
        Ok(TaskStep::Done(r))
    }
}

impl Task for Mcts {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let v = match input {
            Resume::Start => return self.iterate(cx),
            Resume::Value(v) => v,
            Resume::Raised(e) => return Err(e),
            Resume::Charged => return Err(bad(cx, "mcts resumed out of order", Labels::NONE)),
        };
        if self.expanding {
            self.expanding = false;
            let i = self.leaf;
            let mut kids = Vec::new();
            for c in v.elements().unwrap_or_default() {
                self.nodes.push(MNode {
                    value: c,
                    parent: Some(i),
                    children: None,
                    visits: 0,
                    total: 0.0,
                });
                kids.push(self.nodes.len() - 1);
            }
            let target = kids.first().copied().unwrap_or(i);
            self.nodes[i].children = Some(kids);
            self.leaf = target;
            return Ok(TaskStep::Call(
                self.rollout.clone(),
                vec![self.nodes[target].value.clone()],
            ));
        }
        let r = float_of(&v)
            .filter(|r| (0.0..=1.0).contains(r))
            .ok_or_else(|| bad(cx, "a rollout must return a value from 0 to 1", v.quick()))?;
        let mut cur = Some(self.leaf);
        while let Some(i) = cur {
            self.nodes[i].visits += 1;
            self.nodes[i].total += r;
            cur = self.nodes[i].parent;
        }
        self.done += 1;
        self.iterate(cx)
    }
}

// ---- think.uncertainty ----

/// `think.uncertainty(keys)`: the entropy of the keys' distribution over `ln(n)`, 0 when all
/// are equal and 1 when all differ.
pub(crate) fn uncertainty(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let xs = at(args, 0).unwrap_or_default();
    let items = xs.elements().unwrap_or_default();
    if items.is_empty() {
        return Err(bad(cx, "`think.uncertainty` needs keys", xs.quick()));
    }
    let labels = items.iter().fold(xs.quick(), |l, k| l | k.quick());
    let mut groups: Vec<(Value, u64)> = Vec::new();
    for k in &items {
        cx.work += k.weight() * (groups.len() as u64 + 1);
        match groups.iter_mut().find(|(g, _)| crate::ops::eq(g, k)) {
            Some(g) => g.1 += 1,
            None => groups.push((k.clone(), 1)),
        }
    }
    #[allow(clippy::cast_precision_loss, reason = "counts")]
    let n = items.len() as f64;
    let h: f64 = groups
        .iter()
        .map(|(_, c)| {
            #[allow(clippy::cast_precision_loss, reason = "counts")]
            let p = *c as f64 / n;
            -p * p.ln()
        })
        .sum();
    // Grouping compared each key with each group's.
    cx.debit = cx.debit.saturating_add(cx.work.div_ceil(64));
    let u = if groups.len() < 2 {
        0.0
    } else if groups.len() == items.len() {
        1.0
    } else {
        (h / n.ln()).clamp(0.0, 1.0)
    };
    Ok(Value::float(u).with_labels(labels))
}

// ---- think.consensus, think.confidence (model-asking) ----

/// `think.consensus(answers, method, show, opts)`: `majority` and `unanimous` group the
/// answers by their `show` texts; `judge` asks a model to pick one.
#[derive(Debug)]
pub(crate) struct Consensus {
    answers: Vec<Value>,
    shown: Vec<Value>,
    show: Value,
    method: String,
    heap: Heap,
    /// The grouping's comparisons.
    work: u64,
}

impl Consensus {
    pub(crate) fn new(c: &Ctx, heap: Heap) -> Result<Consensus, RtError> {
        let answers = arg(c, "answers")
            .and_then(|a| a.elements())
            .unwrap_or_default();
        if answers.is_empty() {
            return Err(invalid(c, "`think.consensus` needs answers", Labels::NONE));
        }
        let method = arg(c, "method")
            .and_then(|m| variant_of(&c.p, &m).map(|v| v.1))
            .unwrap_or_else(|| "majority".to_owned());
        Ok(Consensus {
            answers,
            shown: Vec::new(),
            show: arg(c, "show").unwrap_or_default(),
            method,
            heap,
            work: 0,
        })
    }

    fn result(
        &self,
        c: &Ctx,
        value: Option<usize>,
        agreed: bool,
        members: &[bool],
    ) -> Result<Next, RtError> {
        let dissent: Vec<Value> = self
            .answers
            .iter()
            .zip(members)
            .filter(|(_, m)| !**m)
            .map(|(a, _)| a.clone())
            .collect();
        let labels = self.shown.iter().fold(Labels::NONE, |l, s| l | s.quick());
        let r = rec(
            &self.heap,
            vec![
                (
                    "value",
                    value.map_or_else(Value::none, |i| self.answers[i].clone()),
                ),
                ("agreed", Value::bool(agreed).with_labels(labels)),
                (
                    "dissent",
                    Value::list(dissent)
                        .map_err(|f| util::fault(c, f, labels))?
                        .with_labels(labels),
                ),
            ],
        )
        .map_err(|f| util::fault(c, f, labels))?;
        Ok(Next::Done(r.with_labels(labels)))
    }
}

impl Job for Consensus {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        if self.show.is_none() || matches!(self.show.repr, crate::value::Repr::Unit) {
            // The default `show` is `text.show`.
            self.shown = self
                .answers
                .iter()
                .map(|a| Value::text(&util::text_of(&c.p, a)).with_labels(a.quick()))
                .collect();
            return self.after(c);
        }
        Ok(Next::Call(self.show.clone(), vec![self.answers[0].clone()]))
    }

    fn called(&mut self, _: &mut Cx<'_>, c: &Ctx, v: Value) -> Result<Next, RtError> {
        self.shown.push(v);
        if self.shown.len() < self.answers.len() {
            return Ok(Next::Call(
                self.show.clone(),
                vec![self.answers[self.shown.len()].clone()],
            ));
        }
        self.after(c)
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        Ok(j.clone())
    }

    fn extra_steps(&self) -> u64 {
        self.work
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let n = self.answers.len();
        let i = super::jobs::json_int(&r.value)
            .and_then(|i| usize::try_from(i).ok())
            .filter(|i| (1..=n).contains(i))
            .ok_or_else(|| {
                util::mismatch(
                    c,
                    &[format!("/: an answer number from 1 to {n}")],
                    r.value.quick(),
                )
            })?;
        let members: Vec<bool> = (0..n).map(|k| k == i - 1).collect();
        self.result(c, Some(i - 1), true, &members)
    }
}

impl Consensus {
    fn after(&mut self, c: &Ctx) -> Result<Next, RtError> {
        let n = self.answers.len();
        if self.method == "judge" {
            let schema = "{\"type\":\"integer\"}".to_owned();
            let mut pr = Prompt::new(&c.p, &c.builtin)
                .map_err(|e| util::render_error(c, e, Labels::NONE))?;
            let r = (|| {
                pr.part("instruct", &[], Labels::NONE)?;
                for (i, s) in self.shown.iter().enumerate() {
                    pr.data(&format!("answer {}", i + 1), s)?;
                }
                pr.schema(&schema)?;
                pr.finish()
            })()
            .map_err(|e| util::render_error(c, e, Labels::NONE))?;
            return Ok(Next::Ask(Req::json(r, schema, Decode::Custom)));
        }
        // Group by shown text; the largest group (the first on ties). Each text is compared
        // with every other.
        let w: u64 = self.shown.iter().map(Value::weight).sum();
        self.work = w.saturating_mul(n as u64).div_ceil(64);
        let mut best: (usize, usize) = (0, 0);
        for i in 0..n {
            let count = self
                .shown
                .iter()
                .filter(|s| crate::ops::eq(s, &self.shown[i]))
                .count();
            if count > best.1 {
                best = (i, count);
            }
        }
        let members: Vec<bool> = self
            .shown
            .iter()
            .map(|s| crate::ops::eq(s, &self.shown[best.0]))
            .collect();
        let agreed = if self.method == "unanimous" {
            best.1 == n
        } else {
            best.1 * 2 > n
        };
        self.result(c, agreed.then_some(best.0), agreed, &members)
    }
}

/// `think.confidence(question, answer, method, n, opts)`.
#[derive(Debug)]
pub(crate) struct Confidence {
    method: String,
    n: usize,
    answers: Vec<String>,
    heap: Heap,
    req: Option<Req>,
}

impl Confidence {
    pub(crate) fn new(c: &Ctx, heap: Heap) -> Result<Confidence, RtError> {
        let method = arg(c, "method")
            .and_then(|m| variant_of(&c.p, &m).map(|v| v.1))
            .unwrap_or_else(|| "self_report".to_owned());
        let n = util::int_in(c, "n", 5, 1, 64)?;
        let q = arg(c, "question").unwrap_or_default();
        let a = arg(c, "answer").unwrap_or_default();
        let render = |samples: bool| -> Result<(crate::prompt::Rendered, u64), RenderErrorFor> {
            let mut pr = Prompt::new(&c.p, &c.builtin)?;
            if !samples {
                pr.part("instruct", &[], Labels::NONE)?;
            }
            pr.data("question", &q)?;
            if !samples {
                pr.data("answer", &a)?;
            }
            pr.finish()
        };
        let req = match method.as_str() {
            "samples" => {
                let mut r =
                    Req::text(render(true).map_err(|e| util::render_error(c, e, Labels::NONE))?);
                r.temperature = Some(0.8);
                r
            }
            "logprob" => {
                let mut r =
                    Req::text(render(false).map_err(|e| util::render_error(c, e, Labels::NONE))?);
                r.out = super::ask::Out::Tokens;
                r
            }
            _ => Req::json(
                render(false).map_err(|e| util::render_error(c, e, Labels::NONE))?,
                "{\"type\":\"number\",\"minimum\":0,\"maximum\":1}".to_owned(),
                Decode::Custom,
            ),
        };
        Ok(Confidence {
            method,
            n: usize::try_from(n).unwrap_or(5),
            answers: Vec::new(),
            heap,
            req: Some(req),
        })
    }

    fn done(&self, c: &Ctx, value: f64, labels: Labels) -> Result<Next, RtError> {
        let m =
            unit(&c.p, "ConfidenceMethod", &self.method).map_err(|f| util::fault(c, f, labels))?;
        let r = rec(
            &self.heap,
            vec![
                (
                    "value",
                    Value::float(value.clamp(0.0, 1.0)).with_labels(labels),
                ),
                ("method", m),
            ],
        )
        .map_err(|f| util::fault(c, f, labels))?;
        Ok(Next::Done(r))
    }
}

type RenderErrorFor = crate::prompt::RenderError;

fn normal(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Job for Confidence {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .clone()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        match super::jobs::json_num(j) {
            Some(x) if (0.0..=1.0).contains(&x) => Ok(Value::float(x).with_labels(j.quick())),
            _ => Err(vec!["/: a number from 0 to 1".to_owned()]),
        }
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let labels = r.text.quick();
        match self.method.as_str() {
            "samples" => {
                self.answers
                    .push(normal(r.text.as_text().unwrap_or_default()));
                if self.answers.len() < self.n {
                    return self
                        .req
                        .clone()
                        .map(Next::Ask)
                        .ok_or_else(|| invalid(c, "lost", labels));
                }
                let want = normal(
                    arg(c, "answer")
                        .and_then(|a| a.as_text().map(str::to_owned))
                        .as_deref()
                        .unwrap_or(""),
                );
                #[allow(clippy::cast_precision_loss, reason = "a share")]
                let share =
                    self.answers.iter().filter(|a| **a == want).count() as f64 / self.n as f64;
                self.done(c, share, labels)
            }
            "logprob" => {
                let tokens = r.tokens.and_then(|t| t.elements()).unwrap_or_default();
                if tokens.is_empty() {
                    return Err(raise(
                        &c.p,
                        Kind::Unsupported,
                        "no token log probabilities",
                        labels,
                        c.loc,
                    ));
                }
                #[allow(clippy::cast_precision_loss, reason = "a mean")]
                let mean = tokens
                    .iter()
                    .map(|t| {
                        t.field("logprob")
                            .and_then(|l| l.as_float())
                            .unwrap_or(f64::NEG_INFINITY)
                            .exp()
                    })
                    .sum::<f64>()
                    / tokens.len() as f64;
                self.done(c, mean, labels)
            }
            _ => self.done(c, r.value.as_float().unwrap_or(0.0), labels),
        }
    }
}

// ---- think.needs_lookup ----

/// The key of a closed-book answer that says the model does not know.
const ABSTAIN: &str = "unknown";

/// A closed-book answer's key: its text with whitespace runs made one space, trimmed,
/// lower-cased, and one trailing full stop dropped.
fn lookup_key(s: &str) -> String {
    let mut k = normal(s);
    if k.ends_with('.') {
        k.pop();
        k.truncate(k.trim_end().len());
    }
    k
}

/// A closed-book answer: its key, its text, and its confidence (`exp(mean logprob)` over its
/// tokens), when log probabilities were asked for and its tokens spell it.
#[derive(Debug)]
struct Closed {
    key: String,
    text: String,
    confidence: Option<f64>,
}

/// `think.needs_lookup(question, n, max_uncertainty, min_confidence, opts)`: `n` closed-book
/// answers to the question, one call each at temperature 0.8, grouped by key; the lookup is
/// needed when the most common answer is the abstention, when the keys' normalised entropy
/// (`think.uncertainty`'s) is above `max_uncertainty`, or, with `min_confidence`, when that
/// answer's confidence is missing or below it.
#[derive(Debug)]
pub(crate) struct NeedsLookup {
    n: usize,
    max_uncertainty: f64,
    min_confidence: Option<f64>,
    answers: Vec<Closed>,
    labels: Labels,
    heap: Heap,
    req: Option<Req>,
    /// Steps for the job's own work: the tokens read and the grouping.
    work: u64,
    /// The samples cannot differ (temperature 0 or a fixed seed): warned once, before the
    /// first call.
    fixed: bool,
}

/// Whether the probe's samples are fixed: the effective temperature (`opts.sampling` over the
/// frame's `sampling`, field by field, else the probe's 0.8) is 0 or below, or a seed is set.
fn fixed_sampling(c: &Ctx, frame: Option<&Value>) -> bool {
    let set = |s: Option<Value>, name: &str| {
        s.filter(|s| !s.is_none())
            .and_then(|s| s.field(name))
            .filter(|x| !x.is_none())
    };
    let opts = arg(c, "opts").and_then(|o| o.field("sampling"));
    let pick = |name: &str| set(opts.clone(), name).or_else(|| set(frame.cloned(), name));
    let temperature = pick("temperature")
        .and_then(|t| t.as_float())
        .unwrap_or(0.8);
    temperature <= 0.0 || pick("seed").is_some()
}

impl NeedsLookup {
    pub(crate) fn new(
        c: &Ctx,
        heap: Heap,
        frame_sampling: Option<&Value>,
    ) -> Result<NeedsLookup, RtError> {
        let n = util::int_in(c, "n", 5, 2, 64)?;
        let unit_interval = |name: &str| -> Result<Option<f64>, RtError> {
            match arg(c, name).filter(|v| !v.is_none()) {
                None => Ok(None),
                Some(v) => match v.as_float() {
                    Some(x) if (0.0..=1.0).contains(&x) => Ok(Some(x)),
                    _ => Err(invalid(
                        c,
                        &format!("`{name}` must be from 0 to 1"),
                        v.quick(),
                    )),
                },
            }
        };
        let max_uncertainty = unit_interval("max_uncertainty")?.unwrap_or(0.5);
        let min_confidence = unit_interval("min_confidence")?;
        let q = arg(c, "question").unwrap_or_default();
        let render = || -> Result<(crate::prompt::Rendered, u64), RenderErrorFor> {
            let mut pr = Prompt::new(&c.p, &c.builtin)?;
            pr.part("instruct", &[], Labels::NONE)?;
            pr.data("question", &q)?;
            pr.finish()
        };
        let mut req = Req::text(render().map_err(|e| util::render_error(c, e, Labels::NONE))?);
        req.temperature = Some(0.8);
        req.logprobs = min_confidence.is_some();
        Ok(NeedsLookup {
            n: usize::try_from(n).unwrap_or(5),
            max_uncertainty,
            min_confidence,
            answers: Vec::new(),
            labels: q.quick(),
            heap,
            req: Some(req),
            work: 0,
            fixed: fixed_sampling(c, frame_sampling),
        })
    }

    /// The probe's result over every answer.
    #[allow(clippy::cast_precision_loss, reason = "counts of at most 64 answers")]
    fn decide(&mut self, c: &Ctx) -> Result<Next, RtError> {
        let labels = self.labels;
        let fault = |f| util::fault(c, f, labels);
        // Group the keys in answer order: (first answer, count). Each key is compared with each
        // group's, as `think.uncertainty` compares them.
        let mut groups: Vec<(usize, usize)> = Vec::new();
        let mut work = 0u64;
        for (i, a) in self.answers.iter().enumerate() {
            work = work
                .saturating_add((a.key.len() as u64 + 1).saturating_mul(groups.len() as u64 + 1));
            match groups.iter_mut().find(|g| self.answers[g.0].key == a.key) {
                Some(g) => g.1 += 1,
                None => groups.push((i, 1)),
            }
        }
        self.work = self.work.saturating_add(work.div_ceil(64));
        let total = self.answers.len();
        let uncertainty = if groups.len() < 2 {
            0.0
        } else if groups.len() == total {
            1.0
        } else {
            let n = total as f64;
            let h: f64 = groups
                .iter()
                .map(|&(_, k)| {
                    let p = k as f64 / n;
                    -p * p.ln()
                })
                .sum();
            (h / n.ln()).clamp(0.0, 1.0)
        };
        // The most common answer, the earliest on ties.
        let modal = groups.iter().copied().fold(None, |best, g| match best {
            Some((b, k)) if k >= g.1 => Some((b, k)),
            _ => Some(g),
        });
        let Some((first, _)) = modal else {
            return Err(invalid(c, "no answers", labels));
        };
        let best = &self.answers[first];
        let abstained = best.key == ABSTAIN;
        let confidence = if abstained { None } else { best.confidence };
        let why = if abstained {
            "unknown"
        } else if uncertainty > self.max_uncertainty {
            "disagree"
        } else if self
            .min_confidence
            .is_some_and(|m| confidence.is_none_or(|x| x < m))
        {
            "unconfident"
        } else {
            "known"
        };
        let answer = if abstained {
            Value::none()
        } else {
            Value::text(best.text.trim()).with_labels(labels)
        };
        // One warning per site: a fixed-sampling warning, given first, stands for both.
        let warn =
            !self.fixed && self.min_confidence.is_some() && !abstained && confidence.is_none();
        let r = rec(
            &self.heap,
            vec![
                ("needed", Value::bool(why != "known").with_labels(labels)),
                (
                    "why",
                    unit(&c.p, "LookupWhy", why)
                        .map_err(fault)?
                        .with_labels(labels),
                ),
                ("answer", answer),
                ("uncertainty", Value::float(uncertainty).with_labels(labels)),
                (
                    "confidence",
                    confidence.map_or_else(Value::none, |x| Value::float(x).with_labels(labels)),
                ),
            ],
        )
        .map_err(fault)?;
        let done = Next::Done(r.with_labels(labels));
        if warn {
            let msg = format!(
                "`{}` at {}:{}: the model gave no token log probabilities that spell its \
                 answer, so its confidence is `none`",
                c.builtin, c.loc.line, c.loc.col
            );
            return Ok(Next::Warn(msg, Box::new(done)));
        }
        Ok(done)
    }
}

impl Job for NeedsLookup {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        let ask = self
            .req
            .clone()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))?;
        if self.fixed {
            // At temperature 0 or with a fixed seed the samples agree whatever the model knows,
            // so `known` would be no evidence.
            let msg = format!(
                "`{}` at {}:{}: its samples are taken at temperature 0 or with a fixed seed, so \
                 their agreement says nothing about what the model knows",
                c.builtin, c.loc.line, c.loc.col
            );
            return Ok(Next::Warn(msg, Box::new(ask)));
        }
        Ok(ask)
    }

    fn extra_steps(&self) -> u64 {
        self.work
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        self.labels |= r.text.quick();
        let text = r.text.as_text().unwrap_or_default().to_owned();
        // The answer's confidence, when asked for: its tokens are charged `⌈t / 64⌉` steps
        // (with the job's other work, before the result is given).
        let confidence = match (self.min_confidence, r.tokens.as_ref()) {
            (Some(_), Some(tokens)) => {
                let t = tokens.elements().map_or(0, |l| l.len() as u64);
                self.work = self.work.saturating_add(t.div_ceil(64));
                super::ask::token_spans(tokens, &text)
                    .and_then(|spans| super::ask::mean_confidence(&spans))
            }
            _ => None,
        };
        self.answers.push(Closed {
            key: lookup_key(&text),
            text,
            confidence,
        });
        if self.answers.len() < self.n {
            return self
                .req
                .clone()
                .map(Next::Ask)
                .ok_or_else(|| invalid(c, "lost", self.labels));
        }
        self.decide(c)
    }
}
