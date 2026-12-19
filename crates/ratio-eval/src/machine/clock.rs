//! Clock, sleep and budget readings: the questions the scheduler answers.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::control::{Reading, int_of, record};
use super::state::{K, Mode};
use super::types::fault;
use crate::builtins::CallArgs;
use crate::control::{ClockKind, ReadingKind};
use crate::error::{Kind, raise};
use crate::labels::Labels;
use crate::prepare::Prepared;
use crate::value::{Fault, Value};

impl Machine {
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
}
