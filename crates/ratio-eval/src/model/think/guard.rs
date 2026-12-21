//! `think.loop_guard(n, k)`: the loop detector for visible text (R-RT/LOOPV), a function for
//! `model.stream`'s `until`.
//!
//! The detector (spec/06-stdlib/think.md, "The loop detector"): the text's words are its
//! maximal runs of non-whitespace characters; the trailing n-gram is its last `n` words; the
//! guard holds when that n-gram occurs `k` times among the text's windows of `n` consecutive
//! words (the trailing window counts, and windows may overlap). Fewer than `n` words never
//! holds. The answer is over the whole text, wherever the repeats lie.
//!
//! A model stream owns its scan and appends each delta to the same text buffer. Its scan
//! skips complete words already seen, and revisits only an unfinished word at the boundary.
//! A direct call starts a fresh scan over the supplied text. Fingerprint hits are confirmed
//! against word IDs so the result depends only on the text and the two parameters.

use std::collections::HashMap;

use super::common::{Args, at, bad, fault};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
use crate::heap::{Charge, Heap, HeapExhausted, cost};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::NativeKind;
use crate::ops::steps_for;
use crate::value::Value;

/// The modulus of the window fingerprints, a Mersenne prime.
const MOD: u64 = (1 << 61) - 1;
/// The bases of the two fingerprints.
const BASES: [u64; 2] = [0x1F3D_5B79_A1C3_E5D7, 0x2545_F491_4F6C_DD1D];

fn mul(a: u64, b: u64) -> u64 {
    u64::try_from((u128::from(a) * u128::from(b)) % u128::from(MOD)).unwrap_or(0)
}

type Print = (u64, u64);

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
        NativeKind::LoopGuard {
            n: usize::try_from(params[0]).unwrap_or(usize::MAX),
            k: usize::try_from(params[1]).unwrap_or(usize::MAX),
        },
        Vec::new(),
    )
    .map_err(|f| fault(cx, f))
}

/// A direct guard call scans the supplied text, charges for the scan, then answers.
#[derive(Debug)]
pub(crate) struct GuardTask {
    n: usize,
    k: usize,
    so_far: Value,
    held: bool,
}

impl GuardTask {
    pub(crate) fn new(n: usize, k: usize, args: &[Value]) -> Self {
        Self {
            n,
            k,
            so_far: args.get(1).cloned().unwrap_or_default(),
            held: false,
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
                let (held, walked) = Scan::new(self.n, self.k)
                    .advance(cx.heap, text)
                    .map_err(|_| fault(cx, crate::value::Fault::Heap))?;
                self.held = held;
                Ok(TaskStep::Charge(steps_for(walked as u64)))
            }
            Resume::Charged => Ok(TaskStep::Done(Value::bool(self.held).with_labels(labels))),
            Resume::Raised(e) => Err(e),
            Resume::Value(_) => Err(bad(cx, "the loop guard resumed out of order", labels)),
        }
    }
}

/// What a guard has scanned of its stream's text.
#[derive(Debug)]
pub(crate) struct Scan {
    n: usize,
    k: usize,
    /// Byte offset of the first uncommitted word in the owning text buffer.
    scanned: usize,
    /// Holds charges for the word IDs, interned strings and window index.
    charge: Charge,
    /// The words of the scanned text, numbered in order of first appearance.
    ids: Vec<u32>,
    words: HashMap<Box<str>, u32>,
    /// The start (a word's position) of each window with a fingerprint.
    windows: HashMap<Print, Vec<u32>>,
    /// The fingerprint of the window ending at the last scanned word.
    print: Print,
    /// `BASES[i]` to the `n - 1`.
    lead: Print,
}

