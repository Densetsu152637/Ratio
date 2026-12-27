//! Exact word IDs from trie transitions keyed by a parent ID and one Unicode scalar.

use std::collections::HashMap;

use crate::heap::{Charge, Heap, HeapExhausted, cost};

const ROOT: u32 = 0;

/// Interns word prefixes across one scan, including the unfinished word.
#[derive(Debug)]
pub(super) struct Cursor {
    transitions: HashMap<(u32, char), u32>,
    node: u32,
    charge: Charge,
}

impl Default for Cursor {
    fn default() -> Self {
        Self {
            transitions: HashMap::new(),
            node: ROOT,
            charge: Charge::none(),
        }
    }
}

impl Cursor {
    /// Extends the pending word by one non-whitespace character supplied by the scanner.
    ///
    /// Returns a heap error if a new edge exceeds the heap limit or the ID space.
    pub(super) fn feed(&mut self, heap: &Heap, ch: char) -> Result<(), HeapExhausted> {
        let edge = (self.node, ch);
        if let Some(&id) = self.transitions.get(&edge) {
            self.node = id;
            return Ok(());
        }
        let id = u32::try_from(self.transitions.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .ok_or(HeapExhausted)?;

        // The fixed map-entry charge covers the compact edge (three 32-bit fields), with
        // headroom for bucket slack, control bytes and both tables during geometric growth.
        // Each edge can identify a later word, so its charge lasts for the whole cursor.
        let previous_charge = self.charge.bytes();
        self.charge.grow(heap, cost::MAP_NODE)?;
        if self.transitions.try_reserve(1).is_err() {
            self.charge.shrink_to(previous_charge);
            return Err(HeapExhausted);
        }
        self.transitions.insert(edge, id);
        self.node = id;
        Ok(())
    }

    /// Returns the current nonempty word's ID and resets to the start of the next word.
    pub(super) fn finish(&mut self) -> Option<u32> {
        let id = self.pending();
        self.node = ROOT;
        id
    }

    /// Returns the current nonempty word's ID while leaving the word open for extension.
    pub(super) fn pending(&self) -> Option<u32> {
        (self.node != ROOT).then_some(self.node)
    }
}

#[cfg(test)]
mod tests {
    use super::{Cursor, Heap, HeapExhausted, cost};

    #[test]
    fn repeats_prefix_ids_across_finished_words() {
        let heap = Heap::unmetered();
        let mut cursor = Cursor::default();

        assert_eq!(cursor.pending(), None);
        assert_eq!(cursor.finish(), None);
        cursor.feed(&heap, 'é').unwrap();
        let prefix = cursor.pending().unwrap();
        cursor.feed(&heap, '水').unwrap();
        let word = cursor.finish().unwrap();
        assert_ne!(word, prefix);
        assert_eq!(cursor.pending(), None);

        cursor.feed(&heap, 'é').unwrap();
        assert_eq!(cursor.finish(), Some(prefix));
        cursor.feed(&heap, 'é').unwrap();
        cursor.feed(&heap, '水').unwrap();
        assert_eq!(cursor.pending(), Some(word));
    }

    #[test]
    fn distinct_unicode_spellings_have_distinct_ids() {
        let heap = Heap::unmetered();
        let mut cursor = Cursor::default();

        cursor.feed(&heap, 'é').unwrap();
        let precomposed = cursor.finish().unwrap();
        cursor.feed(&heap, 'e').unwrap();
        cursor.feed(&heap, '\u{301}').unwrap();
        assert_ne!(cursor.finish().unwrap(), precomposed);
    }

    #[test]
    fn each_new_edge_is_charged_until_drop() {
        let heap = Heap::with_limit(cost::MAP_NODE);
        let ledger = heap.ledger().unwrap();
        let mut cursor = Cursor::default();

        assert_eq!(ledger.live(), 0);
        cursor.feed(&heap, 'x').unwrap();
        let word = cursor.pending();
        assert_eq!(ledger.live(), cost::MAP_NODE);
        assert_eq!(cursor.feed(&heap, 'y'), Err(HeapExhausted));
        assert_eq!(cursor.finish(), word);
        assert_eq!(cursor.feed(&heap, 'y'), Err(HeapExhausted));
        assert_eq!(cursor.pending(), None);

        cursor.feed(&heap, 'x').unwrap();
        assert_eq!(cursor.finish(), word);
        assert_eq!(ledger.live(), cost::MAP_NODE);
        drop(cursor);
        assert_eq!(ledger.live(), 0);
    }
}
