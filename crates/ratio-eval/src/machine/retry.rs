//! `retry`: attempts, backoff and the sleeps between them.

use ratio_ir::Loc;

use super::Machine;
use super::control::{Backoff, Retry, variant};
use super::state::{K, Mode};
use crate::control::ControlReq;
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::labels::Labels;
use crate::value::{Repr, Value};

impl Machine {
    pub(super) fn retry_of(&self, args: &[Option<Value>], loc: Loc) -> Result<Retry, RtError> {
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
}
