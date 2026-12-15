//! Persistent ordered maps (chapter 06, `data`, "Representations"): O(log n) get, set and
//! remove, and in-order iteration.
//!
//! A map is an AVL tree of entries, ordered by key (text by code point, integers, `false`
//! before `true`, unit variants by declaration order). Updates copy the path to the changed
//! entry. Every node records the [`Meta`] of its subtree, so the label summary is maintained
//! as the map is built; a node's meta covers its entries only, so a map's meta does not depend
//! on the shape of its tree.

use std::cmp::Ordering;
use std::sync::Arc;

use crate::heap::{Charge, Heap, cost};
use crate::labels::Labels;
use crate::plist::Retired;
use crate::value::{Fault, MAX_ELEMS, Meta, Repr, Value};

#[derive(Debug)]
pub(crate) struct MNode {
    key: Value,
    value: Value,
    left: Option<Arc<MNode>>,
    right: Option<Arc<MNode>>,
    height: u8,
    len: u64,
    meta: Meta,
    charge: Charge,
}

/// A persistent ordered map.
#[derive(Clone, Debug, Default)]
pub struct Map {
    root: Option<Arc<MNode>>,
}

fn rank(v: &Value) -> u8 {
    match v.repr {
        Repr::Bool(_) => 0,
        Repr::Int(_) => 1,
        Repr::Str(_) => 2,
        Repr::Variant(..) => 3,
        _ => 4,
    }
}

/// The order of map keys.
pub(crate) fn key_cmp(a: &Value, b: &Value) -> Ordering {
    match (&a.repr, &b.repr) {
        (Repr::Str(x), Repr::Str(y)) => {
            crate::work::add(1 + x.as_str().len().min(y.as_str().len()) as u64);
            x.as_str().cmp(y.as_str())
        }
        (Repr::Int(x), Repr::Int(y)) => {
            crate::work::add(1);
            x.cmp(y)
        }
        (Repr::Bool(x), Repr::Bool(y)) => {
            crate::work::add(1);
            x.cmp(y)
        }
        (Repr::Variant(e1, i1, _), Repr::Variant(e2, i2, _)) => {
            crate::work::add(1);
            (e1, i1).cmp(&(e2, i2))
        }
        // Keys the checker accepts beyond the four kinds (variants with payloads, tuples):
        // the natural order, which is total on them.
        _ if rank(a) == rank(b) => crate::ops::cmp_natural(a, b),
        _ => rank(a).cmp(&rank(b)),
    }
}

fn height(n: Option<&Arc<MNode>>) -> u8 {
    n.map_or(0, |n| n.height)
}

fn mk(
    heap: &Heap,
    key: Value,
    value: Value,
    left: Option<Arc<MNode>>,
    right: Option<Arc<MNode>>,
) -> Result<Arc<MNode>, Fault> {
    crate::work::add(1);
    let mut meta = Meta {
        summary: Labels::NONE,
        weight: 0,
        depth: 1,
    };
    meta.add(&key);
    meta.add(&value);
    for side in [&left, &right].into_iter().flatten() {
        meta = Meta::join(meta, side.meta);
    }
    let charge = heap.alloc(cost::MAP_NODE)?;
    Ok(Arc::new(MNode {
        height: height(left.as_ref())
            .max(height(right.as_ref()))
            .saturating_add(1),
        len: 1 + left.as_ref().map_or(0, |n| n.len) + right.as_ref().map_or(0, |n| n.len),
        meta: meta.check()?,
        key,
        value,
        left,
        right,
        charge,
    }))
}

/// The fault for a tree without the shape its balance rules guarantee (never raised on a tree
/// built by this module: it is a refusal where a panic would otherwise be).
fn shape(why: &str) -> Fault {
    Fault::Invalid(format!("map tree shape: {why}"))
}

