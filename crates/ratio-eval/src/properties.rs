//! Property tests of the representations (chapter 06, `data`): persistent lists and maps
//! agree with a simple model and stay balanced, and **no container with a labelled leaf has a
//! clear summary bit**, whatever operations built it, including labels a replay adds and
//! values restored from a cache entry.

use std::collections::BTreeMap;

use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::List;
use crate::pmap::Map;
use crate::value::Value;

/// A small deterministic generator (xorshift64*), so failures reproduce.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n.max(1)
    }

    fn labels(&mut self) -> Labels {
        if self.below(5) == 0 {
            Labels::source(u32::try_from(self.below(3)).unwrap_or(0))
        } else {
            Labels::NONE
        }
    }

    fn leaf(&mut self) -> Value {
        let l = self.labels();
        match self.below(3) {
            0 => Value::int(i64::try_from(self.below(100)).unwrap_or(0)).with_labels(l),
            1 => Value::text(["a", "bb", "ccc"][usize::try_from(self.below(3)).unwrap_or(0)])
                .with_labels(l),
            _ => Value::bool(self.below(2) == 0).with_labels(l),
        }
    }
}

fn holds(v: &Value) -> bool {
    v.summaries_hold() && v.quick().contains(v.scan())
}

#[test]
fn lists_agree_with_a_model_and_keep_their_summaries() {
    let heap = Heap::unmetered();
    for seed in 1..40u64 {
        let mut rng = Rng(seed * 7919);
        let mut list = List::empty();
        let mut model: Vec<Value> = Vec::new();
        for _ in 0..300 {
            match rng.below(5) {
                0 | 1 => {
                    let v = rng.leaf();
                    list = list.push(&heap, v.clone()).unwrap();
                    model.push(v);
                }
                2 => {
                    let n = rng.below(40);
                    let extra: Vec<Value> = (0..n).map(|_| rng.leaf()).collect();
                    let other = List::from_vec(&heap, extra.clone()).unwrap();
                    list = list.concat(&heap, &other).unwrap();
                    model.extend(extra);
                }
                3 if !model.is_empty() => {
                    let a = rng.below(model.len() as u64);
                    let b = a + rng.below(model.len() as u64 - a + 1);
                    list = list.slice(&heap, a, b).unwrap();
                    model =
                        model[usize::try_from(a).unwrap()..usize::try_from(b).unwrap()].to_vec();
                }
                _ if !model.is_empty() => {
                    let i = rng.below(model.len() as u64);
                    let v = rng.leaf();
                    list = list.set(&heap, i, v.clone()).unwrap();
                    model[usize::try_from(i).unwrap()] = v;
                }
                _ => {}
            }
            assert!(
                list.well_formed(),
                "seed {seed}: unbalanced or mis-summarised"
            );
            assert_eq!(list.len(), model.len() as u64);
            let value = Value::new_list(list.clone());
            assert!(
                holds(&value),
                "seed {seed}: a labelled leaf under a clear summary"
            );
            let want = model.iter().fold(Labels::NONE, |l, v| l | v.labels);
            assert_eq!(value.scan(), want, "seed {seed}");
        }
        let got = list.to_vec();
        assert_eq!(got.len(), model.len());
        for (g, m) in got.iter().zip(model.iter()) {
            assert!(crate::ops::eq(g, m));
        }
        // The height stays logarithmic.
        assert!(u64::from(list.height()) <= 2 + 2 * u64::from(64 - list.len().leading_zeros()));
    }
}

#[test]
fn maps_agree_with_a_model_and_keep_their_summaries() {
    let heap = Heap::unmetered();
    for seed in 1..40u64 {
        let mut rng = Rng(seed * 104_729);
        let mut map = Map::empty();
        let mut model: BTreeMap<i64, Value> = BTreeMap::new();
        for _ in 0..300 {
            let k = i64::try_from(rng.below(60)).unwrap_or(0);
            if rng.below(3) == 0 {
                map = map.remove(&heap, &Value::int(k)).unwrap();
                model.remove(&k);
            } else {
                let v = rng.leaf();
                map = map.insert(&heap, Value::int(k), v.clone()).unwrap();
                model.insert(k, v);
            }
            assert!(map.well_formed(), "seed {seed}");
            assert_eq!(map.len(), model.len() as u64);
            assert!(holds(&Value::new_map(map.clone())), "seed {seed}");
        }
        let mut keys = Vec::new();
        map.for_each(&mut |k, _| keys.push(k.as_int().unwrap()));
        assert_eq!(keys, model.keys().copied().collect::<Vec<_>>());
    }
}

