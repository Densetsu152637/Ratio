//! The wait-for graph of single-flight caches (chapter 06, `control`, "Caching"), shared by the
//! scheduler (which decides live whether a lookup may wait) and the tape's verification (which
//! checks recorded waits against recorded events alone), so both decide the same way.
//!
//! A node is a branch, named by its **normalised label**: its frame path, then `/` and its branch
//! path when it has one (`turn/c12#0.b2/judge@s30#1/c40#0.b0`). The edges are the open waits
//! (a waiter to the producer of the key it waits for) and the branch-ancestry edges the labels
//! imply (a branch waits for its own descendants, the labels that extend its own by `/`). A wait
//! of `w` for `p` closes a cycle when `p` reaches `w`.
//!
//! **Bounded work.** [`WaitGraph::reaches`] visits at most [`SEARCH_CAP`] waits and producers.
//! A search that would visit more is answered as a cycle: live, the lookup then computes
//! instead of waiting (always correct, merely not single-flight), and a recorded wait whose
//! search passes the cap is refused, which a recording never holds since the recording made
//! the same decision. So a lookup costs at most a constant, and verification stays linear in
//! the tape.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

/// The most waits and producers one search visits.
pub(crate) const SEARCH_CAP: usize = 4096;

/// A cache key's internal name.
pub(crate) type KeyDigest = [u8; 32];

/// The label `frame|branch` of a branch, normalised to a path (`frame/branch`).
pub(crate) fn normalise(label: &str) -> String {
    match label.split_once('|') {
        Some((f, b)) if !b.is_empty() => format!("{f}/{b}"),
        Some((f, _)) => f.to_owned(),
        None => label.to_owned(),
    }
}

/// Whether `node` is `ancestor` or below it (both normalised).
pub(crate) fn within(node: &str, ancestor: &str) -> bool {
    node == ancestor
        || (node.len() > ancestor.len()
            && node.starts_with(ancestor)
            && node.as_bytes()[ancestor.len()] == b'/')
}

/// A branch's position in branch-path order: its branch elements (`c<site>#<occ>.b<index>`,
/// and a `par_fold` step's `c<site>#<occ>.fold`, after every branch of its construct), in
/// order, ignoring frame elements; the label breaks ties.
pub(crate) fn order_key(normalised: &str) -> OrderKey {
    let mut key = Vec::new();
    for seg in normalised.split('/') {
        let Some(rest) = seg.strip_prefix('c') else {
            continue;
        };
        let Some((site, rest)) = rest.split_once('#') else {
            continue;
        };
        let Some((occ, idx)) = rest.split_once('.') else {
            continue;
        };
        let (Ok(site), Ok(occ)) = (site.parse::<u32>(), occ.parse::<u32>()) else {
            continue;
        };
        let idx = if idx == "fold" {
            u32::MAX
        } else if let Some(i) = idx.strip_prefix('b').and_then(|i| i.parse::<u32>().ok()) {
            i
        } else {
            continue;
        };
        key.push((site, occ, idx));
    }
    (key, normalised.to_owned())
}

/// A branch's place in branch-path order ([`order_key`]).
pub(crate) type OrderKey = (Vec<(u32, u32, u32)>, String);

/// What a search found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reach {
    /// The producer does not reach the looker: the looker may wait.
    No,
    /// It does (or the search passed its cap): the looker computes instead.
    Cycle,
}

/// The open waits and the current producer of every key in flight.
#[derive(Debug, Default)]
pub(crate) struct WaitGraph {
    /// Open waits: the waiter's normalised label, and the key it waits for.
    waits: BTreeMap<String, KeyDigest>,
    /// The producer of each key in flight (normalised).
    producers: HashMap<KeyDigest, Arc<str>>,
}

impl WaitGraph {
    pub(crate) fn set_producer(&mut self, key: KeyDigest, producer: &str) {
        self.producers.insert(key, Arc::from(producer));
    }

    pub(crate) fn clear_producer(&mut self, key: &KeyDigest) {
        self.producers.remove(key);
    }