/// A node for `key` over `left` and `right`, rotated so that the heights stay balanced (given
/// that they differ by at most two).
fn bal(
    heap: &Heap,
    key: Value,
    value: Value,
    left: Option<Arc<MNode>>,
    right: Option<Arc<MNode>>,
) -> Result<Arc<MNode>, Fault> {
    let (hl, hr) = (height(left.as_ref()), height(right.as_ref()));
    if hl > hr.saturating_add(1) {
        let l = left.ok_or_else(|| shape("taller, so present"))?;
        if height(l.left.as_ref()) >= height(l.right.as_ref()) {
            let new_right = mk(heap, key, value, l.right.clone(), right)?;
            return mk(
                heap,
                l.key.clone(),
                l.value.clone(),
                l.left.clone(),
                Some(new_right),
            );
        }
        let lr = l
            .right
            .clone()
            .ok_or_else(|| shape("taller than its sibling, so present"))?;
        let new_left = mk(
            heap,
            l.key.clone(),
            l.value.clone(),
            l.left.clone(),
            lr.left.clone(),
        )?;
        let new_right = mk(heap, key, value, lr.right.clone(), right)?;
        return mk(
            heap,
            lr.key.clone(),
            lr.value.clone(),
            Some(new_left),
            Some(new_right),
        );
    }
    if hr > hl.saturating_add(1) {
        let r = right.ok_or_else(|| shape("taller, so present"))?;
        if height(r.right.as_ref()) >= height(r.left.as_ref()) {
            let new_left = mk(heap, key, value, left, r.left.clone())?;
            return mk(
                heap,
                r.key.clone(),
                r.value.clone(),
                Some(new_left),
                r.right.clone(),
            );
        }
        let rl = (r.left.clone()).ok_or_else(|| shape("taller than its sibling, so present"))?;
        let new_left = mk(heap, key, value, left, rl.left.clone())?;
        let new_right = mk(
            heap,
            r.key.clone(),
            r.value.clone(),
            rl.right.clone(),
            r.right.clone(),
        )?;
        return mk(
            heap,
            rl.key.clone(),
            rl.value.clone(),
            Some(new_left),
            Some(new_right),
        );
    }
    mk(heap, key, value, left, right)
}

fn insert(
    heap: &Heap,
    n: Option<&Arc<MNode>>,
    key: Value,
    value: Value,
) -> Result<Arc<MNode>, Fault> {
    let Some(n) = n else {
        return mk(heap, key, value, None, None);
    };
    match key_cmp(&key, &n.key) {
        Ordering::Less => {
            let l = insert(heap, n.left.as_ref(), key, value)?;
            bal(
                heap,
                n.key.clone(),
                n.value.clone(),
                Some(l),
                n.right.clone(),
            )
        }
        Ordering::Greater => {
            let r = insert(heap, n.right.as_ref(), key, value)?;
            bal(
                heap,
                n.key.clone(),
                n.value.clone(),
                n.left.clone(),
                Some(r),
            )
        }
        // The key keeps the labels of both writes.
        Ordering::Equal => {
            let key = key.with_labels(n.key.quick());
            mk(heap, key, value, n.left.clone(), n.right.clone())
        }
    }
}

/// Whether an update may reuse node `n` in place: nothing else holds it, and its charge
/// is to this run's ledger.
fn held_alone(n: &Arc<MNode>, heap: &Heap) -> bool {
    Arc::strong_count(n) == 1 && Arc::weak_count(n) == 0 && n.charge.is_of(heap)
}

/// The rotation `bal` makes at one node of an insertion's path: left-left, left-right,
/// right-right or right-left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Rot {
    LeftLeft,
    LeftRight,
    RightRight,
    RightLeft,
}

impl Rot {
    /// The nodes `bal` makes for it.
    fn nodes(self) -> usize {
        match self {
            Rot::LeftLeft | Rot::RightRight => 2,
            Rot::LeftRight | Rot::RightLeft => 3,
        }
    }
}

/// An in-place insertion's plan: the side taken at each node of the path from the root (the
/// last `Equal` when the key is there), and the one rotation `insert` makes on the way up, if
/// any, at its level.
struct Plan {
    dirs: [Ordering; PATH],
    len: usize,
    found: bool,
    rot: Option<(usize, Rot)>,
}

/// The longest path an in-place insertion follows (an AVL tree of a million entries is at most
/// 29 deep); a longer one is copied.
const PATH: usize = 48;

impl Plan {
    fn dirs(&self) -> &[Ordering] {
        &self.dirs[..self.len]
    }
}

