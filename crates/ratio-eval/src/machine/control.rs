//! The machine's side of stage 11b's built-ins (see [`crate::control`]): what it answers
//! itself (`rand`, `state`, `cancelled`, `memo`'s function value), and what it suspends for
//! and how it resumes (cache lookups and their producers, clock and budget readings, waits,
//! `retry`, `par_fold`'s step).

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::{K, Mode};
use super::types::fault;
use crate::builtins::{CallArgs, Resume};
use crate::control::{
    CacheAnswer, Changed, ClockKind, ControlReq, Internal, Lookup, LookupKind, Note, ReadingKind,
    Scope, StateSlot, digest,
};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::fork::Joined;
use crate::frame::{Amounts, FrameKind, SeesItem};
use crate::heap::Heap;
use crate::host::EffectKey;
use crate::labels::Labels;
use crate::ops::steps_for;
use crate::plist::List;
use crate::prepare::{NodeId, PItemKind, Prepared};
use crate::value::{Fault, Layout, Repr, Value};

/// The most main-conversation handles a turn records (stage 21). Past it, every conversation
/// handle counts as the main one for an authored frame that is not a `@task` entry.
pub(crate) const MAX_MAIN_CONVS: usize = 64;

/// What a `state` built-in does once the package's state is loaded.
#[derive(Debug)]
pub(super) enum StateOp {
    Get,
    Update { f: Value, ty: u32 },
    Reset,
}

/// A `retry` in progress.
#[derive(Debug)]
pub(super) struct Retry {
    f: Value,
    /// Failed attempts so far.
    failed: u32,
    attempts: u32,
    backoff: Backoff,
    /// The error kinds that are retried, by name.
    on: Vec<String>,
    labels: Labels,
    loc: Loc,
}

impl Retry {
    /// The labels of the arguments that decide whether an attempt is retried.
    pub(super) fn labels(&self) -> Labels {
        self.labels
    }
}

#[derive(Clone, Copy, Debug)]
enum Backoff {
    Fixed(i64),
    Exponential { start: i64, factor: f64, max: i64 },
}

/// A budget reading, as the scheduler answers it: what is left (`None` without a cap) or what
/// was spent, and the wall time.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Reading {
    pub tokens: Option<u64>,
    pub cost: Option<u64>,
    pub wall: Option<u64>,
    pub steps: Option<u64>,
    pub model_calls: Option<u64>,
    pub tool_calls: Option<u64>,
}

impl Reading {
    pub(crate) fn spent(a: Amounts, wall: u64) -> Reading {
        Reading {
            tokens: Some(a.tokens),
            cost: Some(a.cost),
            wall: Some(wall),
            steps: Some(a.steps),
            model_calls: Some(a.model_calls),
            tool_calls: Some(a.tool_calls),
        }
    }
}