impl Scan {
    pub(crate) fn new(n: usize, k: usize) -> Self {
        let mut lead = (1_u64, 1_u64);
        let (mut e, mut b) = (n.saturating_sub(1), BASES);
        while e > 0 {
            if e & 1 == 1 {
                lead = (mul(lead.0, b[0]), mul(lead.1, b[1]));
            }
            b = [mul(b[0], b[0]), mul(b[1], b[1])];
            e >>= 1;
        }
        Self {
            n,
            k,
            scanned: 0,
            charge: Charge::none(),
            ids: Vec::new(),
            words: HashMap::new(),
            windows: HashMap::new(),
            print: (0, 0),
            lead,
        }
    }

    /// The fingerprint after a word `id` follows the scanned words: the window moves on by one.
    fn rolled(&self, id: u32) -> Print {
        let mut p = self.print;
        if self.ids.len() >= self.n {
            let out = u64::from(self.ids[self.ids.len() - self.n]) + 1;
            p = (
                (p.0 + MOD - mul(out, self.lead.0)) % MOD,
                (p.1 + MOD - mul(out, self.lead.1)) % MOD,
            );
        }
        let v = u64::from(id) + 1;
        (
            (mul(p.0, BASES[0]) + v) % MOD,
            (mul(p.1, BASES[1]) + v) % MOD,
        )
    }

    fn push(&mut self, heap: &Heap, word: &str) -> Result<(), HeapExhausted> {
        self.charge.grow(heap, cost::SLOT)?;
        let id = match self.words.get(word) {
            Some(&id) => id,
            None => {
                self.charge.grow(heap, cost::MAP_NODE + cost::STR + word.len() as u64)?;
                let id = u32::try_from(self.words.len()).unwrap_or(u32::MAX);
                self.words.insert(word.into(), id);
                id
            }
        };
        self.print = self.rolled(id);
        self.ids.push(id);
        if self.ids.len() >= self.n {
            self.charge.grow(heap, cost::SLOT)?;
            if !self.windows.contains_key(&self.print) {
                self.charge.grow(heap, cost::MAP_NODE)?;
            }
            let start = u32::try_from(self.ids.len() - self.n).unwrap_or(u32::MAX);
            self.windows.entry(self.print).or_default().push(start);
        }
        Ok(())
    }

    /// Scans a suffix of the same append-only text buffer and returns the result and work.
    /// Only the owning stream may reuse a scan across calls.
    ///
    /// Returns a heap error if the index cannot grow. A failed scan must be dropped.
    pub(crate) fn advance(&mut self, heap: &Heap, text: &str) -> Result<(bool, usize), HeapExhausted> {
        let rem = &text[self.scanned..];
        let mut tail = None;
        let mut committed = rem.len();
        for word in rem.split_whitespace() {
            let start = word.as_ptr() as usize - rem.as_ptr() as usize;
            if start + word.len() == rem.len() {
                tail = Some(word);
                committed = start;
            } else {
                self.push(heap, word)?;
            }
        }
        self.scanned += committed;
        let k = self.k;
        let mut work = 0;
        let held = match tail {
            Some(w) if self.ids.len() + 1 >= self.n => {
                // The word the text ends in is not complete: it counts for this call only.
                let id = self
                    .words
                    .get(w)
                    .copied()
                    .unwrap_or_else(|| u32::try_from(self.words.len()).unwrap_or(u32::MAX));
                let bucket = self
                    .windows
                    .get(&self.rolled(id))
                    .map_or(&[][..], Vec::as_slice);
                // The trailing window itself is one of the `k`; it is not among the scanned ones.
                bucket.len() + 1 >= k && {
                    let pat = &self.ids[self.ids.len() + 1 - self.n..];
                    self.confirm(bucket, k - 1, &mut work, |words| {
                        words.split_last() == Some((&id, pat))
                    })
                }
            }
            Some(_) => false,
            None if self.ids.len() >= self.n => {
                let bucket = self.windows.get(&self.print).map_or(&[][..], Vec::as_slice);
                bucket.len() >= k && {
                    let pat = &self.ids[self.ids.len() - self.n..];
                    self.confirm(bucket, k, &mut work, |words| words == pat)
                }
            }
            None => false,
        };
        Ok((held, rem.len().saturating_add(work)))
    }