/// Random nested values: lists, tuples and records of leaves and of each other.
fn nested(rng: &mut Rng, depth: u32) -> Value {
    if depth == 0 || rng.below(3) == 0 {
        return rng.leaf();
    }
    let n = rng.below(4);
    let items: Vec<Value> = (0..n).map(|_| nested(rng, depth - 1)).collect();
    let l = rng.labels();
    match rng.below(3) {
        0 => Value::list(items).unwrap().with_labels(l),
        1 => Value::tuple(items).unwrap().with_labels(l),
        _ => {
            let fields: Vec<(String, Value)> = items
                .into_iter()
                .enumerate()
                .map(|(i, v)| (format!("f{i}"), v))
                .collect();
            Value::record(
                fields
                    .iter()
                    .map(|(n, v)| (n.as_str(), v.clone()))
                    .collect(),
            )
            .unwrap()
            .with_labels(l)
        }
    }
}

#[test]
fn no_container_with_a_labelled_leaf_has_a_clear_summary() {
    let heap = Heap::unmetered();
    for seed in 1..300u64 {
        let mut rng = Rng(seed * 31);
        let v = nested(&mut rng, 5);
        assert!(holds(&v), "seed {seed}");
        // The debug-build sink scan agrees with the summary bit.
        assert_eq!(crate::sink::check(&v).is_err(), !v.scan().is_empty());
        // Labels a replay adds (chapter 01: the union of the recorded labels and those the
        // replaying session's rules set) keep the invariant: they are added, never removed.
        let replayed = v.clone().with_labels(Labels::source(7));
        assert!(holds(&replayed) && replayed.scan().contains(v.scan() | Labels::source(7)));
        // Declassification removes every label, everywhere.
        let open = v.declassified(&heap).unwrap();
        assert!(open.scan().is_empty() && open.quick().is_empty());
        assert!(crate::ops::eq(&open, &v));
    }
}

/// A random `Json` tree with labels on random nodes, object keys included.
fn json_tree(rng: &mut Rng, depth: u32) -> Value {
    use crate::value::{Json, Str};
    let h = Heap::unmetered();
    let l = rng.labels();
    let node = if depth == 0 || rng.below(3) == 0 {
        match rng.below(5) {
            0 => Json::Null,
            1 => Json::Bool(rng.below(2) == 0),
            2 => Json::Int(i64::try_from(rng.below(1000)).unwrap_or(0) - 500),
            #[allow(clippy::cast_precision_loss, reason = "a test float")]
            3 => Json::Float(rng.below(1000) as f64 / 7.0),
            _ => Json::Str(Str::plain(&format!("s{}", rng.below(100)))),
        }
    } else if rng.below(2) == 0 {
        let items = (0..rng.below(4))
            .map(|_| json_tree(rng, depth - 1))
            .collect();
        Json::Array(crate::plist::List::from_vec(&h, items).unwrap())
    } else {
        let entries: Vec<(Value, Value)> = (0..rng.below(4))
            .map(|i| {
                let k = Value::text(&format!("k{i}")).with_labels(rng.labels());
                (k, json_tree(rng, depth - 1))
            })
            .collect();
        Json::Object(entries.into())
    };
    Value::new_json(&h, node).unwrap().with_labels(l)
}

/// Every node's own labels, in document order (keys before their values).
fn own_labels(v: &Value, out: &mut Vec<Labels>) {
    out.push(v.labels);
    v.for_each_child(&mut |c| own_labels(c, out));
}

/// A `ratio_cache` entry (and package state) stores a value's JSON with the labels of every
/// node, and a restore puts each back where it was: a value cached while labelled comes back
/// labelled, node for node, and its summaries hold.
#[test]
fn values_restored_from_a_cache_entry_keep_every_label() {
    let heap = Heap::unmetered();
    for seed in 1..200u64 {
        let mut rng = Rng(seed * 131);
        let v = json_tree(&mut rng, 5);
        let text = crate::control::store::encode_json(&v, 1 << 20).unwrap();
        let restored = crate::control::store::decode_json(&heap, &text).unwrap();
        assert!(holds(&restored), "seed {seed}");
        let (mut a, mut b) = (Vec::new(), Vec::new());
        own_labels(&v, &mut a);
        own_labels(&restored, &mut b);
        assert_eq!(a, b, "seed {seed}: a restored node lost or gained a label");
        assert!(crate::ops::eq(&restored, &v), "seed {seed}");
    }
}
