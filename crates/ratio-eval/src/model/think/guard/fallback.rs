use crate::heap::{Heap, HeapExhausted, cost};

/// Checks whether the trailing `n` words occur at least `k` times, including overlaps.
/// Both parameters must be positive. The optional final word participates in the search
/// and the trailing pattern without being appended to the committed IDs.
///
/// The work charge is at most `3 * n + 2 * total_words`. The prefix table writes `n`
/// slots. Each of its remaining `n - 1` input words and each search word ends with
/// one comparison. Each additional comparison follows a shorter prefix, decreasing
/// the matched length by at least one. Only a successful comparison can increase
/// that length, by one, so extra comparisons cannot outnumber processed words.
///
/// Returns a heap error if the `n` scratch slots cannot be allocated. Their charge
/// is released before returning.
pub(super) fn repeats(
    heap: &Heap,
    ids: &[u32],
    tail: Option<u32>,
    n: usize,
    k: usize,
) -> Result<(bool, usize), HeapExhausted> {
    let total_words = ids.len() + usize::from(tail.is_some());
    if n > total_words || k > total_words - n + 1 {
        return Ok((false, 0));
    }
    if k == 1 {
        return Ok((true, 0));
    }

    let committed_pattern = &ids[total_words - n..];
    let pattern_word = |index: usize| {
        committed_pattern
            .get(index)
            .copied()
            .or(tail)
            .expect("every pattern position is committed or the final word")
    };

    let _charge = heap.alloc(cost::SLOT.saturating_mul(n as u64))?;
    let mut prefix = Vec::new();
    prefix.try_reserve_exact(n).map_err(|_| HeapExhausted)?;
    prefix.push(0);
    let mut work = n;
    for index in 1..n {
        let matched = next_match(
            &prefix,
            &pattern_word,
            prefix[index - 1],
            pattern_word(index),
            &mut work,
        );
        prefix.push(matched);
    }

    let mut seen = 0;
    let mut matched = 0;
    for word in ids.iter().copied().chain(tail) {
        matched = next_match(&prefix, &pattern_word, matched, word, &mut work);
        if matched == n {
            seen += 1;
            if seen == k {
                return Ok((true, work));
            }
            matched = prefix[n - 1];
        }
    }
    Ok((false, work))
}

fn next_match(
    prefix: &[usize],
    pattern_word: &impl Fn(usize) -> u32,
    mut matched: usize,
    word: u32,
    work: &mut usize,
) -> usize {
    loop {
        *work = work.saturating_add(1);
        if pattern_word(matched) == word {
            return matched + 1;
        }
        if matched == 0 {
            return 0;
        }
        matched = prefix[matched - 1];
    }
}

#[cfg(test)]
mod tests {
    use super::{Heap, HeapExhausted, cost, repeats};

    #[test]
    fn handles_boundaries_without_scratch() {
        let heap = Heap::with_limit(0);
        assert_eq!(repeats(&heap, &[], None, 1, 1), Ok((false, 0)));
        assert_eq!(repeats(&heap, &[], Some(0), 2, 1), Ok((false, 0)));
        assert_eq!(repeats(&heap, &[], Some(0), 1, 1), Ok((true, 0)));
        assert_eq!(repeats(&heap, &[0], None, 1, 1), Ok((true, 0)));
        assert_eq!(repeats(&heap, &[0], Some(0), 2, 2), Ok((false, 0)));
    }

    #[test]
    fn counts_overlaps_with_or_without_a_virtual_tail() {
        let heap = Heap::unmetered();
        let ids = [0, u32::MAX, 0, u32::MAX];
        assert!(repeats(&heap, &[0, 0, 0], None, 2, 2).unwrap().0);
        assert!(repeats(&heap, &ids, Some(0), 3, 2).unwrap().0);
        assert!(!repeats(&heap, &ids, Some(u32::MAX), 3, 2).unwrap().0);
        assert!(repeats(&heap, &ids, Some(0), 1, 3).unwrap().0);
    }

    #[test]
    fn meters_prefix_initialization_and_mismatch_work() {
        let heap = Heap::unmetered();
        let ids = [0; 256];
        let n = 17;
        let (held, work) = repeats(&heap, &ids, Some(1), n, 2).unwrap();
        assert!(!held);
        // All logical words must be visited, even though nearly every candidate
        // has a long common prefix with the trailing pattern.
        assert!(work >= n + ids.len() + 1);
        assert!(work <= 3 * n + 2 * (ids.len() + 1));
    }

    #[test]
    fn charges_and_releases_scratch() {
        let budget = 2 * cost::SLOT;
        let heap = Heap::with_limit(budget - 1);
        assert_eq!(repeats(&heap, &[0, 0], Some(0), 2, 2), Err(HeapExhausted));
        assert_eq!(heap.ledger().unwrap().live(), 0);

        let heap = Heap::with_limit(budget);
        assert!(repeats(&heap, &[0, 0], Some(0), 2, 2).unwrap().0);
        let ledger = heap.ledger().unwrap();
        assert_eq!(ledger.peak(), budget);
        assert_eq!(ledger.live(), 0);
    }
}