    /// Confirm fingerprint candidates exactly. Charge each candidate for the entire window.
    fn confirm(
        &self,
        bucket: &[u32],
        need: usize,
        work: &mut usize,
        matches: impl Fn(&[u32]) -> bool,
    ) -> bool {
        if need == 0 {
            return true;
        }
        let mut seen = 0;
        for &start in bucket {
            let start = start as usize;
            *work = work.saturating_add(self.n);
            if matches(&self.ids[start..start + self.n]) {
                seen += 1;
                if seen >= need {
                    return true;
                }
            }
        }
        seen >= need
    }
}

#[cfg(test)]
mod tests {
    use super::{Heap, Scan};

    /// The detector on a whole text, from a fresh scan.
    fn repeats(text: &str, n: usize, k: usize) -> bool {
        Scan::new(n, k)
            .advance(&Heap::unmetered(), text)
            .unwrap()
            .0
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

    #[test]
    fn a_long_paragraph_repeated_is_seen() {
        use std::fmt::Write as _;
        let para = (0..100).fold(String::new(), |mut acc, i| {
            let _ = write!(acc, "w{i} ");
            acc
        });
        assert!(repeats(&para.repeat(3), 20, 3));
        assert!(!repeats(&para.repeat(2), 20, 3));
        assert!(repeats(para.repeat(3).trim_end(), 20, 3));
    }

    #[test]
    fn a_stream_in_pieces_answers_as_the_whole_text_does() {
        let text = "a b c d a b c d x a b c d a b c d a b c d ";
        for cut in [1_usize, 2, 3, 5, 7] {
            let mut scan = Scan::new(3, 4);
            let heap = Heap::unmetered();
            let mut at = 0;
            while at < text.len() {
                at = (at + cut).min(text.len());
                let (held, _) = scan.advance(&heap, &text[..at]).unwrap();
                assert_eq!(held, repeats(&text[..at], 3, 4), "cut {cut} at {at}");
            }
        }
    }

    #[test]
    fn a_scan_charges_live_heap_and_releases_it_on_drop() {
        let heap = Heap::with_limit(1024);
        let ledger = heap.ledger().unwrap();
        let mut scan = Scan::new(1, 2);
        assert!(scan.advance(&heap, "x x ").unwrap().0);
        assert!(ledger.live() > 0);
        drop(scan);
        assert_eq!(ledger.live(), 0);
        assert!(
            Scan::new(1, 2)
                .advance(&Heap::with_limit(1), "x ")
                .is_err()
        );
    }

    #[test]
    fn whitespace_is_committed_even_without_a_word() {
        let heap = Heap::unmetered();
        let mut scan = Scan::new(2, 2);
        assert_eq!(scan.advance(&heap, "  ").unwrap(), (false, 2));
        assert_eq!(scan.advance(&heap, "  \t  ").unwrap(), (false, 3));
        assert_eq!(scan.advance(&heap, "  \t  x").unwrap(), (false, 1));
    }

    #[test]
    fn a_call_walks_only_what_is_new() {
        let mut scan = Scan::new(2, 3);
        let heap = Heap::unmetered();
        let text = "abc ".repeat(1000);
        let (held, first) = scan.advance(&heap, &text).unwrap();
        assert!(
            held,
            "the repeated pair holds, so its windows are confirmed"
        );
        // The whole text is walked, plus the words compared to confirm the hit: `k` windows
        // of `n` words, charged like bytes (see `Scan::confirm`).
        assert_eq!(
            first,
            text.len() + 3 * 2,
            "a fresh scan walks the whole text"
        );
        let longer = format!("{text}def ");
        let (_, next) = scan.advance(&heap, &longer).unwrap();
        assert_eq!(next, "def ".len());
        let (_, tail) = scan.advance(&heap, &format!("{longer}gh")).unwrap();
        assert_eq!(tail, "gh".len());
        let (_, again) = scan.advance(&heap, &format!("{longer}ghi ")).unwrap();
        assert_eq!(again, "ghi ".len(), "an unfinished word is walked again");
    }
}