/// The plan of inserting `key` below `root`, when every node on the path is held alone and the
/// heights take the shape the plan can follow (at most one rotation, whose grandchild, if it
/// uses one, is on the path); `None` otherwise (the caller copies).
fn plan(root: &Arc<MNode>, heap: &Heap, key: &Value) -> Option<Plan> {
    let mut dirs = [Ordering::Equal; PATH];
    let mut nodes: [Option<&MNode>; PATH] = [None; PATH];
    let mut s = 0;
    let mut n = Some(root);
    while let Some(a) = n {
        if !held_alone(a, heap) || s == PATH {
            return None;
        }
        let d = key_cmp(key, &a.key);
        dirs[s] = d;
        nodes[s] = Some(a);
        s += 1;
        n = match d {
            Ordering::Less => a.left.as_ref(),
            Ordering::Greater => a.right.as_ref(),
            Ordering::Equal => None,
        };
    }
    let found = s > 0 && dirs[s - 1] == Ordering::Equal;
    // The heights of each path node's two sides after the insertion, bottom-up, as `bal` sees
    // them; a new entry is a leaf (no sides).
    let mut sides = [(0u8, 0u8); PATH];
    let mut h_child = u8::from(!found);
    let mut rot = None;
    for i in (0..s).rev() {
        let a = nodes[i]?;
        let (hl, hr) = match dirs[i] {
            Ordering::Less => (h_child, height(a.right.as_ref())),
            Ordering::Greater => (height(a.left.as_ref()), h_child),
            Ordering::Equal => (height(a.left.as_ref()), height(a.right.as_ref())),
        };
        let below = |j: usize| if j < s { sides[j] } else { (0, 0) };
        let one = |l: u8, r: u8| l.max(r).saturating_add(1);
        if hl > hr.saturating_add(1) || hr > hl.saturating_add(1) {
            if rot.is_some() || found {
                return None;
            }
            let (cl, cr) = below(i + 1);
            let (kind, res) = if hl > hr.saturating_add(1) {
                if cl >= cr {
                    (Rot::LeftLeft, one(cl, one(cr, hr)))
                } else {
                    if i + 1 >= s || dirs[i + 1] != Ordering::Greater {
                        return None;
                    }
                    let (gl, gr) = below(i + 2);
                    (Rot::LeftRight, one(one(cl, gl), one(gr, hr)))
                }
            } else if cr >= cl {
                (Rot::RightRight, one(one(hl, cl), cr))
            } else {
                if i + 1 >= s || dirs[i + 1] != Ordering::Less {
                    return None;
                }
                let (gl, gr) = below(i + 2);
                (Rot::RightLeft, one(one(hl, gl), one(gr, cr)))
            };
            rot = Some((i, kind));
            h_child = res;
        } else {
            sides[i] = (hl, hr);
            h_child = one(hl, hr);
        }
    }
    Some(Plan {
        dirs,
        len: s,
        found,
        rot,
    })
}

/// What a committed in-place insertion uses: the plan, a charge per path level (`None` for a
/// node the rotation replaces, whose copy `insert` drops), the rotation's charges in `bal`'s
/// order, and the entry. When the charges were made at once (`at_once`: the same bytes retired
/// as one), every reused node keeps its own and only the new entry takes `leaf`.
struct Commit<'a> {
    plan: Plan,
    at_once: bool,
    leaf: Option<Charge>,
    charges: Vec<Option<Charge>>,
    extra: std::vec::IntoIter<Charge>,
    key: &'a Value,
    value: &'a Value,
    old: &'a mut Retired,
}

/// Recomputes a reused node's height, length and meta from its entry and sides, as `mk` does.
fn refresh(n: &mut MNode) {
    crate::work::add(1);
    let mut meta = Meta {
        summary: Labels::NONE,
        weight: 0,
        depth: 1,
    };
    meta.add(&n.key);
    meta.add(&n.value);
    for side in [&n.left, &n.right].into_iter().flatten() {
        meta = Meta::join(meta, side.meta);
    }
    debug_assert!(
        meta.check().is_ok(),
        "an in-place path deeper than its new entry"
    );
    n.height = height(n.left.as_ref())
        .max(height(n.right.as_ref()))
        .saturating_add(1);
    n.len = 1 + n.left.as_ref().map_or(0, |x| x.len) + n.right.as_ref().map_or(0, |x| x.len);
    n.meta = meta;
}

/// Gives `n` its new charge, the old one retired.
fn recharge(n: &mut MNode, charge: Option<Charge>, old: &mut Retired) {
    old.charges.push(std::mem::replace(
        &mut n.charge,
        charge.unwrap_or(Charge::none()),
    ));
}

/// The node behind `n`, which the plan found no other tree shares (`Arc::get_mut`).
///
/// The commit phase (`commit_insert`, `rotate`) cannot fail, because the charges are already
/// taken and could not be undone. So the invariants the plan established are asserted here,
/// and in `rotate` where it takes the taller child or grandchild the rotation kind names: the
/// plan chose the kind from the heights it measured.
fn alone(n: &mut Arc<MNode>) -> &mut MNode {
    Arc::get_mut(n).expect("planned as held alone")
}