    /// Whether `waiter` has an open wait.
    pub(crate) fn waiting(&self, waiter: &str) -> bool {
        self.waits.contains_key(waiter)
    }

    pub(crate) fn add_wait(&mut self, waiter: String, key: KeyDigest) {
        self.waits.insert(waiter, key);
    }

    pub(crate) fn remove_wait(&mut self, waiter: &str) {
        self.waits.remove(waiter);
    }

    /// Whether the current producer of `key` reaches `looker`: following ancestry (a branch
    /// reaches its descendants) and open waits (a waiter reaches the producer it waits for).
    /// Each producer visited and each wait examined costs a unit, plus one per 64 bytes of its
    /// label, so a search does a bounded amount of work however long the labels are.
    pub(crate) fn reaches(&self, key: &KeyDigest, looker: &str) -> Reach {
        let Some(start) = self.producers.get(key) else {
            return Reach::No;
        };
        let mut stack: Vec<Arc<str>> = vec![Arc::clone(start)];
        let mut seen: std::collections::HashSet<*const u8> = std::collections::HashSet::new();
        let mut spent = 0usize;
        while let Some(q) = stack.pop() {
            if !seen.insert(q.as_ptr()) {
                continue;
            }
            spent += 1 + q.len() / 64;
            if spent > SEARCH_CAP {
                return Reach::Cycle;
            }
            if within(looker, &q) {
                return Reach::Cycle;
            }
            // The waits of `q` itself and of every branch below it.
            let own = self.waits.get_key_value(&*q);
            let below = self.waits.range(format!("{q}/")..format!("{q}0"));
            for (w, k) in own.into_iter().chain(below) {
                spent += 1 + w.len() / 64;
                if spent > SEARCH_CAP {
                    return Reach::Cycle;
                }
                if let Some(p) = self.producers.get(k) {
                    stack.push(Arc::clone(p));
                }
            }
        }
        Reach::No
    }
}

/// Checks the cache events of a tape against each other, in sequence order (chapter 06,
/// `control`, "Caching"): a wait names the open producer of its own key, one with an earlier
/// miss and no end; no wait closes a cycle with the open waits and the branch-ancestry edges
/// (so none names the waiter's own ancestor); a promotion follows its producer's failure or
/// cancellation and picks the first open wait in branch-path order; a hit names a producer of
/// its key that succeeded (or the session's store); every lookup is decided once; and at the
/// end no producer or wait is open. Each event costs at most a search ([`SEARCH_CAP`]).
#[derive(Debug, Default)]
pub(crate) struct Verifier {
    producers: HashMap<String, Producer>,
    succeeded: std::collections::HashSet<(String, String)>,
    decided: std::collections::HashSet<String>,
    waits: HashMap<String, BTreeMap<OrderKey, String>>,
    wait_of: HashMap<String, (String, String)>,
    graph: WaitGraph,
}

#[derive(Debug)]
enum Producer {
    Open { at: String },
    Failed { at: String },
}

/// A lookup's key is made in the branch the event names: below its frame and branch path (in
/// the branch's own frame or a harness frame it opened), so a crafted tape cannot claim an
/// unrelated branch for it.
fn made_in(at: &str, branch: &str) -> Result<(), String> {
    let b = normalise(branch);
    let ok = at.len() > b.len() + 1 && at.starts_with(&b) && at.as_bytes()[b.len()] == b'/';
    if ok {
        Ok(())
    } else {
        Err(format!(
            "the lookup `{at}` is not made in its branch `{branch}`"
        ))
    }
}

fn key_of(cache: &str) -> KeyDigest {
    crate::builtins::blake3::hash(cache.as_bytes())
}

impl Verifier {
    fn decide(&mut self, at: &str) -> Result<(), String> {
        if self.decided.insert(at.to_owned()) {
            Ok(())
        } else {
            Err(format!("the cache lookup `{at}` is decided twice"))
        }
    }

