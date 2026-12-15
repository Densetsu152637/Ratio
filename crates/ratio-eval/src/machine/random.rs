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
    /// A `rand` built-in: resolves the built-in once and delegates to its own method.
    pub(super) fn draw(
        &mut self,
        which: Internal,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Result<Value, RtError> {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        let arg = |i: usize| args.get(i).cloned().flatten();
        match which {
            Internal::RandInt => self.rand_int(
                p,
                &arg(0).unwrap_or_default(),
                &arg(1).unwrap_or_default(),
                loc,
            ),
            Internal::RandFloat => {
                let seed = self.shared.seed;
                Ok(Value::float(self.frames.rng(&seed).float()))
            }
            Internal::RandBool => self.rand_bool(p, arg(0).as_ref(), loc),
            Internal::RandChoice => self.rand_choice(p, &arg(0).unwrap_or_default(), loc),
            Internal::RandSample | Internal::RandShuffle => self.rand_sample(
                p,
                which == Internal::RandSample,
                &arg(0).unwrap_or_default(),
                &arg(1).unwrap_or_default(),
                loc,
            ),
            Internal::RandUuid => Ok(self.rand_uuid()),
            _ => Err(raise(
                p,
                Kind::Invalid,
                "not a `rand` built-in",
                Labels::NONE,
                loc,
            )),
        }
    }

    /// `rand.int(lo, hi)`: an integer in `[lo, hi)`.
    fn rand_int(
        &mut self,
        p: &Prepared,
        lo: &Value,
        hi: &Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        let seed = self.shared.seed;
        let invalid = |m: &str, l: Labels| raise(p, Kind::Invalid, m, l, loc);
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
        Ok(Value::int(v).with_labels(labels))
    }

    /// `rand.bool(p)`: true with probability `p` (one half without it).
    fn rand_bool(&mut self, p: &Prepared, pv: Option<&Value>, loc: Loc) -> Result<Value, RtError> {
        let seed = self.shared.seed;
        let (pr, labels) = match pv {
            Some(v) => (v.as_float().unwrap_or(f64::NAN), v.labels),
            None => (0.5, Labels::NONE),
        };
        if !(0.0..=1.0).contains(&pr) {
            return Err(raise(
                p,
                Kind::Invalid,
                "`rand.bool` takes a probability in [0, 1]",
                labels,
                loc,
            ));
        }
        Ok(Value::bool(self.frames.rng(&seed).float() < pr).with_labels(labels))
    }

    /// `rand.choice(xs)`: one element of a non-empty list.
    fn rand_choice(&mut self, p: &Prepared, xs: &Value, loc: Loc) -> Result<Value, RtError> {
        let seed = self.shared.seed;
        let invalid = |m: &str, l: Labels| raise(p, Kind::Invalid, m, l, loc);
        let Repr::List(l) = &xs.repr else {
            return Err(invalid("`rand.choice` takes a list", xs.labels));
        };
        if l.is_empty() {
            return Err(invalid("`rand.choice` of an empty list", xs.labels));
        }
        let i = self.frames.rng(&seed).below(l.len());
        Ok(l.get(i).cloned().unwrap_or_default().with_labels(xs.labels))
    }

    /// `rand.sample(xs, k)` (`sample`) or `rand.shuffle(xs)`: a partial Fisher-Yates shuffle
    /// of the list's first `k` places (all of them for a shuffle).
    fn rand_sample(
        &mut self,
        p: &Prepared,
        sample: bool,
        xs: &Value,
        kv: &Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        let seed = self.shared.seed;
        let invalid = |m: &str, l: Labels| raise(p, Kind::Invalid, m, l, loc);
        let Repr::List(l) = &xs.repr else {
            return Err(invalid(
                "`rand.sample` and `shuffle` take a list",
                xs.labels,
            ));
        };
        let n = l.len();
        let (k, labels) = if sample {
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
        let rng = self.frames.rng(&seed);
        let len = items.len();
        let k = usize::try_from(k).unwrap_or(len).min(len);
        for i in 0..k {
            let j = i + usize::try_from(rng.below((len - i) as u64)).unwrap_or(0);
            items.swap(i, j);
        }
        items.truncate(k);
        let list = List::from_vec(&self.heap, items).map_err(|f| fault(p, f, labels, loc))?;
        Ok(Value::new_list(list).with_labels(labels))
    }

    /// `rand.uuid()`: a version-4 UUID from the frame's generator.
    fn rand_uuid(&mut self) -> Value {
        let seed = self.shared.seed;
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

    // ---- clock and budget readings, waits ----
}
