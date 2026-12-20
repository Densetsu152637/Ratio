//! `think.loop_guard(n, k)`: the loop detector for visible text (R-RT/LOOPV), a function for
//! `model.stream`'s `until`.
//!
//! The detector (spec/06-stdlib/think.md, "The loop detector"): the text's words are its
//! maximal runs of non-whitespace characters; the trailing n-gram is its last `n` words; the
//! guard holds when that n-gram occurs `k` times among the text's windows of `n` consecutive
//! words (the trailing window counts, and windows may overlap). Fewer than `n` words never
//! holds. Only the last `WINDOW_FACTOR * n * k` words are examined, so a call costs the same
//! however long the text has grown and a stream's total charge is linear in its length. One pass
//! numbers those words, one pass matches the pattern (Knuth-Morris-Pratt), so the scan is linear
//! in the window whatever `n` is, and the call is charged for the window's bytes.

use std::collections::HashMap;

use super::common::{Args, at, bad, fault};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::NativeKind;
use crate::ops::steps_for;
use crate::value::Value;

/// The examined tail is this many times `n * k` words (spec/06-stdlib/think.md).
const WINDOW_FACTOR: usize = 4;

/// The largest `n` and `k`: a window of a million words is no guard.
const MAX_PARAM: i64 = 1_000_000;

/// `think.loop_guard(n, k)`: the function `(delta, so_far) -> Bool` that holds when `so_far`
/// ends in an `n`-word run that has occurred `k` times.
pub(crate) fn loop_guard(cx: &mut Cx<'_>, args: &Args) -> Result<Value, RtError> {
    let mut params = [0_i64; 2];
    for (i, (slot, name)) in params.iter_mut().zip(["n", "k"]).enumerate() {
        let v = at(args, i).unwrap_or_default();
        match v.as_int() {
            Some(x) if (1..=MAX_PARAM).contains(&x) => *slot = x,
            _ => {
                return Err(bad(
                    cx,
                    &format!("`think.loop_guard` needs `{name}` from 1 to {MAX_PARAM}"),
                    v.quick(),
                ));
            }
        }
    }
    Value::new_native(
        cx.heap,
        NativeKind::LoopGuard,
        vec![Value::int(params[0]), Value::int(params[1])],
    )
    .map_err(|f| fault(cx, f))
}

/// The task of a call of the guard: charge for the text, then decide.
#[derive(Debug)]
pub(crate) struct GuardTask {
    n: usize,
    k: usize,
    so_far: Value,
}

impl GuardTask {
    pub(crate) fn new(captured: &[Value], args: &[Value]) -> Self {
        let size = |i: usize| {
            captured
                .get(i)
                .and_then(Value::as_int)
                .and_then(|x| usize::try_from(x).ok())
                .unwrap_or(usize::MAX)
        };
        Self {
            n: size(0),
            k: size(1),
            so_far: args.get(1).cloned().unwrap_or_default(),
        }
    }
}

impl Task for GuardTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let labels: Labels = self.so_far.quick();
        match input {
            Resume::Start => {
                let Some(text) = self.so_far.as_text() else {
                    return Err(bad(cx, "the loop guard needs the text so far", labels));
                };
                let tail = tail_window(text, self.n, self.k);
                Ok(TaskStep::Charge(steps_for(tail.len() as u64)))
            }
            Resume::Charged => {
                let held = self
                    .so_far
                    .as_text()
                    .is_some_and(|t| repeats(tail_window(t, self.n, self.k), self.n, self.k));
                Ok(TaskStep::Done(Value::bool(held).with_labels(labels)))
            }
            Resume::Raised(e) => Err(e),
            Resume::Value(_) => Err(bad(cx, "the loop guard resumed out of order", labels)),
        }
    }
}

/// The suffix of `text` holding its last `WINDOW_FACTOR * n * k` words (all of it when it has
/// fewer), found by walking back from the end, so the cost is the suffix's, not the text's.
pub(crate) fn tail_window(text: &str, n: usize, k: usize) -> &str {
    let words = n.saturating_mul(k).saturating_mul(WINDOW_FACTOR);
    match text.split_whitespace().rev().take(words).last() {
        Some(first) => &text[first.as_ptr() as usize - text.as_ptr() as usize..],
        None => "",
    }
}

/// Whether the last `n` words of `text` occur `k` times in it: the detector.
pub(crate) fn repeats(text: &str, n: usize, k: usize) -> bool {
    let mut ids: HashMap<&str, u32> = HashMap::new();
    let seq: Vec<u32> = text
        .split_whitespace()
        .map(|w| {
            let next = u32::try_from(ids.len()).unwrap_or(u32::MAX);
            *ids.entry(w).or_insert(next)
        })
        .collect();
    if n == 0 || seq.len() < n {
        return false;
    }
    let pat = &seq[seq.len() - n..];
    // The failure function of the pattern.
    let mut fail = vec![0_usize; n];
    let mut j = 0;
    for i in 1..n {
        while j > 0 && pat[i] != pat[j] {
            j = fail[j - 1];
        }
        if pat[i] == pat[j] {
            j += 1;
        }
        fail[i] = j;
    }
    // Every occurrence, overlapping ones included.
    let (mut seen, mut j) = (0_usize, 0_usize);
    for &w in &seq {
        while j > 0 && (j == n || w != pat[j]) {
            j = fail[j - 1];
        }
        if w == pat[j] {
            j += 1;
        }
        if j == n {
            seen += 1;
            if seen >= k {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{repeats, tail_window};

    #[test]
    fn the_examined_tail_is_bounded_whatever_the_text() {
        // 4 * n * k = 8 words: the charged suffix stays the same size as the text grows, so a
        // stream's total charge is linear in its length.
        let sizes: Vec<usize> = [100_usize, 1_000, 10_000]
            .iter()
            .map(|w| tail_window(&"abc ".repeat(*w), 1, 2).len())
            .collect();
        assert_eq!(sizes[0], sizes[1]);
        assert_eq!(sizes[1], sizes[2]);
        assert_eq!(tail_window("a b", 1, 2), "a b", "a short text is whole");
        assert_eq!(tail_window("", 1, 2), "");
    }

    #[test]
    fn counts_overlapping_windows_and_the_trailing_one() {
        assert!(repeats("a b c a b c a b c", 3, 3));
        assert!(!repeats("a b c a b c a b c", 3, 4));
        assert!(repeats("x x x x", 1, 4));
        assert!(!repeats("x x x x", 1, 5));
        assert!(repeats("a a a", 2, 2), "overlapping windows count");
        assert!(!repeats("one two", 3, 1), "fewer words than n");
        assert!(repeats("one two", 2, 1));
        assert!(!repeats("a b c d e f", 2, 2));
        assert!(!repeats("", 1, 1));
        assert!(
            repeats("  a\n\tb  a b ", 2, 2),
            "any whitespace separates words"
        );
    }
}