/// Commits the plan at `n`, the path's node at level `i`: nothing here can fail.
fn commit_insert(n: &mut Arc<MNode>, i: usize, cx: &mut Commit<'_>) {
    let node = alone(n);
    let dir = cx.plan.dirs()[i];
    if dir == Ordering::Equal {
        // The key keeps the labels of both writes.
        let key = cx.key.clone().with_labels(node.key.quick());
        cx.old.values.push(std::mem::replace(&mut node.key, key));
        cx.old
            .values
            .push(std::mem::replace(&mut node.value, cx.value.clone()));
        refresh(node);
        if !cx.at_once {
            recharge(node, cx.charges[i].take(), cx.old);
        }
        return;
    }
    let side = if dir == Ordering::Less {
        &mut node.left
    } else {
        &mut node.right
    };
    if let Some(child) = side {
        commit_insert(child, i + 1, cx);
    } else {
        // The new entry, charged at the bottom level.
        let mut leaf = MNode {
            key: cx.key.clone(),
            value: cx.value.clone(),
            left: None,
            right: None,
            height: 1,
            len: 1,
            meta: Meta::default(),
            charge: if cx.at_once {
                cx.leaf.take()
            } else {
                cx.charges[i + 1].take()
            }
            .unwrap_or(Charge::none()),
        };
        refresh(&mut leaf);
        *side = Some(Arc::new(leaf));
    }
    match cx.plan.rot {
        Some((at, kind)) if at == i => rotate(n, kind, cx),
        _ => {
            let node = alone(n);
            refresh(node);
            if !cx.at_once {
                recharge(node, cx.charges[i].take(), cx.old);
            }
        }
    }
}

/// `bal`'s rotation at `n`, reusing its nodes: each takes the charge of the node `bal` makes in
/// its place, in `bal`'s order; `n`'s old charge is retired (the copies of the child and
/// grandchild that `bal` drops were given back as it allocated). Charges made at once are not
/// moved: every node keeps its own.
fn rotate(n: &mut Arc<MNode>, kind: Rot, cx: &mut Commit<'_>) {
    let at_once = cx.at_once;
    let mut next = || (!at_once).then(|| cx.extra.next().unwrap_or(Charge::none()));
    let top = alone(n);
    match kind {
        Rot::LeftLeft => {
            let mut c = top.left.take().expect("the taller side");
            let (a1, a2) = (next(), next());
            let cn = alone(&mut c);
            top.left = cn.right.take();
            refresh(top);
            if let Some(a) = a1 {
                cx.old.charges.push(std::mem::replace(&mut top.charge, a));
            }
            let r = std::mem::replace(n, c);
            let cn = alone(n);
            cn.right = Some(r);
            refresh(cn);
            if let Some(a) = a2 {
                cn.charge = a;
            }
        }
        Rot::RightRight => {
            let mut c = top.right.take().expect("the taller side");
            let (a1, a2) = (next(), next());
            let cn = alone(&mut c);
            top.right = cn.left.take();
            refresh(top);
            if let Some(a) = a1 {
                cx.old.charges.push(std::mem::replace(&mut top.charge, a));
            }
            let r = std::mem::replace(n, c);
            let cn = alone(n);
            cn.left = Some(r);
            refresh(cn);
            if let Some(a) = a2 {
                cn.charge = a;
            }
        }
        Rot::LeftRight => {
            let mut c = top.left.take().expect("the taller side");
            let (a1, a2, a3) = (next(), next(), next());
            let cn = alone(&mut c);
            let mut g = cn.right.take().expect("the taller grandchild");
            let gn = alone(&mut g);
            cn.right = gn.left.take();
            refresh(cn);
            if let Some(a) = a1 {
                cn.charge = a;
            }
            top.left = gn.right.take();
            refresh(top);
            if let Some(a) = a2 {
                cx.old.charges.push(std::mem::replace(&mut top.charge, a));
            }
            let r = std::mem::replace(n, g);
            let gn = alone(n);
            gn.left = Some(c);
            gn.right = Some(r);
            refresh(gn);
            if let Some(a) = a3 {
                gn.charge = a;
            }
        }
        Rot::RightLeft => {
            let mut c = top.right.take().expect("the taller side");
            let (a1, a2, a3) = (next(), next(), next());
            let cn = alone(&mut c);
            let mut g = cn.left.take().expect("the taller grandchild");
            let gn = alone(&mut g);
            top.right = gn.left.take();
            refresh(top);
            if let Some(a) = a1 {
                cx.old.charges.push(std::mem::replace(&mut top.charge, a));
            }
            cn.left = gn.right.take();
            refresh(cn);
            if let Some(a) = a2 {
                cn.charge = a;
            }
            let r = std::mem::replace(n, g);
            let gn = alone(n);
            gn.left = Some(r);
            gn.right = Some(c);
            refresh(gn);
            if let Some(a) = a3 {
                gn.charge = a;
            }
        }
    }
}

type Entry = (Value, Value);

/// A perfectly balanced tree of the next `n` entries of `it` (its depth is log n).
fn build_sorted(
    heap: &Heap,
    it: &mut dyn Iterator<Item = Entry>,
    n: usize,
) -> Result<Option<Arc<MNode>>, Fault> {
    if n == 0 {
        return Ok(None);
    }
    let left_n = (n - 1) / 2;
    let left = build_sorted(heap, it, left_n)?;
    let (key, value) = it
        .next()
        .ok_or_else(|| Fault::Invalid("too few entries".to_owned()))?;
    let right = build_sorted(heap, it, n - 1 - left_n)?;
    mk(heap, key, value, left, right).map(Some)
}