fn int_of(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// A record of these fields, charged to `heap`.
pub(crate) fn record(heap: &Heap, mut fields: Vec<(&str, Value)>) -> Result<Value, Fault> {
    fields.sort_by(|a, b| a.0.cmp(b.0));
    let layout = Arc::new(Layout {
        names: fields.iter().map(|(n, _)| Arc::from(*n)).collect(),
    });
    Value::new_record(heap, layout, fields.into_iter().map(|(_, v)| v).collect())
}

/// A variant's enum name, variant name and payload.
fn variant(m: &Machine, v: &Value) -> Option<(String, String, Option<Value>)> {
    let (e, i, payload) = match &v.repr {
        Repr::Variant(e, i, _) => (*e, *i, None),
        Repr::VariantP(vd) => (vd.enum_, vd.index, Some(vd.payload.clone())),
        _ => return None,
    };
    let en = m.p.enums.get(e as usize)?;
    let name = en.variants.get(i as usize)?.name.to_string();
    Some((en.name.to_string(), name, payload))
}

impl Machine {
    // ---- dispatch ----

    /// An internal built-in (`args` in parameter order, `None` for a default).
    #[allow(clippy::too_many_lines, reason = "one arm per built-in")]
    pub(super) fn internal(
        &mut self,
        p: &Prepared,
        node: NodeId,
        which: Internal,
        args: Vec<Option<Value>>,
        type_args: &[u32],
        loc: Loc,
    ) {
        use Internal as I;
        let arg = |i: usize| args.get(i).cloned().flatten();
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        match which {
            I::RandInt
            | I::RandFloat
            | I::RandBool
            | I::RandChoice
            | I::RandSample
            | I::RandShuffle
            | I::RandUuid => match self.draw(which, &args, loc) {
                Ok(v) => self.mode = Mode::Ret(v),
                Err(e) => self.fail(e),
            },
            I::TimeNow | I::TimeSince | I::TimeToday => {
                let kind = match which {
                    I::TimeNow => ClockKind::Now,
                    I::TimeSince => ClockKind::Since,
                    _ => ClockKind::Today,
                };
                let at = self.at(node);
                self.ctl.push(K::Clock {
                    kind,
                    arg: arg(0),
                    loc,
                });
                self.mode = Mode::Control(ControlReq::Clock { at, kind });
            }
            I::TimeSleep => {
                let d = arg(0).unwrap_or_default();
                let Repr::Duration(us) = d.repr else {
                    return self.invalid("`time.sleep` takes a Duration", d.labels, loc);
                };
                if us <= 0 {
                    self.mode = Mode::Ret(Value::unit());
                    return;
                }
                self.ctl.push(K::Sleep);
                self.mode = Mode::Control(ControlReq::Sleep { micros: us });
            }
            I::StateGet | I::StateSet | I::StateUpdate | I::StateReset => {
                self.state_call(which, args, type_args, loc);
            }
            I::Cached | I::Once => {
                let ty = type_args.first().copied();
                match self.lookup_of(node, which, &args, ty, loc) {
                    Ok(l) => self.look_up(l),
                    Err(e) => self.fail(e),
                }
            }
            I::Memo => {
                let f = arg(0).unwrap_or_default();
                let at = self.at(node);
                let id = crate::builtins::blake3::hash(format!("memo\0{at}").as_bytes());
                match Value::new_memo(&self.heap, id, f.clone()) {
                    Ok(v) => self.mode = Mode::Ret(v.with_labels(f.labels)),
                    Err(fl) => self.fault_at(fl, f.labels, loc),
                }
            }
            I::ParFold => self.par_fold(node, &args, loc),
            I::Retry => match self.retry_of(&args, loc) {
                Ok(r) => {
                    let f = r.f.clone();
                    self.ctl.push(K::Retry(Box::new(r)));
                    self.invoke(p, &f, CallArgs::none(), &[], loc);
                }
                Err(e) => self.fail(e),
            },
            I::Cancelled => {
                let c = self.cancel_seen || self.cancel.is_cancelled();
                self.mode = Mode::Ret(Value::bool(c));
            }
            I::BudgetLeft | I::Spent => {
                let kind = if which == I::BudgetLeft {
                    ReadingKind::Left
                } else {
                    ReadingKind::Spent
                };
                self.frames.flush(self.steps);
                let at = self.at(node);
                self.ctl.push(K::Reading { kind, loc });
                self.mode = Mode::Control(ControlReq::Reading { at, kind });
            }
        }
    }

    /// The key of the internal effect at `site` of the code at `loc`.
    pub(crate) fn at_site(&mut self, site: u32, loc: Loc) -> EffectKey {
        let hash = self
            .p
            .hashes
            .get(loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let occurrence = self.frames.next_occ(site);
        EffectKey {
            frame: Arc::clone(&self.frames.top().ctx.path),
            branch: Arc::from(self.frames.branch_path().as_str()),
            site: (hash, site),
            occurrence,
        }
    }

    /// The scheduler recorded (live) or checked (replay) the decision a `model.fit` task made:
    /// the task goes on.
    pub(crate) fn fit_answer(&mut self) {
        let arc = Arc::clone(&self.p);
        self.drive_task(&arc, Resume::Charged);
    }

    /// The key of the internal effect at `node`: its frame, branch, site and occurrence.
    fn at(&mut self, node: NodeId) -> EffectKey {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let n = p.node(node);
        let hash = p
            .hashes
            .get(n.loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let occurrence = self.frames.next_occ(n.site);
        EffectKey {
            frame: Arc::clone(&self.frames.top().ctx.path),
            branch: Arc::from(self.frames.branch_path().as_str()),
            site: (hash, n.site),
            occurrence,
        }
    }

    fn package_of(&self, loc: Loc) -> Arc<str> {
        self.p
            .modules
            .get(loc.module as usize)
            .map_or_else(|| Arc::from("?"), |(p, _)| Arc::clone(p))
    }

    /// Whose cache entries and package state the code at `loc` reads and writes: its package,
    /// or, while any open frame is an authored harness's, `<package>@<the innermost authored
    /// package>` (stage 21), so authored code calling a trusted package's `cached`, `memo`,
    /// `once` or `state` never writes where that package's trusted callers read.
    fn namespace_of(&self, loc: Loc) -> Arc<str> {
        let package = self.package_of(loc);
        let authored = self.frames.origins().find_map(|o| match o {
            crate::frame::FrameOrigin::Entry { package, .. }
            | crate::frame::FrameOrigin::Harness { package, .. }
                if self.p.authored.contains(package) =>
            {
                Some(Arc::clone(package))
            }
            _ => None,
        });
        match authored {
            Some(a) if a != package => Arc::from(format!("{package}@{a}")),
            _ => package,
        }
    }

    // ---- rand ----

    #[allow(clippy::too_many_lines, reason = "one arm per random-draw built-in")]
    fn draw(
        &mut self,
        which: Internal,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Result<Value, RtError> {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let arg = |i: usize| args.get(i).cloned().flatten();
        let seed = self.shared.seed;
        let invalid = |m: &str, l: Labels| raise(p, Kind::Invalid, m, l, loc);
        Ok(match which {
            Internal::RandInt => {
                let (lo, hi) = (arg(0).unwrap_or_default(), arg(1).unwrap_or_default());
                let labels = lo.labels | hi.labels;
                let (Some(a), Some(b)) = (lo.as_int(), hi.as_int()) else {
                    return Err(invalid("`rand.int` takes two Ints", labels));
                };
                if a >= b {
                    return Err(invalid("`rand.int` needs `lo` below `hi`", labels));
                }
                let span = u64::try_from(i128::from(b) - i128::from(a)).unwrap_or(u64::MAX);
                let x = self.frames.rng(&seed).below(span);
                let v = i64::try_from(i128::from(a) + i128::from(x)).unwrap_or(a);
                Value::int(v).with_labels(labels)
            }
            Internal::RandFloat => Value::float(self.frames.rng(&seed).float()),
            Internal::RandBool => {
                let pv = arg(0);
                let (pr, labels) = match &pv {
                    Some(v) => (v.as_float().unwrap_or(f64::NAN), v.labels),
                    None => (0.5, Labels::NONE),
                };
                if !(0.0..=1.0).contains(&pr) {
                    return Err(invalid("`rand.bool` takes a probability in [0, 1]", labels));
                }
                Value::bool(self.frames.rng(&seed).float() < pr).with_labels(labels)
            }
            Internal::RandChoice => {
                let xs = arg(0).unwrap_or_default();
                let Repr::List(l) = &xs.repr else {
                    return Err(invalid("`rand.choice` takes a list", xs.labels));
                };
                if l.is_empty() {
                    return Err(invalid("`rand.choice` of an empty list", xs.labels));
                }
                let i = self.frames.rng(&seed).below(l.len());
                l.get(i).cloned().unwrap_or_default().with_labels(xs.labels)
            }
            Internal::RandSample | Internal::RandShuffle => {
                let xs = arg(0).unwrap_or_default();
                let Repr::List(l) = &xs.repr else {
                    return Err(invalid(
                        "`rand.sample` and `shuffle` take a list",
                        xs.labels,
                    ));
                };
                let n = l.len();
                let (k, labels) = if which == Internal::RandSample {
                    let kv = arg(1).unwrap_or_default();
                    let labels = xs.labels | kv.labels;
                    match kv.as_int().and_then(|k| u64::try_from(k).ok()) {
                        Some(k) if k <= n => (k, labels),
                        _ => {
                            return Err(invalid(
                                "`rand.sample` takes a count from 0 to the list's length",
                                labels,
                            ));
                        }
                    }
                } else {
                    (n, xs.labels)
                };
                // Linear: the list is read and the result built (the slots charged first).
                self.charge(steps_for(n), loc)?;
                let _slots = self
                    .heap
                    .alloc(n.saturating_mul(crate::heap::cost::SLOT))
                    .map_err(|_| fault(p, Fault::Heap, labels, loc))?;
                let mut items: Vec<Value> = Vec::with_capacity(usize::try_from(n).unwrap_or(0));
                l.for_each(&mut |x| items.push(x.clone()));
                // A partial Fisher–Yates shuffle: the first `k` places.
                let rng = self.frames.rng(&seed);
                let len = items.len();
                let k = usize::try_from(k).unwrap_or(len).min(len);
                for i in 0..k {
                    let j = i + usize::try_from(rng.below((len - i) as u64)).unwrap_or(0);
                    items.swap(i, j);
                }
                items.truncate(k);
                let list =
                    List::from_vec(&self.heap, items).map_err(|f| fault(p, f, labels, loc))?;
                Value::new_list(list).with_labels(labels)
            }
            Internal::RandUuid => {
                let rng = self.frames.rng(&seed);
                let mut b = [0u8; 16];
                for chunk in b.chunks_mut(4) {
                    chunk.copy_from_slice(&rng.next_u32().to_le_bytes());
                }
                b[6] = (b[6] & 0x0f) | 0x40;
                b[8] = (b[8] & 0x3f) | 0x80;
                let h = crate::tape::hex(&b);
                Value::text(&format!(
                    "{}-{}-{}-{}-{}",
                    &h[0..8],
                    &h[8..12],
                    &h[12..16],
                    &h[16..20],
                    &h[20..32]
                ))
            }
            _ => return Err(invalid("not a `rand` built-in", Labels::NONE)),
        })
    }

    // ---- clock and budget readings, waits ----

    /// The scheduler's clock reading for the `time` built-in this machine waits on: UTC
    /// microseconds, and the local zone's offset in minutes.
    pub(crate) fn clock_answer(&mut self, micros: i64, offset_minutes: i32) {
        let Some(K::Clock { kind, arg, loc }) = self.ctl.pop() else {
            return self.invalid("no clock reading is awaited", Labels::NONE, Loc::default());
        };
        let instant = |m: &Machine, us: i64| -> Result<Value, Fault> {
            record(&m.heap, vec![("micros", Value::int(us))])
        };
        let r = match kind {
            ClockKind::Now => {
                instant(self, micros).map_err(|f| fault(&self.p, f, Labels::NONE, loc))
            }
            ClockKind::Since => {
                let t = arg.unwrap_or_default();
                match t.field("micros").and_then(|m| m.as_int()) {
                    Some(t0) => match micros.checked_sub(t0) {
                        Some(d) => Ok(Value::duration(d).with_labels(t.quick())),
                        None => Err(raise(
                            &self.p,
                            Kind::Invalid,
                            "the duration overflows",
                            t.quick(),
                            loc,
                        )),
                    },
                    None => Err(raise(
                        &self.p,
                        Kind::Invalid,
                        "`time.since` takes an Instant",
                        t.labels,
                        loc,
                    )),
                }
            }
            ClockKind::Today => {
                let tz = arg.unwrap_or_else(|| Value::text("local"));
                let offset = if tz.as_text() == Some("local") {
                    Some(offset_minutes)
                } else {
                    crate::builtins::time::zone_offset(tz.as_text().unwrap_or(""))
                };
                match offset {
                    Some(off) => {
                        crate::builtins::time::date_value(&self.p, &self.heap, micros, off)
                            .map(|v| v.with_labels(tz.labels))
                            .map_err(|f| fault(&self.p, f, tz.labels, loc))
                    }
                    None => Err(raise(
                        &self.p,
                        Kind::Invalid,
                        "a time zone other than `local`, `UTC` or a fixed offset (`+02:00`)",
                        tz.labels,
                        loc,
                    )),
                }
            }
        };
        match r {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(e) => self.fail(e),
        }
    }

    /// The wait this machine was suspended for is over.
    pub(crate) fn sleep_done(&mut self) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        match self.ctl.pop() {
            Some(K::Sleep) => self.mode = Mode::Ret(Value::unit()),
            Some(K::RetrySleep(r)) => {
                let f = r.f.clone();
                let loc = r.loc;
                self.ctl.push(K::Retry(r));
                self.invoke(p, &f, CallArgs::none(), &[], loc);
            }
            _ => self.invalid("no wait is awaited", Labels::NONE, Loc::default()),
        }
    }

    /// The scheduler's budget reading (`budget_left()` or `spent()`).
    pub(crate) fn reading_answer(&mut self, r: Reading) {
        let Some(K::Reading { kind, loc }) = self.ctl.pop() else {
            return self.invalid("no reading is awaited", Labels::NONE, Loc::default());
        };
        let opt =
            |x: Option<u64>, f: fn(i64) -> Value| x.map_or_else(Value::none, |n| f(int_of(n)));
        let v = match kind {
            ReadingKind::Left | ReadingKind::Spent => record(
                &self.heap,
                vec![
                    ("tokens", opt(r.tokens, Value::int)),
                    ("cost", opt(r.cost, Value::money)),
                    ("wall", opt(r.wall, Value::duration)),
                    ("steps", opt(r.steps, Value::int)),
                    ("model_calls", opt(r.model_calls, Value::int)),
                    ("tool_calls", opt(r.tool_calls, Value::int)),
                ],
            ),
        };
        match v {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(f) => self.fault_at(f, Labels::NONE, loc),
        }
    }

    // ---- retry ----

    fn retry_of(&self, args: &[Option<Value>], loc: Loc) -> Result<Retry, RtError> {
        let arg = |i: usize| args.get(i).cloned().flatten();
        let f = arg(0).unwrap_or_default();
        let mut labels = Labels::NONE;
        let attempts = match arg(1) {
            None => 3,
            Some(a) => {
                labels |= a.labels;
                match a.as_int().and_then(|n| u32::try_from(n).ok()) {
                    Some(n) if n >= 1 => n.min(1000),
                    _ => {
                        return Err(raise(
                            &self.p,
                            Kind::Invalid,
                            "`attempts` must be at least 1",
                            a.labels,
                            loc,
                        ));
                    }
                }
            }
        };
        let backoff = match arg(2) {
            None => Backoff::Exponential {
                start: 1_000_000,
                factor: 2.0,
                max: 30_000_000,
            },
            Some(b) => {
                labels |= b.quick();
                let dur = |p: &Option<Value>, n: &str| {
                    p.as_ref()
                        .and_then(|p| p.field(n))
                        .and_then(|d| match d.repr {
                            Repr::Duration(us) => Some(us.max(0)),
                            _ => None,
                        })
                };
                match variant(self, &b) {
                    Some((_, v, p)) if v == "Fixed" => {
                        Backoff::Fixed(dur(&p, "delay").unwrap_or(0))
                    }
                    Some((_, v, p)) if v == "Exponential" => Backoff::Exponential {
                        start: dur(&p, "start").unwrap_or(0),
                        factor: p
                            .as_ref()
                            .and_then(|p| p.field("factor"))
                            .and_then(|x| x.as_float())
                            .filter(|x| x.is_finite() && *x >= 0.0)
                            .unwrap_or(1.0),
                        max: dur(&p, "max").unwrap_or(0),
                    },
                    _ => {
                        return Err(raise(
                            &self.p,
                            Kind::Invalid,
                            "a malformed `Backoff`",
                            b.labels,
                            loc,
                        ));
                    }
                }
            }
        };
        let on = match arg(3) {
            None => vec![
                "ModelFailed".to_owned(),
                "RateLimited".to_owned(),
                "Timeout".to_owned(),
            ],
            Some(list) => {
                labels |= list.quick();
                list.elements()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|k| variant(self, k).map(|(_, n, _)| n))
                    .collect()
            }
        };
        Ok(Retry {
            f,
            failed: 0,
            attempts,
            backoff,
            on,
            labels,
            loc,
        })
    }

    /// A `retry`'s attempt raised `e`: wait and try again, or let it propagate. `Denied`,
    /// `Budget` and `Cancelled` are never retried.
    pub(super) fn retry_raised(&mut self, mut r: Box<Retry>, e: RtError) {
        let kind = e.kind(&self.p);
        let retried = e.class == ErrClass::Catchable
            && kind != "Denied"
            && r.on.contains(&kind)
            && r.failed + 1 < r.attempts;
        if !retried {
            // Whether it was retried depended on the arguments: the error carries their labels.
            let mut e = e;
            if !r.labels.is_empty() {
                e.value = e.value.clone().with_labels(r.labels);
            }
            return self.fail(e);
        }
        r.failed += 1;
        let base = match r.backoff {
            Backoff::Fixed(d) => d,
            Backoff::Exponential { start, factor, max } => {
                #[allow(
                    clippy::cast_precision_loss,
                    clippy::cast_possible_truncation,
                    reason = "a delay in microseconds"
                )]
                let d =
                    (start as f64) * factor.powi(i32::try_from(r.failed - 1).unwrap_or(i32::MAX));
                #[allow(
                    clippy::cast_possible_truncation,
                    clippy::cast_precision_loss,
                    reason = "clamped"
                )]
                let d = if d.is_finite() && d < max as f64 {
                    d as i64
                } else {
                    max
                };
                d.min(max)
            }
        };
        // Jitter from the branch's generator: between half the delay and all of it.
        let seed = self.shared.seed;
        let u = self.frames.rng(&seed).float();
        #[allow(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            reason = "a delay in microseconds"
        )]
        let delay = ((base as f64) * (0.5 + 0.5 * u)) as i64;
        self.ctl.push(K::RetrySleep(r));
        self.mode = Mode::Control(ControlReq::Sleep {
            micros: delay.max(0),
        });
    }

    // ---- caches ----

    /// The lookup a `cached` or `once` call makes.
    #[allow(clippy::too_many_lines, reason = "one arm per cache built-in")]
    fn lookup_of(
        &mut self,
        node: NodeId,
        which: Internal,
        args: &[Option<Value>],
        ty: Option<u32>,
        loc: Loc,
    ) -> Result<Lookup, RtError> {
        let arg = |i: usize| args.get(i).cloned().flatten();
        let key = arg(0).unwrap_or_default();
        let f = arg(1).unwrap_or_default();
        let mut labels = key.quick();
        let (kind, ttl) = if which == Internal::Once {
            (LookupKind::Once, None)
        } else {
            let scope = match arg(2) {
                None => Scope::Turn,
                Some(s) => {
                    labels |= s.labels;
                    match variant(self, &s).map(|(_, n, _)| n).as_deref() {
                        Some("turn") => Scope::Turn,
                        Some("frame") => Scope::Frame,
                        Some("session") => Scope::Session,
                        _ => {
                            return Err(raise(
                                &self.p,
                                Kind::Invalid,
                                "a malformed `CacheScope`",
                                s.labels,
                                loc,
                            ));
                        }
                    }
                }
            };
            let ttl = match arg(3) {
                Some(t) if !t.is_none() => {
                    labels |= t.labels;
                    match t.repr {
                        Repr::Duration(us) if us >= 0 => Some(us),
                        _ => {
                            return Err(raise(
                                &self.p,
                                Kind::Invalid,
                                "`ttl` must be a duration of at least 0",
                                t.labels,
                                loc,
                            ));
                        }
                    }
                }
                _ => None,
            };
            (LookupKind::Cached(scope), ttl)
        };
        let Some(text) = key.as_text() else {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a cache key is text",
                labels,
                loc,
            ));
        };
        let ty = ty.unwrap_or(0);
        // The key's text is hashed: charged on its length.
        self.charge(steps_for(text.len() as u64 + 32), loc)?;
        let type_digest = digest::digest(&self.p, ty);
        if kind.persistent() && type_digest.is_none() {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a `session`-scoped or `once` value must be schema-able",
                labels,
                loc,
            ));
        }
        let type_digest = type_digest.unwrap_or([0; 32]);
        let package = self.namespace_of(loc);
        let frame = Arc::clone(&self.frames.top().ctx.path);
        let mut input = Vec::with_capacity(text.len() + 128);
        for part in [
            package.as_bytes(),
            match kind {
                LookupKind::Once => b"once",
                LookupKind::Cached(_) => b"cached",
                LookupKind::Memo => b"memo",
            },
            match kind {
                LookupKind::Cached(Scope::Frame) => frame.as_bytes(),
                LookupKind::Cached(Scope::Turn) => b"turn",
                _ => b"session",
            },
            text.as_bytes(),
            &type_digest,
        ] {
            input.extend_from_slice(&(part.len() as u64).to_le_bytes());
            input.extend_from_slice(part);
        }
        let digest_key = crate::builtins::blake3::hash(&input);
        let at = self.at(node);
        Ok(Lookup {
            kind,
            key: digest_key,
            labels,
            at,
            frame,
            ttl,
            ty: Some(ty),
            package,
            type_hex: crate::tape::hex(&type_digest),
            f,
            arg: None,
            loc,
        })
    }

    /// Suspends for the scheduler to look `l` up.
    fn look_up(&mut self, l: Lookup) {
        let req = ControlReq::Cache(Box::new(l.clone()));
        self.ctl.push(K::CacheWait(Box::new(l)));
        self.mode = Mode::Control(req);
    }

    /// A `memo` function is called with `arg`: its argument's `hash.stable` first.
    pub(super) fn call_memo(
        &mut self,
        p: &Prepared,
        memo: &Value,
        args: crate::builtins::CallArgs,
        loc: Loc,
    ) {
        let arg = args
            .into_vec()
            .into_iter()
            .next()
            .flatten()
            .unwrap_or_default();
        let Some(stable) = crate::builtins::lookup("hash.stable") else {
            return self.invalid("`hash.stable` is missing", Labels::NONE, loc);
        };
        self.ctl.push(K::MemoArg {
            memo: memo.clone(),
            arg: arg.clone(),
            loc,
        });
        self.call_builtin(p, stable, &[Some(arg)], &[], loc);
    }

    /// A `memo` argument's digest is known: the lookup.
    pub(super) fn memo_lookup(&mut self, memo: &Value, arg: Value, digest: &Value, loc: Loc) {
        let Repr::Memo(m) = &memo.repr else {
            return self.invalid("not a `memo` function", Labels::NONE, loc);
        };
        let text = digest.as_text().unwrap_or("");
        let mut input = b"memo\0".to_vec();
        input.extend_from_slice(&m.id);
        input.extend_from_slice(text.as_bytes());
        let key = crate::builtins::blake3::hash(&input);
        let site = self.site_hint;
        let hash = self
            .p
            .hashes
            .get(loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let occurrence = self.frames.next_occ(site);
        let at = EffectKey {
            frame: Arc::clone(&self.frames.top().ctx.path),
            branch: Arc::from(self.frames.branch_path().as_str()),
            site: (hash, site),
            occurrence,
        };
        let l = Lookup {
            kind: LookupKind::Memo,
            key,
            // The argument decided which entry: its labels, deeply, and the function's.
            labels: digest.quick() | memo.labels,
            at,
            frame: Arc::clone(&self.frames.top().ctx.path),
            ttl: None,
            ty: None,
            package: self.namespace_of(loc),
            type_hex: String::new(),
            f: m.f.clone(),
            arg: Some(arg),
            loc,
        };
        self.look_up(l);
    }

    /// The scheduler answers the lookup this machine waits on.
    pub(crate) fn cache_answer(&mut self, a: CacheAnswer) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let Some(K::CacheWait(l)) = self.ctl.pop() else {
            return self.invalid("no cache lookup is awaited", Labels::NONE, Loc::default());
        };
        let loc = l.at_loc();
        match a {
            CacheAnswer::Value(v) => self.deliver_hit(v.with_labels(l.labels), loc),
            CacheAnswer::Stored(text, extra) => {
                // A persistent entry's JSON, decoded at `T`: charged on its length first.
                if let Err(e) = self.charge(steps_for(text.len() as u64), loc) {
                    return self.fail(e);
                }
                match self.decode_stored(&text, l.ty.unwrap_or(0), loc) {
                    Ok(v) => self.deliver_hit(v.with_labels(l.labels | extra), loc),
                    Err(e) => self.fail(e),
                }
            }
            CacheAnswer::Compute { registered } => {
                let f = l.f.clone();
                let args: Vec<Option<Value>> = l.arg.clone().map(Some).into_iter().collect();
                self.ctl.push(K::Produce {
                    lookup: l,
                    registered,
                });
                self.invoke(p, &f, args.into(), &[], loc);
            }
            CacheAnswer::Fail(e) => self.fail(e),
        }
    }

    /// Labelled JSON from the store (or a tape), as a value of type `ty`.
    pub(crate) fn decode_stored(&self, text: &str, ty: u32, loc: Loc) -> Result<Value, RtError> {
        // The parse's working memory (the tokens) is charged for as long as it lives.
        let _scratch = self
            .heap
            .alloc((text.len() as u64).saturating_mul(8))
            .map_err(|_| fault(&self.p, Fault::Heap, Labels::NONE, loc))?;
        let j = crate::control::store::decode_json(&self.heap, text)
            .map_err(|f| fault(&self.p, f, Labels::NONE, loc))?;
        match crate::json::decode(&self.p, &self.heap, &j, ty) {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(raise(
                &self.p,
                Kind::Invalid,
                "a stored value no longer fits its type",
                j.quick(),
                loc,
            )),
            Err(f) => Err(fault(&self.p, f, j.quick(), loc)),
        }
    }

    /// A hit (or a producer's own result): refused in a frame without `secrets` when labelled.
    fn deliver_hit(&mut self, v: Value, loc: Loc) {
        if self.refuses_secret(&v) {
            let e = raise(
                &self.p,
                Kind::Denied("sees"),
                "a cached value carrying a secret reached a frame whose `sees` lacks `secrets`",
                Labels::NONE,
                loc,
            );
            return self.fail(e);
        }
        self.mode = Mode::Ret(v);
    }

    /// A producer's `f` returned `v` (from `ret`).
    pub(super) fn produced(&mut self, l: &Lookup, registered: bool, v: Value) {
        let loc = l.at_loc();
        if registered {
            let json = if l.kind.persistent() {
                // Encoding the value for the session's store is paid for on its weight, in
                // record and replay alike.
                if let Err(e) = self.charge(steps_for(v.weight()), loc) {
                    // The producer failed after all.
                    self.notes.push(Note::Failed {
                        key: l.key,
                        at: l.at.clone(),
                        cancelled: false,
                    });
                    return self.fail(e);
                }
                crate::json::encode(&self.p, &self.heap, &v, l.ty.unwrap_or(0), &[], 0).ok()
            } else {
                None
            };
            self.notes.push(Note::Produced {
                key: l.key,
                at: l.at.clone(),
                value: v.clone(),
                json,
            });
        }
        self.deliver_hit(v.with_labels(l.labels), loc);
    }

    /// A producer's `f` raised (from `unwind`).
    pub(super) fn produce_failed(&mut self, l: &Lookup, registered: bool, e: &RtError) {
        if registered {
            self.notes.push(Note::Failed {
                key: l.key,
                at: l.at.clone(),
                cancelled: e.class == ErrClass::Cancelled,
            });
        }
    }

    /// What this machine has told the scheduler since the last call.
    pub(crate) fn take_notes(&mut self) -> Vec<Note> {
        std::mem::take(&mut self.notes)
    }

    // ---- state ----

    /// Whether the frames allow a state write: the top frame, past `with` blocks, is an
    /// entry's own frame or a `fork` frame of one (chapter 06, `state`).
    fn may_write_state(&self) -> bool {
        for (kind, context) in self.frames.kinds().into_iter().rev() {
            match kind {
                FrameKind::Block => {}
                FrameKind::Entry => return true,
                FrameKind::Harness if context == crate::frame::scope::Context::Fork => {}
                FrameKind::Harness => return false,
            }
        }
        false
    }

    fn state_call(
        &mut self,
        which: Internal,
        args: Vec<Option<Value>>,
        type_args: &[u32],
        loc: Loc,
    ) {
        let Some(&item) = self.p.states.get(&self.package_of(loc)) else {
            return self.invalid("the package declares no `state`", Labels::NONE, loc);
        };
        let package = self.namespace_of(loc);
        if which != Internal::StateGet {
            // Writes: `sees.state`, outside concurrent branches, in an entry's frame.
            if !self.frames.top().ctx.scope.sees.has(SeesItem::State) {
                let e = raise(
                    &self.p,
                    Kind::Denied("sees"),
                    "this frame's `sees` lacks `state`",
                    Labels::NONE,
                    loc,
                );
                return self.fail(e);
            }
            if self.level > 0 {
                let mut e = raise(
                    &self.p,
                    Kind::Invalid,
                    "package state cannot be written inside a concurrent branch or `par_fold`'s step",
                    Labels::NONE,
                    loc,
                );
                // A program defect (chapter 03, branch restrictions).
                e.class = ErrClass::Fatal;
                return self.fail(e);
            }
            if !self.may_write_state() {
                let e = raise(
                    &self.p,
                    Kind::Denied("attenuation"),
                    "package state is written only in an entry's own frame or its `fork` frames",
                    Labels::NONE,
                    loc,
                );
                return self.fail(e);
            }
        }
        let ty = type_args.first().copied();
        match which {
            Internal::StateSet => {
                let v = args.into_iter().next().flatten().unwrap_or_default();
                match self.state_store(&package, v, ty.unwrap_or(0), loc) {
                    Ok(()) => self.mode = Mode::Ret(Value::unit()),
                    Err(e) => self.fail(e),
                }
            }
            Internal::StateGet => self.with_state(item, package, StateOp::Get, ty, loc),
            Internal::StateUpdate => {
                let f = args.into_iter().next().flatten().unwrap_or_default();
                let op = StateOp::Update {
                    f,
                    ty: ty.unwrap_or(0),
                };
                self.with_state(item, package, op, ty, loc);
            }
            _ => self.init_state(item, package, StateOp::Reset, loc),
        }
    }

    /// Runs `op` on the package's state, loading it first (from the session's store, or the
    /// initialiser) when the turn has not read it yet.
    fn with_state(&mut self, item: u32, package: Arc<str>, op: StateOp, ty: Option<u32>, loc: Loc) {
        let current = self
            .shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&package)
            .map(|s| s.value.clone());
        if let Some(v) = current {
            return self.state_op(&package, op, v, loc);
        }
        if let Some(ty) = ty
            && let Some(v) = self.state_from_store(&package, ty, loc)
        {
            self.shared
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(
                    Arc::clone(&package),
                    StateSlot {
                        value: v.clone(),
                        changed: Changed::No,
                    },
                );
            return self.state_op(&package, op, v, loc);
        }
        self.init_state(item, package, op, loc);
    }

    /// The stored state of `package` at type `ty`: as stored when its type digest is `ty`'s;
    /// decoded at `ty` when it is not but `ty` holds no trusted text; otherwise (or when it no
    /// longer decodes) none, with a notice, so the initialiser is used.
    fn state_from_store(&mut self, package: &str, ty: u32, loc: Loc) -> Option<Value> {
        let store = self.shared.store.clone()?;
        let r = store.state_get(package)?;
        let text = r.value?;
        let want = digest::digest(&self.p, ty).map(|d| crate::tape::hex(&d));
        let same = want.as_deref() == Some(r.ty.as_str());
        if !same && digest::holds_trusted_text(&self.p, ty) {
            self.shared.notice(format!(
                "the state of `{package}` was stored at another type and holds trusted text: \
                 it is reset to its initialiser"
            ));
            return None;
        }
        if self.charge(steps_for(text.len() as u64), loc).is_err() {
            return None;
        }
        if let Ok(v) = self.decode_stored(&text, ty, loc) {
            Some(v)
        } else {
            self.shared.notice(format!(
                "the stored state of `{package}` does not decode at its type: it is reset to \
                 its initialiser"
            ));
            None
        }
    }

    /// Evaluates the package's `state` initialiser, then runs `op` on it.
    fn init_state(&mut self, item: u32, package: Arc<str>, op: StateOp, loc: Loc) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let Some(PItemKind::State { node, slots }) = p.items.get(item as usize).map(|i| &i.kind)
        else {
            return self.invalid("the package's `state` is missing", Labels::NONE, loc);
        };
        self.push_env(*slots, 0);
        self.ctl.push(K::StateInit {
            package,
            op: Box::new(op),
            loc,
        });
        self.mode = Mode::Eval(*node);
    }

    /// The initialiser's value (from `ret`).
    pub(super) fn state_initialised(
        &mut self,
        package: &Arc<str>,
        op: StateOp,
        v: Value,
        loc: Loc,
    ) {
        self.pop_env();
        let reset = matches!(op, StateOp::Reset);
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                Arc::clone(package),
                StateSlot {
                    value: v.clone(),
                    changed: if reset { Changed::Reset } else { Changed::No },
                },
            );
        self.state_op(package, op, v, loc);
    }

    fn state_op(&mut self, package: &Arc<str>, op: StateOp, current: Value, loc: Loc) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        match op {
            StateOp::Get => self.deliver_hit(current, loc),
            StateOp::Reset => self.mode = Mode::Ret(Value::unit()),
            StateOp::Update { f, ty } => {
                self.ctl.push(K::StateUpdate {
                    package: Arc::clone(package),
                    ty,
                    loc,
                });
                self.invoke(p, &f, CallArgs::one(current), &[], loc);
            }
        }
    }

    /// `state.update`'s function returned the new value (from `ret`).
    pub(super) fn state_updated(&mut self, package: &Arc<str>, ty: u32, v: Value, loc: Loc) {
        match self.state_store(package, v.clone(), ty, loc) {
            Ok(()) => self.deliver_hit(v, loc),
            Err(e) => self.fail(e),
        }
    }

    /// Replaces the package's state with `v` of type `ty`, refusing more than 64 KiB of JSON.
    fn state_store(
        &mut self,
        package: &Arc<str>,
        v: Value,
        ty: u32,
        loc: Loc,
    ) -> Result<(), RtError> {
        self.charge(steps_for(v.weight()), loc)?;
        let j = crate::json::encode(&self.p, &self.heap, &v, ty, &[], 0)
            .map_err(|f| fault(&self.p, f, v.quick(), loc))?;
        let mut text = String::new();
        crate::json::write(&self.p, &j, &mut text);
        // A number weighs 1 and may write 24 bytes: what was written is paid for too.
        self.charge(steps_for(text.len() as u64), loc)?;
        if text.len() > crate::control::store::MAX_STATE_BYTES {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "package state is at most 64 KiB of JSON",
                v.quick(),
                loc,
            ));
        }
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(
                Arc::clone(package),
                StateSlot {
                    value: v,
                    changed: Changed::Set(ty),
                },
            );
        Ok(())
    }

    // ---- par_fold ----

    fn par_fold(&mut self, node: NodeId, args: &[Option<Value>], loc: Loc) {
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

    /// Records conversations an effect made in this branch (or call of `step`), and the main
    /// conversation's handles (at most [`MAX_MAIN_CONVS`]): the only ones
    /// a branch may append to or run a model on (chapter 03, branch restrictions).
    pub(super) fn note_conversation(&mut self, builtin: &str, answer: &Value) {
        if builtin == "context.main" {
            let mut mains = self
                .shared
                .main_convs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if mains.len() < MAX_MAIN_CONVS && !mains.iter().any(|c| crate::ops::eq(c, answer)) {
                mains.push(answer.clone());
            }
        }
        if self.level > 0
            && matches!(builtin, "context.new" | "context.fork" | "context.fork_at")
            && self.convs.len() < 4096
        {
            self.convs.push(answer.clone());
        }
    }

    /// Refuses `context.main()`, and every built-in whose `conv` is the main conversation,
    /// while an authored frame that is not a declared `@task` entry is open (stage 21): such a
    /// harness could otherwise append notices or user messages to the user's conversation or
    /// read it. `Denied { by: attenuation }`.
    pub(super) fn authored_main(
        &self,
        builtin: &str,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Option<RtError> {
        let held = self
            .frames
            .origins()
            .any(|o| self.p.is_authored(o) && !self.p.is_task_entry(o));
        if !held {
            return None;
        }
        let reaches = builtin == "context.main"
            || crate::host::bridge::traits(builtin)
                .is_some_and(|t| t.params.first().map(|p| &**p) == Some("conv"))
                && args.first().cloned().flatten().is_some_and(|conv| {
                    let mains = self
                        .shared
                        .main_convs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Once the record is full, every handle counts as the main one (fails
                    // closed: a handle it could not record is never let through).
                    mains.len() >= MAX_MAIN_CONVS || mains.iter().any(|c| crate::ops::eq(c, &conv))
                });
        reaches.then(|| {
            raise(
                &self.p,
                Kind::Denied("attenuation"),
                &format!(
                    "`{builtin}` reaches the main conversation, which an authored harness that is \
                     not a `@task` entry may not use"
                ),
                Labels::NONE,
                loc,
            )
        })
    }

    /// Inside a branch or `step`: refuses an effect that appends to or runs a model on a
    /// conversation the branch did not make (a built-in, not `@local` or `@pure`, whose first
    /// parameter is the conversation `conv`).
    pub(super) fn outside_conversation(
        &self,
        builtin: &str,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Option<RtError> {
        if self.level == 0 {
            return None;
        }
        let t = crate::host::bridge::traits(builtin)?;
        if t.local || t.pure || t.params.first().map(|p| &**p) != Some("conv") {
            return None;
        }
        let conv = args.first().cloned().flatten().unwrap_or_default();
        if self.convs.iter().any(|c| crate::ops::eq(c, &conv)) {
            return None;
        }
        let mut e = raise(
            &self.p,
            Kind::Invalid,
            &format!(
                "`{builtin}` on a conversation made outside this concurrent branch (or this call \
                 of `par_fold`'s step)"
            ),
            Labels::NONE,
            loc,
        );
        // A program defect (chapter 03, branch restrictions).
        e.class = ErrClass::Fatal;
        Some(e)
    }
}

impl Lookup {
    fn at_loc(&self) -> Loc {
        self.loc
    }
}

/// The fold a `par_fold` construct carries for its step machine.
#[derive(Debug)]
pub(crate) struct FoldState {
    pub step: Value,
    pub init: Value,
}
