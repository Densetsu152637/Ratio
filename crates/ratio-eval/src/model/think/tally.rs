//! Samples and how they are tallied: the majority answer, or the best one.

use std::fmt::Debug;

use super::common::{bad, fault, float_of};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util::rec;
use crate::pmap::Map;
use crate::value::Value;

/// A sample that returned: its index, key and value.
#[derive(Debug, Clone)]
pub(super) struct Sample {
    pub(super) index: i64,
    pub(super) key: Value,
    pub(super) value: Value,
}

/// `Vote { winner, key, counts, agreement, failures }` over the samples, grouped by key in
/// order of their first member's index; the largest group wins, ties to the earliest.
pub(super) fn tally(
    cx: &Cx<'_>,
    mut samples: Vec<Sample>,
    failures: i64,
) -> Result<Value, RtError> {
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

/// `Scored { value, score, reasons, samples }` of the highest-scoring sample (the first on
/// ties); `samples` is the number taken, failures included.
pub(super) fn best(cx: &Cx<'_>, mut samples: Vec<Sample>, failures: i64) -> Result<Value, RtError> {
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