fn remove_min(heap: &Heap, n: &Arc<MNode>) -> Result<(Entry, Option<Arc<MNode>>), Fault> {
    match &n.left {
        None => Ok(((n.key.clone(), n.value.clone()), n.right.clone())),
        Some(l) => {
            let (min, rest) = remove_min(heap, l)?;
            Ok((
                min,
                Some(bal(
                    heap,
                    n.key.clone(),
                    n.value.clone(),
                    rest,
                    n.right.clone(),
                )?),
            ))
        }
    }
}

/// `None` when the key is absent; else the new subtree (itself `None` when empty).
#[allow(
    clippy::option_option,
    reason = "absent key, or a subtree that may be empty"
)]
fn remove(
    heap: &Heap,
    n: Option<&Arc<MNode>>,
    key: &Value,
) -> Result<Option<Option<Arc<MNode>>>, Fault> {
    let Some(n) = n else {
        return Ok(None);
    };
    match key_cmp(key, &n.key) {
        Ordering::Less => match remove(heap, n.left.as_ref(), key)? {
            None => Ok(None),
            Some(l) => Ok(Some(Some(bal(
                heap,
                n.key.clone(),
                n.value.clone(),
                l,
                n.right.clone(),
            )?))),
        },
        Ordering::Greater => match remove(heap, n.right.as_ref(), key)? {
            None => Ok(None),
            Some(r) => Ok(Some(Some(bal(
                heap,
                n.key.clone(),
                n.value.clone(),
                n.left.clone(),
                r,
            )?))),
        },
        Ordering::Equal => match (&n.left, &n.right) {
            (None, r) => Ok(Some(r.clone())),
            (l, None) => Ok(Some(l.clone())),
            (Some(_), Some(r)) => {
                let ((k, v), rest) = remove_min(heap, r)?;
                Ok(Some(Some(bal(heap, k, v, n.left.clone(), rest)?)))
            }
        },
    }
}

impl MNode {
    /// Moves the node's entry and subtrees onto the drop work-list.
    pub(crate) fn take_children(&mut self, stack: &mut Vec<crate::drop::Garbage>) {
        stack.push(crate::drop::Garbage::Value(std::mem::take(&mut self.key)));
        stack.push(crate::drop::Garbage::Value(std::mem::take(&mut self.value)));
        for side in [self.left.take(), self.right.take()].into_iter().flatten() {
            stack.push(crate::drop::Garbage::MNode(side));
        }
    }
}

impl Drop for MNode {
    fn drop(&mut self) {
        if self.left.is_some()
            || self.right.is_some()
            || self.value.meta().is_some()
            || self.key.meta().is_some()
        {
            let mut stack = Vec::new();
            self.take_children(&mut stack);
            crate::drop::dispose(stack);
        }
    }
}

impl Map {
    /// The tree, for the drop work-list.
    pub(crate) fn into_root(self) -> Option<Arc<MNode>> {
        self.root
    }

    /// Whether both are the same tree (the same root, or both empty): one value, whatever
    /// else holds it.
    pub(crate) fn same(&self, other: &Map) -> bool {
        match (&self.root, &other.root) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// The map of no entries.
    #[must_use]
    pub fn empty() -> Map {
        Map { root: None }
    }

    /// The number of entries.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.root.as_ref().map_or(0, |n| n.len)
    }