    fn open_producer(&self, cache: &str, producer: &str) -> Result<(), String> {
        match self.producers.get(cache) {
            Some(Producer::Open { at }) if at == producer => Ok(()),
            _ => Err(format!(
                "a cache wait names `{producer}`, which is not the open producer of its key (no \
                 earlier miss, another key's, or ended)"
            )),
        }
    }

    fn not_failed(&self, cache: &str) -> Result<(), String> {
        if matches!(self.producers.get(cache), Some(Producer::Failed { .. })) {
            return Err("a cache event between a producer's failure and its promotion".to_owned());
        }
        Ok(())
    }

    pub(crate) fn miss(&mut self, at: &str, branch: &str, cache: &str) -> Result<(), String> {
        self.decide(at)?;
        made_in(at, branch)?;
        if self.producers.contains_key(cache) {
            return Err(format!(
                "the lookup `{at}` missed while its key had a producer"
            ));
        }
        self.producers
            .insert(cache.to_owned(), Producer::Open { at: at.to_owned() });
        self.graph.set_producer(key_of(cache), &normalise(branch));
        Ok(())
    }

    pub(crate) fn wait(
        &mut self,
        at: &str,
        branch: &str,
        cache: &str,
        producer: &str,
        cycle: bool,
    ) -> Result<(), String> {
        self.decide(at)?;
        made_in(at, branch)?;
        self.open_producer(cache, producer)?;
        let w = normalise(branch);
        let reach = self.graph.reaches(&key_of(cache), &w);
        if cycle {
            // A lookup that computed instead of waiting must have closed a cycle.
            return if reach == Reach::Cycle {
                Ok(())
            } else {
                Err(format!(
                    "the lookup `{at}` computed instead of waiting without a cycle"
                ))
            };
        }
        if self.graph.waiting(&w) {
            return Err(format!("the branch of `{at}` waits twice at once"));
        }
        if reach == Reach::Cycle {
            return Err(format!(
                "the wait `{at}` closes a wait-for cycle (its producer is the waiter's ancestor, \
                 or waits on it)"
            ));
        }
        self.graph.add_wait(w.clone(), key_of(cache));
        self.waits
            .entry(cache.to_owned())
            .or_default()
            .insert(order_key(&w), at.to_owned());
        self.wait_of.insert(at.to_owned(), (cache.to_owned(), w));
        Ok(())
    }

    pub(crate) fn hit(
        &mut self,
        at: &str,
        branch: &str,
        cache: &str,
        from: &str,
        stored: bool,
    ) -> Result<(), String> {
        self.decide(at)?;
        made_in(at, branch)?;
        self.not_failed(cache)?;
        let ok = if from == "store" {
            stored
        } else {
            self.succeeded
                .contains(&(cache.to_owned(), from.to_owned()))
        };
        if ok {
            Ok(())
        } else {
            Err(format!("the hit `{at}` names no value of its key"))
        }
    }

    fn close_waits(&mut self, cache: &str) {
        if let Some(ws) = self.waits.remove(cache) {
            for at in ws.into_values() {
                if let Some((_, w)) = self.wait_of.remove(&at) {
                    self.graph.remove_wait(&w);
                }
            }
        }
    }

    pub(crate) fn done(&mut self, at: &str, cache: &str, outcome: &str) -> Result<(), String> {
        match self.producers.get(cache) {
            Some(Producer::Open { at: p }) if p == at => {}
            _ => return Err(format!("`{at}` ended but is not its key's open producer")),
        }
        match outcome {
            "ok" => {
                self.succeeded.insert((cache.to_owned(), at.to_owned()));
                self.close_waits(cache);
                self.producers.remove(cache);
                self.graph.clear_producer(&key_of(cache));
            }
            "failed" | "cancelled" => {
                if self.waits.get(cache).is_none_or(BTreeMap::is_empty) {
                    self.producers.remove(cache);
                    self.graph.clear_producer(&key_of(cache));
                } else {
                    self.producers
                        .insert(cache.to_owned(), Producer::Failed { at: at.to_owned() });
                }
            }
            _ => return Err(format!("a producer ended `{outcome}`")),
        }
        Ok(())
    }

