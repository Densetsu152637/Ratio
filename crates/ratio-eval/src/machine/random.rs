//! The random-draw built-ins (`rand` and its draws).

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::types::fault;
use crate::control::Internal;
use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::ops::steps_for;
use crate::plist::List;
use crate::prepare::Prepared;
use crate::value::{Fault, Repr, Value};

impl Machine {
    #[allow(clippy::too_many_lines, reason = "one arm per random-draw built-in")]
    pub(super) fn draw(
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
}