    /// Whether the map has no entry.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root.is_none()
    }

    pub(crate) fn meta(&self) -> Meta {
        match &self.root {
            Some(n) => Meta {
                weight: n.meta.weight.saturating_add(1),
                ..n.meta
            },
            None => Meta {
                summary: Labels::NONE,
                weight: 1,
                depth: 1,
            },
        }
    }

    /// The entry for `key`: the stored key (with its labels) and value.
    #[must_use]
    pub fn get_entry(&self, key: &Value) -> Option<(&Value, &Value)> {
        let mut n = self.root.as_deref();
        while let Some(node) = n {
            match key_cmp(key, &node.key) {
                Ordering::Less => n = node.left.as_deref(),
                Ordering::Greater => n = node.right.as_deref(),
                Ordering::Equal => return Some((&node.key, &node.value)),
            }
        }
        None
    }

    /// As [`Map::get_entry`], with the union of the own labels of every key the probe was
    /// compared with (the whole path, found or not): what a hit or a miss depended on.
    #[must_use]
    pub fn probe(&self, key: &Value) -> (Option<(&Value, &Value)>, Labels) {
        // A key's labels are all the labels inside it: a composite key (a tuple) is compared by
        // its parts.
        let mut seen = key.quick();
        let mut n = self.root.as_deref();
        while let Some(node) = n {
            seen |= node.key.quick();
            match key_cmp(key, &node.key) {
                Ordering::Less => n = node.left.as_deref(),
                Ordering::Greater => n = node.right.as_deref(),
                Ordering::Equal => return (Some((&node.key, &node.value)), seen),
            }
        }
        (None, seen)
    }

    /// A map of the next `n` entries of `entries`, which must be in strictly increasing key
    /// order, built in O(n) into a balanced tree.
    ///
    /// # Errors
    ///
    /// Over the heap, element or depth limits, or fewer than `n` entries.
    pub fn from_sorted(
        heap: &Heap,
        n: usize,
        entries: &mut dyn Iterator<Item = (Value, Value)>,
    ) -> Result<Map, Fault> {
        if n as u64 > MAX_ELEMS {
            return Err(Fault::TooLarge("a map of more than 1,000,000 entries"));
        }
        Ok(Map {
            root: build_sorted(heap, entries, n)?,
        })
    }

    /// The map with `key` set to `value`.
    ///
    /// # Errors
    ///
    /// Over the heap, element or depth limits.
    pub fn insert(&self, heap: &Heap, key: Value, value: Value) -> Result<Map, Fault> {
        if self.len() >= MAX_ELEMS && self.get_entry(&key).is_none() {
            return Err(Fault::TooLarge("a map of more than 1,000,000 entries"));
        }
        Ok(Map {
            root: Some(insert(heap, self.root.as_ref(), key, value)?),
        })
    }

    /// [`Map::insert`] on this map itself, for a map the caller owns: when every node on
    /// the key's path is held alone ([`held_alone`]) they are updated in place, a rotation
    /// included; otherwise the map is copied as `insert` copies it. The result, its tree's shape,
    /// its errors and every charge are `insert`'s, made in its order before anything changes (the
    /// new or replaced entry's node, then one per node above it, bottom-up, a rotation's in
    /// `bal`'s order, giving back the copies `bal` drops as it does); what the old map held alone
    /// (its reused nodes' charges, a replaced entry, a copied tree) goes to `old`. All or
    /// nothing: on an error the map is as it was and nothing is charged.
    ///
    /// # Errors
    ///
    /// As [`Map::insert`].
    #[allow(
        clippy::too_many_lines,
        reason = "the balanced-tree insert: one arm per node shape and rotation"
    )]
    pub(crate) fn insert_in_place(
        &mut self,
        heap: &Heap,
        key: &Value,
        value: &Value,
        old: &mut Retired,
    ) -> Result<(), Fault> {
        if self.len() >= MAX_ELEMS && self.get_entry(key).is_none() {
            return Err(Fault::TooLarge("a map of more than 1,000,000 entries"));
        }
        let Some(root) = &mut self.root else {
            self.root = Some(mk(heap, key.clone(), value.clone(), None, None)?);
            return Ok(());
        };
        let Some(plan) = plan(root, heap, key) else {
            let new = insert(heap, Some(root), key.clone(), value.clone())?;
            old.mnodes.push(std::mem::replace(root, new));
            return Ok(());
        };
        // The charges `insert` makes, in its order. First the bottom's: the replaced entry's
        // node, or the new one's (a level below the path), with `mk`'s depth check after it.
        let s = plan.len;
        let bottom = if plan.found { s - 1 } else { s };
        let mut meta = Meta {
            summary: Labels::NONE,
            weight: 0,
            depth: 1,
        };
        if plan.found {
            let mut n: &MNode = root;
            for d in &plan.dirs()[..s - 1] {
                let next = if *d == Ordering::Less {
                    &n.left
                } else {
                    &n.right
                };
                n = next.as_deref().ok_or_else(|| shape("the planned path"))?;
            }
            meta.add(&key.clone().with_labels(n.key.quick()));
            meta.add(value);
            for side in [&n.left, &n.right].into_iter().flatten() {
                meta = Meta::join(meta, side.meta);
            }
        } else {
            meta.add(key);
            meta.add(value);
        }
        crate::work::add(1);
        // The run of allocations in nodes: its highest point and where it ends. When the depth
        // check passes and the ledger has room for the highest point, they are made at once
        // (the same live total and peak in one ledger operation) and the same bytes retired
        // as one.
        let (mut now, mut most) = (1u64, 1u64);
        for level in (0..bottom).rev() {
            match plan.rot {
                Some((at, kind)) if at == level => {
                    now += kind.nodes() as u64;
                    most = most.max(now);
                    now -= kind.nodes() as u64 - 1;
                }
                _ => {
                    now += 1;
                    most = most.max(now);
                }
            }
        }
        if meta.check().is_ok()
            && let Ok(mut all) = heap.alloc(cost::MAP_NODE * most)
        {
            crate::work::add(most);
            all.shrink_to(cost::MAP_NODE * now);
            let leaf = (!plan.found).then(|| all.split(cost::MAP_NODE));
            old.charges.push(all);
            let mut cx = Commit {
                plan,
                at_once: true,
                leaf,
                charges: Vec::new(),
                extra: Vec::new().into_iter(),
                key,
                value,
                old,
            };
            commit_insert(root, 0, &mut cx);
            return Ok(());
        }
        let mut charges: Vec<Option<Charge>> = (0..=bottom).map(|_| None).collect();
        charges[bottom] = Some(heap.alloc(cost::MAP_NODE)?);
        meta.check()?;
        let mut extra = Vec::new();
        for level in (0..bottom).rev() {
            match plan.rot {
                Some((at, kind)) if at == level => {
                    for _ in 0..kind.nodes() {
                        crate::work::add(1);
                        extra.push(heap.alloc(cost::MAP_NODE)?);
                    }
                    // `bal` drops the copies of the child and grandchild it rotated.
                    charges[level + 1] = None;
                    if kind.nodes() == 3 {
                        charges[level + 2] = None;
                    }
                }
                _ => {
                    crate::work::add(1);
                    charges[level] = Some(heap.alloc(cost::MAP_NODE)?);
                }
            }
        }
        let mut cx = Commit {
            plan,
            at_once: false,
            leaf: None,
            charges,
            extra: extra.into_iter(),
            key,
            value,
            old,
        };
        commit_insert(root, 0, &mut cx);
        Ok(())
    }

    /// The map without `key` (the same map when absent).
    ///
    /// # Errors
    ///
    /// Over the heap limit.
    pub fn remove(&self, heap: &Heap, key: &Value) -> Result<Map, Fault> {
        Ok(match remove(heap, self.root.as_ref(), key)? {
            Some(root) => Map { root },
            None => self.clone(),
        })
    }

    /// Calls `f` on every entry in key order.
    pub(crate) fn for_each(&self, f: &mut dyn FnMut(&Value, &Value)) {
        let mut stack: Vec<&MNode> = Vec::new();
        let mut n = self.root.as_deref();
        loop {
            while let Some(node) = n {
                stack.push(node);
                n = node.left.as_deref();
            }
            let Some(node) = stack.pop() else {
                return;
            };
            f(&node.key, &node.value);
            n = node.right.as_deref();
        }
    }

    /// Whether the tree is balanced, ordered and records its subtrees correctly (for tests).
    #[doc(hidden)]
    #[must_use]
    pub fn well_formed(&self) -> bool {
        fn check(n: &MNode) -> bool {
            let (hl, hr) = (height(n.left.as_ref()), height(n.right.as_ref()));
            let ordered = n
                .left
                .as_ref()
                .is_none_or(|l| key_cmp(&l.key, &n.key) == Ordering::Less)
                && n.right
                    .as_ref()
                    .is_none_or(|r| key_cmp(&r.key, &n.key) == Ordering::Greater);
            let mut inner = n.key.quick() | n.value.quick();
            for side in [&n.left, &n.right].into_iter().flatten() {
                inner |= side.meta.summary;
            }
            hl.abs_diff(hr) <= 1
                && n.height == hl.max(hr) + 1
                && ordered
                && n.meta.summary.contains(inner)
                && n.left.as_deref().is_none_or(check)
                && n.right.as_deref().is_none_or(check)
        }
        self.root.as_deref().is_none_or(check)
    }

    /// An owned cursor over the entries in key order.
    pub(crate) fn cursor(&self) -> MapCursor {
        let mut c = MapCursor { stack: Vec::new() };
        c.descend(self.root.clone());
        c
    }
}