    pub(crate) fn promote(&mut self, at: &str, cache: &str, from: &str) -> Result<(), String> {
        match self.producers.get(cache) {
            Some(Producer::Failed { at: p }) if p == from => {}
            _ => {
                return Err(format!(
                    "the promotion of `{at}` follows no failure of `{from}`, its key's producer"
                ));
            }
        }
        let first = self
            .waits
            .get_mut(cache)
            .and_then(BTreeMap::pop_first)
            .map(|(_, a)| a);
        if first.as_deref() != Some(at) {
            return Err(format!(
                "the promotion of `{at}` is not of the first open wait in branch-path order"
            ));
        }
        let (_, w) = self.wait_of.remove(at).unwrap_or_default();
        self.graph.remove_wait(&w);
        self.producers
            .insert(cache.to_owned(), Producer::Open { at: at.to_owned() });
        self.graph.set_producer(key_of(cache), &w);
        Ok(())
    }

    pub(crate) fn leave(&mut self, at: &str, cache: &str) -> Result<(), String> {
        let Some((c, w)) = self.wait_of.remove(at) else {
            return Err(format!("`{at}` left a wait it was not in"));
        };
        if c != cache {
            return Err(format!("`{at}` left a wait of another key"));
        }
        self.graph.remove_wait(&w);
        if let Some(ws) = self.waits.get_mut(cache) {
            ws.remove(&order_key(&w));
        }
        if matches!(self.producers.get(cache), Some(Producer::Failed { .. }))
            && self.waits.get(cache).is_none_or(BTreeMap::is_empty)
        {
            self.producers.remove(cache);
            self.graph.clear_producer(&key_of(cache));
        }
        Ok(())
    }

    pub(crate) fn end(&self) -> Result<(), String> {
        if let Some(cache) = self.producers.keys().next() {
            return Err(format!(
                "the cache key `{cache}` has a producer still open at the end"
            ));
        }
        if !self.wait_of.is_empty() {
            return Err("a cache wait is still open at the end".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_normalise_and_nest() {
        assert_eq!(normalise("turn|c1#0.b2"), "turn/c1#0.b2");
        assert_eq!(normalise("turn"), "turn");
        assert!(within("turn/c1#0.b2/h@s5#0/c7#0.b0", "turn/c1#0.b2"));
        assert!(!within("turn/c1#0.b20", "turn/c1#0.b2"));
        assert!(within("turn", "turn"));
    }

    #[test]
    fn order_is_by_branch_elements() {
        let a = order_key("turn/c1#0.b2");
        let b = order_key("turn/c1#0.b10");
        let f = order_key("turn/c1#0.fold");
        assert!(a < b && b < f);
        assert_eq!(order_key("turn/h@s3#1/c7#0.b1").0, vec![(7, 0, 1)]);
    }

    #[test]
    fn an_ancestor_producer_and_a_transitive_wait_are_cycles() {
        let mut g = WaitGraph::default();
        let (k1, k2) = ([1; 32], [2; 32]);
        g.set_producer(k1, "turn");
        // A branch below the producer may not wait for it.
        assert_eq!(g.reaches(&k1, "turn/c1#0.b0"), Reach::Cycle);
        // b0 produces k2 and waits for k1's producer b1; b1 then looks up k2.
        g.set_producer(k1, "turn/c1#0.b1");
        g.set_producer(k2, "turn/c1#0.b0");
        assert_eq!(g.reaches(&k1, "turn/c1#0.b0"), Reach::No);
        g.add_wait("turn/c1#0.b0".into(), k1);
        assert_eq!(g.reaches(&k2, "turn/c1#0.b1"), Reach::Cycle);
        g.remove_wait("turn/c1#0.b0");
        assert_eq!(g.reaches(&k2, "turn/c1#0.b1"), Reach::No);
    }
}
