//! `think.loop_guard(n, k)`: the loop detector for visible text (R-RT/LOOPV), a function for
//! `model.stream`'s `until`.
//!
//! The detector (spec/06-stdlib/think.md, "The loop detector"): the text's words are its
//! maximal runs of non-whitespace characters; the trailing n-gram is its last `n` words; the
//! guard holds when that n-gram occurs `k` times among the text's windows of `n` consecutive
//! words (the trailing window counts, and windows may overlap). Fewer than `n` words never
//! holds. The answer is over the whole text, wherever the repeats lie.
//!
//! A stream calls the guard after every delta with a text that extends the last one, so the
//! guard keeps a [`Scan`] (its words numbered, a count per window) in the function value and a
//! call walks only the bytes after the text it has already scanned (a word the text ends in is
//! not yet complete and is walked again); a text that does not extend the scanned one starts the
//! scan over. The state is derived from the texts the calls were given and checked against each
//! call's text, so the answer is a pure function of `(n, k, so_far)`: replay, a reused guard and
//! a cancelled call cannot change it. A call is charged for the bytes it walked, so a stream's
//! total is linear in its length. Windows are found by a 122-bit fingerprint (two polynomial
//! hashes modulo 2^61 - 1), which keeps a window of any `n` to constant work per word, and a
//! fingerprint hit is confirmed by comparing the words, so the answer is exact even for text
//! built to collide.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::common::{Args, at, bad, fault};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::RtError;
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
        NativeKind::LoopGuard(Arc::new(Mutex::new(Scan::new(
            usize::try_from(params[0]).unwrap_or(usize::MAX),
        )))),
        vec![Value::int(params[0]), Value::int(params[1])],
    )
    .map_err(|f| fault(cx, f))
}

/// The task of a call of the guard: scan what is new, charge for it, then answer.
#[derive(Debug)]
pub(crate) struct GuardTask {
    scan: Arc<Mutex<Scan>>,
    k: usize,
    so_far: Value,
    held: bool,
}

impl GuardTask {
    pub(crate) fn new(scan: &Arc<Mutex<Scan>>, captured: &[Value], args: &[Value]) -> Self {
        let k = captured
            .get(1)
            .and_then(Value::as_int)
            .and_then(|x| usize::try_from(x).ok())
            .unwrap_or(usize::MAX);
        Self {
            scan: Arc::clone(scan),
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
                let mut scan = match self.scan.lock() {
                    Ok(g) => g,
                    Err(p) => {
                        let mut g = p.into_inner();
                        g.reset();
                        g
                    }
                };
                let (held, walked) = scan.decide(text, self.k);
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
    /// The scanned text: through the whitespace after its last complete word.
    prefix: String,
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
    pub(crate) fn new(n: usize) -> Self {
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
            prefix: String::new(),
            ids: Vec::new(),
            words: HashMap::new(),
            windows: HashMap::new(),
            print: (0, 0),
            lead,
        }
    }

    pub(crate) fn reset(&mut self) {
        self.prefix.clear();
        self.ids.clear();
        self.words.clear();
        self.windows.clear();
        self.print = (0, 0);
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

    fn push(&mut self, word: &str) {
        let next = u32::try_from(self.words.len()).unwrap_or(u32::MAX);
        let id = *self.words.entry(word.into()).or_insert(next);
        self.print = self.rolled(id);
        self.ids.push(id);
        if self.ids.len() >= self.n {
            let start = u32::try_from(self.ids.len() - self.n).unwrap_or(u32::MAX);
            self.windows.entry(self.print).or_default().push(start);
        }
    }

    /// Whether the last `n` words of `text` occur `k` times in it, and how many bytes of it
    /// were walked to say so. Walks only the part past the text last scanned when `text`
    /// extends it, and all of `text` otherwise.
    pub(crate) fn decide(&mut self, text: &str, k: usize) -> (bool, usize) {
        if self.n == 0 {
            return (false, 0);
        }
        if !text.as_bytes().starts_with(self.prefix.as_bytes()) {
            self.reset();
        }
        let start = self.prefix.len();
        let rem = &text[start..];
        let mut tail: Option<&str> = None;
        let mut committed = 0;
        for w in rem.split_whitespace() {
            let end = w.as_ptr() as usize - rem.as_ptr() as usize + w.len();
            match rem[end..].chars().next() {
                Some(c) => {
                    self.push(w);
                    committed = end + c.len_utf8();
                }
                None => tail = Some(w),
            }
        }
        self.prefix.push_str(&rem[..committed]);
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
                    let mut pat = self.ids[self.ids.len() + 1 - self.n..].to_vec();
                    pat.push(id);
                    self.confirm(bucket, &pat, k - 1, &mut work)
                }
            }
            Some(_) => false,
            None if self.ids.len() >= self.n => {
                let bucket = self.windows.get(&self.print).map_or(&[][..], Vec::as_slice);
                bucket.len() >= k && {
                    let pat = &self.ids[self.ids.len() - self.n..];
                    self.confirm(bucket, pat, k, &mut work)
                }
            }
            None => false,
        };
        (held, rem.len() + work)
    }

    /// Whether `need` of the windows starting at `bucket` (the ones with the fingerprint of
    /// `pat`) hold exactly the words `pat`: a fingerprint hit is confirmed word by word, so
    /// text built to collide cannot make the guard hold. The words compared are added to `work`
    /// and charged like bytes walked. This runs when the fingerprints already say the guard
    /// holds, which ends a stream, so it is not on the path of each call.
    fn confirm(&self, bucket: &[u32], pat: &[u32], need: usize, work: &mut usize) -> bool {
        let mut seen = 0;
        for &start in bucket {
            let start = start as usize;
            *work += self.n;
            if self.ids[start..start + self.n] == *pat {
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
    use super::Scan;

    /// The detector on a whole text, from a fresh scan.
    fn repeats(text: &str, n: usize, k: usize) -> bool {
        Scan::new(n).decide(text, k).0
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
            let mut scan = Scan::new(3);
            let mut at = 0;
            while at < text.len() {
                at = (at + cut).min(text.len());
                let (held, _) = scan.decide(&text[..at], 4);
                assert_eq!(held, repeats(&text[..at], 3, 4), "cut {cut} at {at}");
            }
        }
    }

    #[test]
    fn a_text_that_does_not_extend_the_last_starts_over() {
        let mut scan = Scan::new(1);
        assert!(scan.decide("x x x", 3).0);
        assert!(!scan.decide("y z", 2).0);
        assert!(scan.decide("y y", 2).0);
        assert!(!scan.decide("ab", 2).0, "a longer word is not its prefix");
        assert!(!scan.decide("abc", 2).0);
    }

    #[test]
    fn a_call_walks_only_what_is_new() {
        let mut scan = Scan::new(2);
        let text = "abc ".repeat(1000);
        let (held, first) = scan.decide(&text, 3);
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
        let (_, next) = scan.decide(&longer, 3);
        assert_eq!(next, "def ".len());
        let (_, tail) = scan.decide(&format!("{longer}gh"), 3);
        assert_eq!(tail, "gh".len());
        let (_, again) = scan.decide(&format!("{longer}ghi "), 3);
        assert_eq!(again, "ghi ".len(), "an unfinished word is walked again");
    }
}
