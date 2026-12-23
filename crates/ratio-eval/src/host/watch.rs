//! The hidden-reasoning loop watch (chapter 05, "The loop watch"; `HOST_API_VERSION` 12).
//!
//! A host that streams a model's reasoning feeds each reasoning delta to a [`LoopDetector`] and
//! acts on the call's [`LoopWatch`] when it reports a loop. The reasoning text stays in the
//! host: the detector keeps only hashes of words, and the one thing that crosses back to the
//! interpreter is a [`LoopSignal`] of two numbers.

use std::collections::VecDeque;

/// The longest repeating block, in words, the detector looks for.
const MAX_PERIOD: usize = 64;
/// The fewest consecutive copies of a block that make a loop.
const MIN_REPEATS: u64 = 4;
/// The fewest words the copies must span, so a short phrase said a few times is not a loop.
const MIN_WORDS: u64 = 32;

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0100_0000_01b3;

/// A loop found in a call's reasoning: a block of `n` words seen `repeats` times in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoopSignal {
    pub n: u64,
    pub repeats: u64,
}

/// What the host does with the request when it detects a loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoopAction {
    /// Close the reasoning and answer, by the same continuation the thinking cap uses
    /// ([`ModelRequest::thinking_cap`](crate::host::ModelRequest::thinking_cap)). The reply
    /// holds the answer and the signal.
    ForceAnswer,
    /// Stop the request. The reply holds the signal (its text is not read) and the usage.
    Stop,
}

/// How a resampled request differs from the one it replaces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Resample {
    /// Added to the configured seed (the host's default seed when none is configured).
    pub seed_offset: u64,
    /// Added to the temperature the request would otherwise be sent with.
    pub temperature_delta: f64,
}

/// The loop watch of one request ([`ModelRequest::loop_watch`](crate::host::ModelRequest)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopWatch {
    pub action: LoopAction,
    pub resample: Option<Resample>,
}

/// Finds a repeating block in a stream of reasoning deltas, in bounded memory. Words are
/// separated by whitespace and may be split across deltas.
#[derive(Clone, Debug)]
pub struct LoopDetector {
    /// Hashes of the last words, newest last.
    words: VecDeque<u64>,
    /// For each period `p` (at index `p - 1`), how many of the latest words equal the word
    /// `p` before them.
    runs: [u64; MAX_PERIOD],
    /// The hash of the word being read, when one is.
    word: Option<u64>,
    found: bool,
}

impl Default for LoopDetector {
    fn default() -> LoopDetector {
        LoopDetector::new()
    }
}

impl LoopDetector {
    #[must_use]
    pub fn new() -> LoopDetector {
        LoopDetector {
            words: VecDeque::with_capacity(MAX_PERIOD),
            runs: [0; MAX_PERIOD],
            word: None,
            found: false,
        }
    }

    /// Reads the next delta of reasoning; the signal the first time a loop is complete.
    pub fn push(&mut self, delta: &str) -> Option<LoopSignal> {
        let mut signal = None;
        for c in delta.chars() {
            if self.found {
                break;
            }
            if c.is_whitespace() {
                if let Some(w) = self.word.take() {
                    signal = self.push_word(w);
                }
            } else {
                let mut h = self.word.unwrap_or(FNV_OFFSET);
                h = (h ^ u64::from(u32::from(c))).wrapping_mul(FNV_PRIME);
                self.word = Some(h);
            }
        }
        signal
    }

    fn push_word(&mut self, word: u64) -> Option<LoopSignal> {
        let len = self.words.len();
        let mut signal = None;
        for (i, run) in self.runs.iter_mut().enumerate() {
            let p = i + 1;
            let same = len >= p && self.words.get(len - p) == Some(&word);
            *run = if same { run.saturating_add(1) } else { 0 };
            let n = p as u64;
            let repeats = *run / n + 1;
            let span = run.saturating_add(n);
            // The shortest period that qualifies is the one reported.
            if signal.is_none() && repeats >= MIN_REPEATS && span >= MIN_WORDS {
                signal = Some(LoopSignal { n, repeats });
            }
        }
        if len == MAX_PERIOD {
            self.words.pop_front();
        }
        self.words.push_back(word);
        self.found = signal.is_some();
        signal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first(deltas: &[&str]) -> Option<LoopSignal> {
        let mut d = LoopDetector::new();
        deltas.iter().find_map(|x| d.push(x))
    }

    #[test]
    fn a_repeated_block_is_found_across_deltas() {
        let text = "let me check this again ".repeat(8);
        let (a, b) = text.split_at(37);
        let got = first(&[a, b]);
        assert_eq!(got, Some(LoopSignal { n: 5, repeats: 6 }));
    }

    #[test]
    fn one_word_needs_the_whole_span() {
        assert_eq!(first(&[&"wait ".repeat(31)]), None);
        assert_eq!(
            first(&[&"wait ".repeat(32)]),
            Some(LoopSignal { n: 1, repeats: 32 })
        );
    }

    #[test]
    fn text_that_does_not_repeat_is_not_a_loop() {
        let words: Vec<String> = (0..500).map(|i| i.to_string()).collect();
        let text = words.join(" ");
        assert_eq!(first(&[&text]), None);
    }

    #[test]
    fn a_loop_is_reported_once() {
        let mut d = LoopDetector::new();
        assert!(d.push(&"so ".repeat(40)).is_some());
        assert_eq!(d.push(&"so ".repeat(40)), None);
    }
}
