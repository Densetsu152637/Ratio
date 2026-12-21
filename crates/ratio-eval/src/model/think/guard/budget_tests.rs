use super::Scan;
use crate::heap::{Heap, HeapExhausted};

fn reference_repeats(text: &str, n: usize, k: usize) -> bool {
    let words: Vec<_> = text.split_whitespace().collect();
    if words.len() < n {
        return false;
    }
    let trailing = &words[words.len() - n..];
    let matches = words.windows(n).filter(|window| *window == trailing);
    matches.count() >= k
}

fn check_stream_prefixes(text: &str, n: usize, k: usize) {
    let heap = Heap::unmetered();
    let mut scan = Scan::new(n, k);
    let boundaries = text
        .char_indices()
        .map(|(start, _)| start)
        .chain(std::iter::once(text.len()));
    for end in boundaries {
        let prefix = &text[..end];
        let expected = reference_repeats(prefix, n, k);
        let (stream, _) = scan.advance(&heap, prefix).unwrap();
        let (direct, _) = Scan::new(n, k).advance(&heap, prefix).unwrap();
        assert_eq!(stream, expected, "stream for n={n}, k={k}, {prefix:?}");
        assert_eq!(direct, expected, "direct for n={n}, k={k}, {prefix:?}");
    }
}

#[test]
fn stream_and_direct_match_exact_overlapping_windows_at_every_utf8_boundary() {
    for text in [
        " \t a a a\na a A a! a a ",
        "\u{2003}é\u{00a0}é\u{2003}é! e\u{0301} é\u{00a0}é",
        "猫 🙂 猫 🙂\u{2003}猫 🙂x",
    ] {
        for (n, k) in [(1, 1), (2, 1), (1, 2), (2, 2), (2, 3), (3, 3), (10, 1)] {
            check_stream_prefixes(text, n, k);
        }
    }
}

#[test]
fn fragmented_unicode_word_charges_only_appended_bytes() {
    let heap = Heap::unmetered();
    let mut scan = Scan::new(2, 1);
    let mut text = String::new();
    assert_eq!(scan.advance(&heap, &text).unwrap(), (false, 0));

    for _ in 0..128 {
        let chunk = "\u{00e9}\u{732b}\u{1f642}";
        text.push_str(chunk);
        assert_eq!(scan.advance(&heap, &text).unwrap(), (false, chunk.len()));
        assert_eq!(scan.advance(&heap, &text).unwrap(), (false, 0));
    }

    let separator = "\u{2003}";
    text.push_str(separator);
    assert_eq!(
        scan.advance(&heap, &text).unwrap(),
        (false, separator.len())
    );

    let last = '\u{00e9}';
    text.push(last);
    assert_eq!(scan.advance(&heap, &text).unwrap(), (true, last.len_utf8()));
    assert_eq!(scan.advance(&heap, &text).unwrap(), (true, 0));
}

#[test]
fn many_overlapping_matches_have_linear_work_with_or_without_trailing_space() {
    let heap = Heap::unmetered();
    let (n, k) = (128, 128);
    let word_count = n + k - 1;
    let text = "x ".repeat(word_count);
    for input in [text.trim_end(), text.as_str()] {
        let (held, work) = Scan::new(n, k).advance(&heap, input).unwrap();
        assert!(held, "the trailing window has exactly {k} occurrences");
        // Candidate checks are capped by the word count. The exact fallback adds at most
        // three work units per pattern word and two per input word.
        let bound = input.len() + 6 * word_count;
        assert!(work <= bound, "charged {work} work units, limit {bound}");
    }
}

#[test]
fn an_unfinished_word_can_exhaust_heap() {
    let heap = Heap::with_limit(0);
    let result = Scan::new(2, 1).advance(&heap, "\u{1f642}");
    assert_eq!(result, Err(HeapExhausted));
}

#[test]
fn fallback_scratch_respects_and_returns_heap_budget() {
    const LIMIT: u64 = 64 * 1024;
    let (n, k) = (128, 128);
    let prefix = "x ".repeat(n + k - 2);
    let text = format!("{prefix}x");
    for exhaust_heap in [false, true] {
        let heap = Heap::with_limit(LIMIT);
        let ledger = heap.ledger().unwrap();
        let mut scan = Scan::new(n, k);
        assert!(!scan.advance(&heap, &prefix).unwrap().0);
        let indexed = ledger.live();

        // The last word is already known and stays unfinished. Only the bounded
        // fallback needs new space to confirm this last occurrence.
        let reservation = exhaust_heap.then(|| heap.alloc(LIMIT - indexed).unwrap());
        let result = scan.advance(&heap, &text);
        if exhaust_heap {
            assert_eq!(result, Err(HeapExhausted));
        } else {
            assert!(result.unwrap().0);
            assert!(ledger.peak() > indexed);
            assert_eq!(ledger.live(), indexed, "scratch charge should be returned");
        }

        drop(reservation);
        drop(scan);
        assert_eq!(ledger.live(), 0);
    }
}
