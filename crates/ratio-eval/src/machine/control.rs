//! The machine's side of stage 11b's built-ins (see [`crate::control`]): the dispatch of the
//! internal built-ins and the types they share. What each family does lives beside it:
//! [`super::random`], [`super::clock`], [`super::retry`], [`super::cache`],
//! [`super::package_state`], [`super::fold`] and [`super::conversation`].

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::{K, Mode};
use crate::builtins::{CallArgs, Resume};
use crate::control::{ClockKind, ControlReq, Internal, ReadingKind};
use crate::frame::Amounts;
use crate::heap::Heap;
use crate::host::EffectKey;
use crate::labels::Labels;
use crate::prepare::{NodeId, Prepared};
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
    pub(super) f: Value,
    /// Failed attempts so far.
    pub(super) failed: u32,
    pub(super) attempts: u32,
    pub(super) backoff: Backoff,
    /// The error kinds that are retried, by name.
    pub(super) on: Vec<String>,
    pub(super) labels: Labels,
    pub(super) loc: Loc,
}

impl Retry {
    /// The labels of the arguments that decide whether an attempt is retried.
    pub(super) fn labels(&self) -> Labels {
        self.labels
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Backoff {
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

pub(super) fn int_of(n: u64) -> i64 {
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
pub(super) fn variant(m: &Machine, v: &Value) -> Option<(String, String, Option<Value>)> {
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
    pub(super) fn at(&mut self, node: NodeId) -> EffectKey {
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

    pub(super) fn package_of(&self, loc: Loc) -> Arc<str> {
        self.p
            .modules
            .get(loc.module as usize)
            .map_or_else(|| Arc::from("?"), |(p, _)| Arc::clone(p))
    }

    /// Whose cache entries and package state the code at `loc` reads and writes: its package,
    /// or, while any open frame is an authored harness's, `<package>@<the innermost authored
    /// package>` (stage 21), so authored code calling a trusted package's `cached`, `memo`,
    /// `once` or `state` never writes where that package's trusted callers read.
    pub(super) fn namespace_of(&self, loc: Loc) -> Arc<str> {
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
}