/// An owned in-order cursor over a map.
#[derive(Debug)]
pub(crate) struct MapCursor {
    stack: Vec<Arc<MNode>>,
}

impl MapCursor {
    fn descend(&mut self, mut n: Option<Arc<MNode>>) {
        while let Some(node) = n.take() {
            n.clone_from(&node.left);
            self.stack.push(node);
        }
    }

    pub(crate) fn next(&mut self) -> Option<(Value, Value)> {
        let node = self.stack.pop()?;
        self.descend(node.right.clone());
        Some((node.key.clone(), node.value.clone()))
    }
}

#[cfg(test)]
mod tests {
    use super::Map;
    use crate::heap::Heap;
    use crate::labels::Labels;
    use crate::plist::Retired;
    use crate::value::Value;

    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    fn ledger(h: &Heap) -> (u64, u64) {
        h.ledger().map_or((0, 0), |l| (l.live(), l.peak()))
    }

    /// The entries with their own labels, and the map's meta and shape.
    fn seen(m: &Map) -> (Vec<String>, crate::value::Meta, u8, u64) {
        let mut out = Vec::new();
        m.for_each(&mut |k, v| {
            out.push(format!(
                "{:?}/{:x} {:?}/{:x}",
                k.repr,
                k.labels().bits(),
                v.repr,
                v.labels().bits()
            ));
        });
        let height = m.root.as_ref().map_or(0, |n| n.height);
        (out, m.meta(), height, m.len())
    }

    /// `insert_in_place` gives `insert`'s map, shape, meta and errors, rotations included, with
    /// the ledger's live total and peak equal at every point, whatever else holds parts of the
    /// map; nothing held elsewhere changes.
    #[test]
    fn insert_in_place_is_insert() {
        for seed in 1..=24u64 {
            let mut rng = Rng(seed.wrapping_mul(0x2545_f491_4f6c_dd1d));
            let limit = if seed % 3 == 0 {
                6_000 + seed * 977
            } else {
                1 << 40
            };
            let keys = [8, 64, 1000][usize::try_from(seed % 3).unwrap_or(0)];
            let (hc, hi) = (Heap::with_limit(limit), Heap::with_limit(limit));
            let (mut copy, mut inplace) = (Map::empty(), Map::empty());
            let mut held: Vec<(Map, Map, Vec<String>)> = Vec::new();
            let mut reused = 0usize;
            for i in 0..500i64 {
                match rng.below(29) {
                    0..=1 => held.push((copy.clone(), inplace.clone(), seen(&copy).0)),
                    2 if !held.is_empty() => {
                        let k = usize::try_from(rng.below(held.len() as u64)).unwrap_or(0);
                        held.swap_remove(k);
                    }
                    3 => {
                        // A map sharing subtrees (one entry removed) is updated instead.
                        let k = Value::int(i64::try_from(rng.below(keys)).unwrap_or(0));
                        copy = copy.remove(&hc, &k).unwrap_or(copy);
                        inplace = inplace.remove(&hi, &k).unwrap_or(inplace);
                    }
                    _ => {}
                }
                let mut k = Value::int(i64::try_from(rng.below(keys)).unwrap_or(0));
                if rng.below(7) == 0 {
                    k = k.with_labels(Labels::source(2));
                }
                let v = match rng.below(5) {
                    0 => Value::int(-1).with_labels(Labels::source(3)),
                    1 => Value::text("v"),
                    _ => Value::int(i),
                };
                let mut retired = Retired::default();
                let got = (
                    copy.insert(&hc, k.clone(), v.clone()),
                    inplace.insert_in_place(&hi, &k, &v, &mut retired),
                );
                assert_eq!(
                    ledger(&hc),
                    ledger(&hi),
                    "seed {seed} step {i}: after the set"
                );
                match got {
                    (Ok(new), Ok(())) => {
                        reused +=
                            usize::from(retired.mnodes.is_empty() && !retired.charges.is_empty());
                        copy = new;
                        retired.clear();
                    }
                    (Err(a), Err(b)) => {
                        assert_eq!(format!("{a:?}"), format!("{b:?}"));
                        assert!(retired.is_empty(), "a failed set retired something");
                    }
                    (a, b) => panic!("seed {seed} step {i}: {:?} against {:?}", a.err(), b.err()),
                }
                assert_eq!(
                    ledger(&hc),
                    ledger(&hi),
                    "seed {seed} step {i}: after the drop"
                );
                assert_eq!(seen(&copy), seen(&inplace), "seed {seed} step {i}");
                assert!(inplace.well_formed());
                for (c, x, was) in &held {
                    assert_eq!(&seen(c).0, was);
                    assert_eq!(&seen(x).0, was, "seed {seed} step {i}: a held map changed");
                }
            }
            if limit > 1 << 30 {
                assert!(reused > 60, "seed {seed}: few sets in place ({reused})");
            }
        }
    }

    /// Ascending and descending keys rotate at almost every insertion: each rotation is made in
    /// place, with the copy's ledger.
    #[test]
    fn rotations_in_place_match_the_copy() {
        for keys in [
            (0..300).collect::<Vec<i64>>(),
            (0..300).rev().collect(),
            (0..300).map(|i| (i * 37) % 301).collect(),
        ] {
            let (hc, hi) = (Heap::with_limit(1 << 30), Heap::with_limit(1 << 30));
            let (mut copy, mut inplace) = (Map::empty(), Map::empty());
            let mut copied_trees = 0;
            for k in keys {
                let (k, v) = (Value::int(k), Value::int(k * 2));
                let mut r = Retired::default();
                copy = copy.insert(&hc, k.clone(), v.clone()).unwrap();
                inplace.insert_in_place(&hi, &k, &v, &mut r).unwrap();
                copied_trees += r.mnodes.len();
                r.clear();
                assert_eq!(ledger(&hc), ledger(&hi));
                assert_eq!(seen(&copy), seen(&inplace));
            }
            assert_eq!(copied_trees, 0, "an unshared map was copied");
        }
    }
}
