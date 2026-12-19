//! Persistent lists (chapter 06, `data`, "Representations"): O(log n) push, get, set, slice
//! and concatenation.
//!
//! A list is a height-balanced binary tree (an AVL rope) whose leaves hold up to [`CHUNK`]
//! elements. Every node records its length, height and the [`Meta`] of its subtree (label
//! summary, weight, depth), so the summary of any list, and of every slice or concatenation,
//! is maintained in O(log n) as it is built. Updates copy the path to the changed leaf and
//! share everything else. A relaxed radix-balanced tree, which the chapter names, has the same
//! bounds; this one is simpler and its work per operation is within a constant factor of the
//! `log` cost class.

use std::sync::Arc;

use crate::heap::{Charge, Heap, cost};
use crate::value::{Fault, MAX_ELEMS, Meta, Value};

/// The most elements in one leaf.
pub(crate) const CHUNK: usize = 32;

#[derive(Debug)]
pub(crate) struct Node {
    kind: Kind,
    len: u64,
    height: u8,
    meta: Meta,
    charge: Charge,
}

#[derive(Debug)]
enum Kind {
    /// A `Vec` so that a leaf this list holds alone can grow in place; built at its
    /// exact size otherwise.
    Leaf(Vec<Value>),
    Branch(Arc<Node>, Arc<Node>),
}

/// A persistent list.
#[derive(Clone, Debug, Default)]
pub struct List {
    root: Option<Arc<Node>>,
}

/// A node's meta covers its elements only (weight: the sum of theirs), so a list's meta is
/// the same whatever the shape of its tree; [`List::meta`] adds the list itself.
fn leaf(heap: &Heap, items: Vec<Value>) -> Result<Arc<Node>, Fault> {
    let mut meta = Meta::of(&items);
    meta.weight -= 1;
    crate::work::add(1 + items.len() as u64);
    let charge = heap.alloc(cost::LIST_NODE + cost::SLOT * items.len() as u64)?;
    Ok(Arc::new(Node {
        len: items.len() as u64,
        height: 1,
        meta: meta.check()?,
        kind: Kind::Leaf(items),
        charge,
    }))
}

fn branch(heap: &Heap, l: Arc<Node>, r: Arc<Node>) -> Result<Arc<Node>, Fault> {
    crate::work::add(1);
    let charge = heap.alloc(cost::LIST_NODE)?;
    Ok(Arc::new(Node {
        len: l.len + r.len,
        height: l.height.max(r.height).saturating_add(1),
        meta: Meta::join(l.meta, r.meta),
        kind: Kind::Branch(l, r),
        charge,
    }))
}

fn children(n: &Node) -> Option<(&Arc<Node>, &Arc<Node>)> {
    match &n.kind {
        Kind::Branch(l, r) => Some((l, r)),
        Kind::Leaf(_) => None,
    }
}

/// The children of `n`, which the balance rules say is a branch (`why` says which rule). A
/// leaf here means the tree broke its own shape: refused as a fault, never a panic.
fn branch_of<'a>(n: &'a Node, why: &str) -> Result<(&'a Arc<Node>, &'a Arc<Node>), Fault> {
    children(n).ok_or_else(|| shape(why))
}

/// The fault for a tree without the shape the balance rules guarantee.
fn shape(why: &str) -> Fault {
    Fault::Invalid(format!("list tree shape: {why}"))
}

/// `l` and `r` under one node, rotated so the heights stay within one of each other (given
/// that they differ by at most two).
fn balance(heap: &Heap, l: Arc<Node>, r: Arc<Node>) -> Result<Arc<Node>, Fault> {
    if l.height > r.height.saturating_add(1) {
        let (ll, lr) = branch_of(&l, "a node of height > 2 is a branch")?;
        if ll.height >= lr.height {
            let right = branch(heap, Arc::clone(lr), r)?;
            return branch(heap, Arc::clone(ll), right);
        }
        let (lrl, lrr) = branch_of(lr, "taller than its sibling, so a branch")?;
        let left = branch(heap, Arc::clone(ll), Arc::clone(lrl))?;
        let right = branch(heap, Arc::clone(lrr), r)?;
        return branch(heap, left, right);
    }
    if r.height > l.height.saturating_add(1) {
        let (rl, rr) = branch_of(&r, "a node of height > 2 is a branch")?;
        if rr.height >= rl.height {
            let left = branch(heap, l, Arc::clone(rl))?;
            return branch(heap, left, Arc::clone(rr));
        }
        let (rll, rlr) = branch_of(rl, "taller than its sibling, so a branch")?;
        let left = branch(heap, l, Arc::clone(rll))?;
        let right = branch(heap, Arc::clone(rlr), Arc::clone(rr))?;
        return branch(heap, left, right);
    }
    branch(heap, l, r)
}

/// The concatenation of two trees, balanced, in O(|height difference|).
fn join(heap: &Heap, a: Arc<Node>, b: Arc<Node>) -> Result<Arc<Node>, Fault> {
    if a.height > b.height.saturating_add(1) {
        let (al, ar) = branch_of(&a, "taller, so a branch")?;
        let right = join(heap, Arc::clone(ar), b)?;
        return balance(heap, Arc::clone(al), right);
    }
    if b.height > a.height.saturating_add(1) {
        let (bl, br) = branch_of(&b, "taller, so a branch")?;
        let left = join(heap, a, Arc::clone(bl))?;
        return balance(heap, left, Arc::clone(br));
    }
    if let (Kind::Leaf(x), Kind::Leaf(y)) = (&a.kind, &b.kind)
        && x.len() + y.len() <= CHUNK
    {
        let mut items = Vec::with_capacity(x.len() + y.len());
        items.extend(x.iter().cloned());
        items.extend(y.iter().cloned());
        return leaf(heap, items);
    }
    branch(heap, a, b)
}

fn join_opt(
    heap: &Heap,
    a: Option<Arc<Node>>,
    b: Option<Arc<Node>>,
) -> Result<Option<Arc<Node>>, Fault> {
    Ok(match (a, b) {
        (None, x) | (x, None) => x,
        (Some(a), Some(b)) => Some(join(heap, a, b)?),
    })
}

type Split = (Option<Arc<Node>>, Option<Arc<Node>>);

/// The first `i` elements and the rest.
fn split(heap: &Heap, n: &Arc<Node>, i: u64) -> Result<Split, Fault> {
    if i == 0 {
        return Ok((None, Some(Arc::clone(n))));
    }
    if i >= n.len {
        return Ok((Some(Arc::clone(n)), None));
    }
    match &n.kind {
        Kind::Leaf(items) => {
            let i = usize::try_from(i).unwrap_or(items.len());
            Ok((
                Some(leaf(heap, items[..i].to_vec())?),
                Some(leaf(heap, items[i..].to_vec())?),
            ))
        }
        Kind::Branch(l, r) => {
            if i <= l.len {
                let (ll, lr) = split(heap, l, i)?;
                Ok((ll, join_opt(heap, lr, Some(Arc::clone(r)))?))
            } else {
                let (rl, rr) = split(heap, r, i - l.len)?;
                Ok((join_opt(heap, Some(Arc::clone(l)), rl)?, rr))
            }
        }
    }
}

/// `n` with `v` appended to its rightmost leaf, when that leaf has room.
fn into_last(heap: &Heap, n: &Arc<Node>, v: &Value) -> Result<Option<Arc<Node>>, Fault> {
    match &n.kind {
        Kind::Leaf(items) if items.len() < CHUNK => {
            let mut new = Vec::with_capacity(items.len() + 1);
            new.extend(items.iter().cloned());
            new.push(v.clone());
            Ok(Some(leaf(heap, new)?))
        }
        Kind::Leaf(_) => Ok(None),
        Kind::Branch(l, r) => match into_last(heap, r, v)? {
            Some(r) => Ok(Some(branch(heap, Arc::clone(l), r)?)),
            None => Ok(None),
        },
    }
}

/// What an in-place update displaced: the charges of the nodes it reused, and the
/// nodes and values the old list or map held alone that the update no longer holds. The
/// machine drops it where the general walk drops the old value (the assignment that replaces
/// it), so the ledger's live total and its peak are the copy's at every point.
#[derive(Debug, Default)]
pub(crate) struct Retired {
    pub(crate) charges: Vec<Charge>,
    pub(crate) values: Vec<Value>,
    pub(crate) nodes: Vec<Arc<Node>>,
    pub(crate) mnodes: Vec<Arc<crate::pmap::MNode>>,
}

impl Retired {
    pub(crate) fn is_empty(&self) -> bool {
        self.charges.is_empty()
            && self.values.is_empty()
            && self.nodes.is_empty()
            && self.mnodes.is_empty()
    }

    /// Gives everything back (keeping the buffers).
    pub(crate) fn clear(&mut self) {
        self.charges.clear();
        self.values.clear();
        self.nodes.clear();
        self.mnodes.clear();
    }
}

/// Whether an update may reuse node `n` in place: nothing else holds it (no other
/// list, cursor, closure, branch, cache or host value), and its charge is to this run's ledger
/// (never a host-built value's or another run's).
fn held_alone(n: &Arc<Node>, heap: &Heap) -> bool {
    Arc::strong_count(n) == 1 && Arc::weak_count(n) == 0 && n.charge.is_of(heap)
}

/// The bottom of an in-place update of a list's right spine.
enum Bottom<'a> {
    /// The last leaf, grown in place by these elements to this meta and charge (`push`'s new
    /// leaf, or `join`'s merged one).
    Grow(Meta, Charge, &'a [Value]),
    /// A copy of the first subtree on the path that something else holds (`push`'s).
    Copy(Arc<Node>),
    /// A new branch over the subtree and this tree, with this charge (`join`'s `branch`).
    Wrap(Charge, Arc<Node>),
}

/// Commits an in-place update at `n`, the link to a node the list holds alone `levels` above
/// the bottom (at the bottom, the link to the node the bottom changes): nothing here can fail.
/// Each node above the bottom takes one of `charges` (made before, in the copy's order) and
/// gives its old one to `old`; when `charges` is empty (they were made as one, and the same bytes
/// retired as one), each keeps its own.
///
/// # Panics
///
/// Never on a plan `push_in_place` made: it counts `levels` down a spine of branches that this
/// call alone holds (`Arc::get_mut`) ending at the leaf a `Grow` extends. This is the one
/// place those invariants are asserted, because a failure after the charges are made could not
/// be undone.
fn commit_spine(
    n: &mut Arc<Node>,
    levels: usize,
    bottom: Bottom<'_>,
    charges: &mut Vec<Charge>,
    old: &mut Retired,
) {
    if levels == 0 {
        match bottom {
            Bottom::Copy(sub) => old.nodes.push(std::mem::replace(n, sub)),
            Bottom::Wrap(charge, b) => {
                crate::work::add(1);
                let s = std::mem::replace(n, Arc::clone(&b));
                *n = Arc::new(Node {
                    len: s.len + b.len,
                    height: s.height.max(b.height).saturating_add(1),
                    meta: Meta::join(s.meta, b.meta),
                    kind: Kind::Branch(s, b),
                    charge,
                });
            }
            Bottom::Grow(meta, charge, more) => {
                let node = Arc::get_mut(n).expect("planned as held alone");
                let Kind::Leaf(items) = &mut node.kind else {
                    unreachable!("the bottom of a grown path is its last leaf");
                };
                items.extend(more.iter().cloned());
                node.len = items.len() as u64;
                node.meta = meta;
                old.charges
                    .push(std::mem::replace(&mut node.charge, charge));
            }
        }
        return;
    }
    let node = Arc::get_mut(n).expect("planned as held alone");
    let Kind::Branch(l, r) = &mut node.kind else {
        unreachable!("a node above the bottom is a branch");
    };
    commit_spine(r, levels - 1, bottom, charges, old);
    crate::work::add(1);
    node.len = l.len + r.len;
    node.height = l.height.max(r.height).saturating_add(1);
    node.meta = Meta::join(l.meta, r.meta);
    if let Some(charge) = charges.pop() {
        old.charges
            .push(std::mem::replace(&mut node.charge, charge));
    }
}

/// The charges of a bottom node of `bytes` and of `above` branch nodes over it, as the copy
/// makes them in turn (the bottom's first, refused as too deep after it when `too_deep`, as
/// `leaf` checks): at once when that is sure to end as the run would (not too deep, and the
/// ledger has room for all: one ledger operation, the same live total and peak), the bytes of
/// the nodes above retired as one charge; else one by one, so a refusal comes at the same
/// allocation with the same peak.
fn charge_path(
    heap: &Heap,
    bytes: u64,
    too_deep: bool,
    above: usize,
    old: &mut Retired,
) -> Result<(Charge, Vec<Charge>), Fault> {
    let total = bytes.saturating_add(cost::LIST_NODE.saturating_mul(above as u64));
    if !too_deep && let Ok(mut all) = heap.alloc(total) {
        let bottom = all.split(bytes);
        old.charges.push(all);
        return Ok((bottom, Vec::new()));
    }
    let bottom = heap.alloc(bytes)?;
    if too_deep {
        return Err(Fault::Depth);
    }
    let mut each = Vec::with_capacity(above);
    for _ in 0..above {
        each.push(heap.alloc(cost::LIST_NODE)?);
    }
    Ok((bottom, each))
}

/// The meta `leaf` computes for a leaf of `items` and `v` (`Meta::of` less the leaf itself),
/// from the leaf's own: the union and the deepest are its, with `v`'s; the weight is its plus
/// `v`'s when no sum saturates, else counted again.
fn grown_meta(own: Meta, items: &[Value], v: &Value) -> Meta {
    let weight = own
        .weight
        .checked_add(v.weight())
        .filter(|w| own.weight < u64::MAX - 1 && *w < u64::MAX);
    if let Some(weight) = weight {
        Meta {
            summary: own.summary | v.quick(),
            weight,
            depth: own.depth.max(v.depth().saturating_add(1)),
        }
    } else {
        let mut meta = Meta::of(items.iter().chain(std::iter::once(v)));
        meta.weight -= 1;
        meta
    }
}

/// The charges of `n` nodes of `bytes` each, made as `n` allocations in turn would make them:
/// at once when the ledger has room for all (one ledger operation: the same live total and
/// peak), returned as one charge; else one by one, as the copy makes them, so a refusal comes
/// at the same allocation with the same peak.
fn charge_run(heap: &Heap, n: usize, bytes: u64) -> Result<Result<Charge, Vec<Charge>>, Fault> {
    if let Ok(all) = heap.alloc(bytes.saturating_mul(n as u64)) {
        return Ok(Ok(all));
    }
    let mut each = Vec::with_capacity(n);
    for _ in 0..n {
        each.push(heap.alloc(bytes)?);
    }
    Ok(Err(each))
}

/// How `join(a, b)` goes when it can be made in place on `a`'s right spine: the nodes it
/// descends (each held alone, each rebuilt by `balance` without a rotation) and whether it
/// merges the leaf it stops at with `b` (that leaf held alone) or puts both under a new branch.
/// `None` when it cannot (the caller copies).
fn join_plan(a: &Arc<Node>, b: &Arc<Node>, heap: &Heap) -> Option<(usize, bool)> {
    /// The deepest descent followed in place (a list of a million elements is far shallower).
    const DEPTH: usize = 64;
    if b.height > a.height.saturating_add(1) {
        return None;
    }
    let mut lefts = [0u8; DEPTH];
    let (mut n, mut levels) = (a, 0usize);
    while n.height > b.height.saturating_add(1) {
        let Kind::Branch(l, r) = &n.kind else {
            return None;
        };
        if levels == DEPTH || !held_alone(n, heap) {
            return None;
        }
        lefts[levels] = l.height;
        levels += 1;
        n = r;
    }
    // A spine can be shorter than its sibling allows (a join's trees are balanced only up to
    // what `balance` restores): where `b` is the taller, `join` descends into `b` instead.
    if b.height > n.height.saturating_add(1) {
        return None;
    }
    let merge =
        matches!((&n.kind, &b.kind), (Kind::Leaf(x), Kind::Leaf(y)) if x.len() + y.len() <= CHUNK);
    if merge && !held_alone(n, heap) {
        return None;
    }
    // The new subtree's height, then each rebuilt node's: `balance` rotates when the sides
    // differ by more than one.
    let mut h = if merge {
        1
    } else {
        n.height.max(b.height).saturating_add(1)
    };
    for &l in lefts[..levels].iter().rev() {
        if h > l.saturating_add(1) || l > h.saturating_add(1) {
            return None;
        }
        h = l.max(h).saturating_add(1);
    }
    Some((levels, merge))
}

/// A balanced tree over the leaves, built bottom-up.
fn build(heap: &Heap, mut level: Vec<Arc<Node>>) -> Result<Option<Arc<Node>>, Fault> {
    while level.len() > 1 {
        let mut next = Vec::with_capacity(level.len().div_ceil(2));
        let mut it = level.into_iter();
        while let Some(a) = it.next() {
            match it.next() {
                Some(b) => next.push(branch(heap, a, b)?),
                None => next.push(a),
            }
        }
        level = next;
    }
    Ok(level.pop())
}

impl Node {
    /// Moves the node's children onto the drop work-list.
    pub(crate) fn take_children(&mut self, stack: &mut Vec<crate::drop::Garbage>) {
        match std::mem::replace(&mut self.kind, Kind::Leaf(Vec::new())) {
            Kind::Leaf(items) => {
                stack.extend(items.into_iter().map(crate::drop::Garbage::Value));
            }
            Kind::Branch(l, r) => {
                stack.push(crate::drop::Garbage::Node(l));
                stack.push(crate::drop::Garbage::Node(r));
            }
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        let nested = match &self.kind {
            Kind::Leaf(items) => items.iter().any(|v| v.meta().is_some()),
            Kind::Branch(..) => true,
        };
        if nested {
            let mut stack = Vec::new();
            self.take_children(&mut stack);
            crate::drop::dispose(stack);
        }
    }
}

impl List {
    /// The tree, for the drop work-list.
    pub(crate) fn into_root(self) -> Option<Arc<Node>> {
        self.root
    }

    /// Whether both are the same tree (the same root, or both empty): one value, whatever
    /// else holds it.
    pub(crate) fn same(&self, other: &List) -> bool {
        match (&self.root, &other.root) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }

    /// The list of no elements.
    #[must_use]
    pub fn empty() -> List {
        List { root: None }
    }

    /// A list of `items`, in O(n).
    ///
    /// # Errors
    ///
    /// Over the heap, element or depth limits.
    pub fn from_vec(heap: &Heap, items: Vec<Value>) -> Result<List, Fault> {
        if items.len() as u64 > MAX_ELEMS {
            return Err(Fault::TooLarge("a list of more than 1,000,000 elements"));
        }
        let mut leaves = Vec::with_capacity(items.len().div_ceil(CHUNK));
        let mut it = items.into_iter().peekable();
        while it.peek().is_some() {
            let chunk: Vec<Value> = it.by_ref().take(CHUNK).collect();
            leaves.push(leaf(heap, chunk)?);
        }
        Ok(List {
            root: build(heap, leaves)?,
        })
    }

    /// The number of elements.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.root.as_ref().map_or(0, |n| n.len)
    }

    /// Whether the list has no element.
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
                summary: crate::labels::Labels::NONE,
                weight: 1,
                depth: 1,
            },
        }
    }

    /// The height of the tree (for the balance tests).
    #[doc(hidden)]
    #[must_use]
    pub fn height(&self) -> u8 {
        self.root.as_ref().map_or(0, |n| n.height)
    }

    /// Whether every node is balanced and records its subtree correctly (for tests).
    #[doc(hidden)]
    #[must_use]
    pub fn well_formed(&self) -> bool {
        fn check(n: &Node) -> bool {
            match &n.kind {
                Kind::Leaf(items) => {
                    !items.is_empty()
                        && items.len() <= CHUNK
                        && n.len == items.len() as u64
                        && n.height == 1
                }
                Kind::Branch(l, r) => {
                    l.height.abs_diff(r.height) <= 1
                        && n.height == l.height.max(r.height) + 1
                        && n.len == l.len + r.len
                        && n.meta.summary.contains(l.meta.summary | r.meta.summary)
                        && check(l)
                        && check(r)
                }
            }
        }
        self.root.as_deref().is_none_or(check)
    }

    /// Element `i`.
    #[must_use]
    pub fn get(&self, mut i: u64) -> Option<&Value> {
        let mut n = self.root.as_deref()?;
        if i >= n.len {
            return None;
        }
        loop {
            crate::work::add(1);
            match &n.kind {
                Kind::Leaf(items) => return items.get(usize::try_from(i).ok()?),
                Kind::Branch(l, r) => {
                    if i < l.len {
                        n = l;
                    } else {
                        i -= l.len;
                        n = r;
                    }
                }
            }
        }
    }

    /// The list with `v` appended.
    ///
    /// # Errors
    ///
    /// Over the heap, element or depth limits.
    pub fn push(&self, heap: &Heap, v: Value) -> Result<List, Fault> {
        if self.len() >= MAX_ELEMS {
            return Err(Fault::TooLarge("a list of more than 1,000,000 elements"));
        }
        let Some(root) = &self.root else {
            return Ok(List {
                root: Some(leaf(heap, vec![v])?),
            });
        };
        // Append to the rightmost leaf while it has room; otherwise join a new leaf.
        if let Some(root) = into_last(heap, root, &v)? {
            return Ok(List { root: Some(root) });
        }
        let single = leaf(heap, vec![v])?;
        Ok(List {
            root: Some(join(heap, Arc::clone(root), single)?),
        })
    }

    /// [`List::push`] on this list itself, for a list the caller owns: the nodes on the
    /// path to the last leaf that only it holds ([`held_alone`]) are updated in place, the rest
    /// copied as `push` copies it. The result, its tree's shape, its errors and every charge are
    /// `push`'s: the charges are made in its order (the new leaf's, then one per node above it,
    /// bottom-up) before anything changes, and what the old list held alone (its reused nodes'
    /// charges, a replaced subtree) goes to `old` instead of being given back. All or nothing:
    /// on an error the list is as it was and nothing is charged.
    ///
    /// # Errors
    ///
    /// As [`List::push`].
    pub(crate) fn push_in_place(
        &mut self,
        heap: &Heap,
        v: &Value,
        old: &mut Retired,
    ) -> Result<(), Fault> {
        if self.len() >= MAX_ELEMS {
            return Err(Fault::TooLarge("a list of more than 1,000,000 elements"));
        }
        let Some(root) = &mut self.root else {
            self.root = Some(leaf(heap, vec![v.clone()])?);
            return Ok(());
        };
        // The right spine: its length, how many nodes from the top only this list holds, and
        // whether its last leaf has room.
        let (mut spine, mut alone, mut prefix) = (0usize, 0usize, true);
        let mut n: &Arc<Node> = root;
        let room = loop {
            spine += 1;
            prefix = prefix && held_alone(n, heap);
            alone += usize::from(prefix);
            match &n.kind {
                Kind::Leaf(items) => break items.len() < CHUNK,
                Kind::Branch(_, r) => n = r,
            }
        };
        if !room || alone == 0 {
            // `push` itself; the old tree is kept until the old value would have been dropped.
            let new = if let Some(new) = into_last(heap, root, v)? {
                new
            } else {
                let single = leaf(heap, vec![v.clone()])?;
                join(heap, Arc::clone(root), single)?
            };
            old.nodes.push(std::mem::replace(root, new));
            return Ok(());
        }
        if alone < spine {
            let mut shared: &Arc<Node> = root;
            for _ in 0..alone {
                if let Kind::Branch(_, r) = &shared.kind {
                    shared = r;
                }
            }
            let copy =
                into_last(heap, shared, v)?.ok_or_else(|| shape("the last leaf has room"))?;
            let mut charges = match charge_run(heap, alone, cost::LIST_NODE)? {
                Ok(all) => {
                    old.charges.push(all);
                    Vec::new()
                }
                Err(each) => each,
            };
            commit_spine(root, alone, Bottom::Copy(copy), &mut charges, old);
            return Ok(());
        }
        let Kind::Leaf(items) = &n.kind else {
            return Err(shape("the spine ends at a leaf"));
        };
        // What `leaf` computes and charges for the grown leaf, then `branch` for each node
        // above it.
        let meta = grown_meta(n.meta, items, v);
        crate::work::add(2 + items.len() as u64);
        let bytes = cost::LIST_NODE + cost::SLOT * (items.len() as u64 + 1);
        let (charge, mut charges) =
            charge_path(heap, bytes, meta.check().is_err(), spine - 1, old)?;
        let more = std::slice::from_ref(v);
        commit_spine(
            root,
            spine - 1,
            Bottom::Grow(meta, charge, more),
            &mut charges,
            old,
        );
        Ok(())
    }

    /// [`List::concat`] onto this list itself, for a list the caller owns: `join`'s
    /// descent along the right spine and its rebuilding of each node there are made in place
    /// when every node it rebuilds is held alone ([`held_alone`]) and none needs a rotation;
    /// otherwise the list is copied as `concat` copies it. The result, its tree's shape, its
    /// errors and every charge are `concat`'s, made in its order before anything changes; what
    /// the old list held alone goes to `old`. All or nothing.
    ///
    /// # Errors
    ///
    /// As [`List::concat`].
    pub(crate) fn concat_in_place(
        &mut self,
        heap: &Heap,
        other: &List,
        old: &mut Retired,
    ) -> Result<(), Fault> {
        if self.len().saturating_add(other.len()) > MAX_ELEMS {
            return Err(Fault::TooLarge("a list of more than 1,000,000 elements"));
        }
        let Some(b) = &other.root else {
            return Ok(());
        };
        let Some(root) = &mut self.root else {
            self.root = Some(Arc::clone(b));
            return Ok(());
        };
        let Some((levels, merge)) = join_plan(root, b, heap) else {
            let new = join(heap, Arc::clone(root), Arc::clone(b))?;
            old.nodes.push(std::mem::replace(root, new));
            return Ok(());
        };
        let mut s: &Arc<Node> = root;
        for _ in 0..levels {
            if let Kind::Branch(_, r) = &s.kind {
                s = r;
            }
        }
        if let (true, Kind::Leaf(x), Kind::Leaf(y)) = (merge, &s.kind, &b.kind) {
            // `join`'s merged leaf: `leaf` over both leaves' elements.
            let mut meta = Meta::of(x.iter().chain(y.iter()));
            meta.weight -= 1;
            crate::work::add(1 + (x.len() + y.len()) as u64);
            let bytes = cost::LIST_NODE + cost::SLOT * (x.len() + y.len()) as u64;
            let (charge, mut charges) =
                charge_path(heap, bytes, meta.check().is_err(), levels, old)?;
            commit_spine(
                root,
                levels,
                Bottom::Grow(meta, charge, y),
                &mut charges,
                old,
            );
        } else {
            let (charge, mut charges) = charge_path(heap, cost::LIST_NODE, false, levels, old)?;
            let bottom = Bottom::Wrap(charge, Arc::clone(b));
            commit_spine(root, levels, bottom, &mut charges, old);
        }
        Ok(())
    }

    /// The concatenation of two lists.
    ///
    /// # Errors
    ///
    /// Over the heap or element limits.
    pub fn concat(&self, heap: &Heap, other: &List) -> Result<List, Fault> {
        if self.len().saturating_add(other.len()) > MAX_ELEMS {
            return Err(Fault::TooLarge("a list of more than 1,000,000 elements"));
        }
        Ok(List {
            root: join_opt(heap, self.root.clone(), other.root.clone())?,
        })
    }

    /// Elements `start..end` (clamped to the list).
    ///
    /// # Errors
    ///
    /// Over the heap limit.
    pub fn slice(&self, heap: &Heap, start: u64, end: u64) -> Result<List, Fault> {
        let end = end.min(self.len());
        let start = start.min(end);
        let Some(root) = &self.root else {
            return Ok(List::empty());
        };
        let (head, _) = split(heap, root, end)?;
        let Some(head) = head else {
            return Ok(List::empty());
        };
        let (_, tail) = split(heap, &head, start)?;
        Ok(List { root: tail })
    }

    /// The list with element `i` replaced.
    ///
    /// # Errors
    ///
    /// `i` out of range, or over the heap or depth limits.
    pub fn set(&self, heap: &Heap, i: u64, v: Value) -> Result<List, Fault> {
        fn go(heap: &Heap, n: &Arc<Node>, i: u64, v: Value) -> Result<Arc<Node>, Fault> {
            match &n.kind {
                Kind::Leaf(items) => {
                    let mut new = items.clone();
                    let slot = usize::try_from(i)
                        .ok()
                        .and_then(|i| new.get_mut(i))
                        .ok_or_else(|| Fault::Invalid("index out of range".to_owned()))?;
                    *slot = v;
                    leaf(heap, new)
                }
                Kind::Branch(l, r) => {
                    if i < l.len {
                        branch(heap, go(heap, l, i, v)?, Arc::clone(r))
                    } else {
                        branch(heap, Arc::clone(l), go(heap, r, i - l.len, v)?)
                    }
                }
            }
        }
        match &self.root {
            Some(root) if i < root.len => Ok(List {
                root: Some(go(heap, root, i, v)?),
            }),
            _ => Err(Fault::Invalid("index out of range".to_owned())),
        }
    }

    /// Calls `f` on every element in order.
    pub(crate) fn for_each(&self, f: &mut dyn FnMut(&Value)) {
        let mut stack: Vec<&Node> = Vec::new();
        if let Some(r) = &self.root {
            stack.push(r);
        }
        while let Some(n) = stack.pop() {
            crate::work::add(1);
            match &n.kind {
                Kind::Leaf(items) => {
                    crate::work::add(items.len() as u64);
                    items.iter().for_each(&mut *f);
                }
                Kind::Branch(l, r) => {
                    stack.push(r);
                    stack.push(l);
                }
            }
        }
    }

    /// The elements, in order.
    #[must_use]
    pub fn to_vec(&self) -> Vec<Value> {
        let mut out = Vec::with_capacity(usize::try_from(self.len()).unwrap_or(0));
        self.for_each(&mut |v| out.push(v.clone()));
        out
    }

    /// The leaves in order, each as a slice of its elements: a borrowing walk of the whole list
    /// with no `Arc` clone per node and no call per element. Pure built-ins that read a whole
    /// list use it; loops keep the owned [`Cursor`], which must outlive a step.
    ///
    /// Counts the debug-build work as each leaf is reached: one unit per element of the whole
    /// leaf, as the cursor counts per element, so on an early exit it can be up to 31 units
    /// higher than the cursor's.
    pub(crate) fn leaves(&self) -> Leaves<'_> {
        let mut stack = Vec::with_capacity(usize::from(self.height()) + 1);
        stack.extend(self.root.as_deref());
        Leaves { stack }
    }

    /// The elements in order, by reference (a flattening of [`List::leaves`]).
    pub(crate) fn iter(&self) -> impl Iterator<Item = &Value> {
        self.leaves().flatten()
    }

    /// The elements as an iterator of owned values.
    pub(crate) fn cursor_values(&self) -> impl Iterator<Item = Value> {
        let mut c = self.cursor();
        std::iter::from_fn(move || c.next())
    }

    /// An owned cursor over the elements (for loops, which hold it across steps).
    pub(crate) fn cursor(&self) -> Cursor {
        Cursor {
            stack: self.root.iter().cloned().collect(),
            leaf: None,
        }
    }
}

/// The leaves of a list in order, as slices of their elements (see [`List::leaves`]).
#[derive(Debug)]
pub(crate) struct Leaves<'a> {
    stack: Vec<&'a Node>,
}

impl<'a> Iterator for Leaves<'a> {
    type Item = &'a [Value];

    fn next(&mut self) -> Option<&'a [Value]> {
        while let Some(n) = self.stack.pop() {
            match &n.kind {
                Kind::Leaf(items) => {
                    crate::work::add(items.len() as u64);
                    return Some(items.as_slice());
                }
                Kind::Branch(l, r) => {
                    self.stack.push(r);
                    self.stack.push(l);
                }
            }
        }
        None
    }
}

/// An owned in-order cursor over a list.
#[derive(Debug)]
pub(crate) struct Cursor {
    stack: Vec<Arc<Node>>,
    leaf: Option<(Arc<Node>, usize)>,
}

impl Cursor {
    pub(crate) fn next(&mut self) -> Option<Value> {
        loop {
            if let Some((n, i)) = &mut self.leaf {
                if let Kind::Leaf(items) = &n.kind
                    && let Some(v) = items.get(*i)
                {
                    *i += 1;
                    crate::work::add(1);
                    return Some(v.clone());
                }
                self.leaf = None;
            }
            let n = self.stack.pop()?;
            match &n.kind {
                Kind::Leaf(_) => self.leaf = Some((n, 0)),
                Kind::Branch(l, r) => {
                    self.stack.push(Arc::clone(r));
                    self.stack.push(Arc::clone(l));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{List, Retired};
    use crate::heap::Heap;
    use crate::labels::Labels;
    use crate::value::{Fault, Value};

    /// A small deterministic generator (xorshift).
    pub(crate) struct Rng(pub(crate) u64);

    impl Rng {
        pub(crate) fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// A list held elsewhere (its copy-built twin, the in-place one, what both held).
    type Held = (List, List, Vec<(String, u128)>);

    pub(crate) fn ledger(h: &Heap) -> (u64, u64) {
        h.ledger().map_or((0, 0), |l| (l.live(), l.peak()))
    }

    /// The elements with their own labels, and the list's meta and shape.
    fn seen(l: &List) -> (Vec<(String, u128)>, crate::value::Meta, u8, u64) {
        let items = l
            .to_vec()
            .iter()
            .map(|v| (format!("{:?}", v.repr), u128::from(v.labels().bits())))
            .collect();
        (items, l.meta(), l.height(), l.len())
    }

    /// The tree's shape: each node's height and length, in order.
    fn shape(l: &List) -> Vec<(u8, u64)> {
        fn walk(n: &super::Node, out: &mut Vec<(u8, u64)>) {
            out.push((n.height, n.len));
            if let super::Kind::Branch(l, r) = &n.kind {
                walk(l, out);
                walk(r, out);
            }
        }
        let mut out = Vec::new();
        if let Some(r) = &l.root {
            walk(r, &mut out);
        }
        out
    }

    fn element(rng: &mut Rng, i: u64) -> Value {
        let v = Value::int(i64::try_from(i).unwrap_or(0));
        match rng.below(9) {
            0 => v.with_labels(Labels::source(1)),
            1 => Value::list(vec![Value::int(1), v]).unwrap(),
            _ => v,
        }
    }

    /// `push_in_place` gives `push`'s list, shape, meta and errors, with the ledger's live total
    /// and peak equal at every point (the retired part dropped where the old list is), whatever
    /// else holds parts of the list; nothing held elsewhere changes.
    #[test]
    fn push_in_place_is_push() {
        for seed in 1..=24u64 {
            let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            let limit = if seed % 3 == 0 {
                4_000 + seed * 1_013
            } else {
                1 << 40
            };
            let (hc, hi) = (Heap::with_limit(limit), Heap::with_limit(limit));
            let (mut copy, mut inplace) = (List::empty(), List::empty());
            let mut held: Vec<Held> = Vec::new();
            let mut reused = 0usize;
            for i in 0..420 {
                match rng.below(23) {
                    0..=1 => held.push((copy.clone(), inplace.clone(), seen(&copy).0)),
                    2 if !held.is_empty() => {
                        let k = usize::try_from(rng.below(held.len() as u64)).unwrap_or(0);
                        held.swap_remove(k);
                    }
                    3 => {
                        // A list sharing subtrees (a slice of itself) is pushed into instead.
                        let n = copy.len();
                        copy = copy.slice(&hc, 0, n.saturating_sub(1)).unwrap_or(copy);
                        inplace = inplace
                            .slice(&hi, 0, n.saturating_sub(1))
                            .unwrap_or(inplace);
                    }
                    _ => {}
                }
                assert_eq!(ledger(&hc), ledger(&hi), "seed {seed} step {i}");
                let v = element(&mut rng, i);
                let mut retired = Retired::default();
                let got = (
                    copy.push(&hc, v.clone()),
                    inplace.push_in_place(&hi, &v, &mut retired),
                );
                assert_eq!(
                    ledger(&hc),
                    ledger(&hi),
                    "seed {seed} step {i}: after the push"
                );
                match got {
                    (Ok(new), Ok(())) => {
                        reused +=
                            usize::from(retired.nodes.is_empty() && !retired.charges.is_empty());
                        copy = new;
                        retired.clear();
                    }
                    (Err(a), Err(b)) => {
                        assert_eq!(format!("{a:?}"), format!("{b:?}"));
                        assert!(retired.is_empty(), "a failed push retired something");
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
                    assert_eq!(&seen(x).0, was, "seed {seed} step {i}: a held list changed");
                }
            }
            if limit > 1 << 30 {
                assert!(reused > 300, "seed {seed}: few pushes in place ({reused})");
            }
        }
    }

    /// `concat_in_place` gives `concat`'s list, shape, meta and errors, with the ledger's live
    /// total and peak equal at every point, for right operands of every size (merged leaves,
    /// new branches, rotations, taller operands) and lists held elsewhere.
    #[test]
    fn concat_in_place_is_concat() {
        for seed in 1..=20u64 {
            let mut rng = Rng(seed.wrapping_mul(0xd1b5_4a32_d192_ed03));
            let limit = if seed % 4 == 0 {
                8_000 + seed * 1_511
            } else {
                1 << 40
            };
            let (hc, hi) = (Heap::with_limit(limit), Heap::with_limit(limit));
            let (mut copy, mut inplace) = (List::empty(), List::empty());
            let mut held: Vec<Held> = Vec::new();
            let mut fast = 0usize;
            for i in 0..160u64 {
                if rng.below(13) == 0 {
                    held.push((copy.clone(), inplace.clone(), seen(&copy).0));
                }
                let n = match rng.below(10) {
                    0 => 0,
                    1..=6 => rng.below(4),
                    7 | 8 => rng.below(40),
                    _ => rng.below(400),
                };
                let items: Vec<Value> = (0..n).map(|j| element(&mut rng, i * 1000 + j)).collect();
                // The right operand: built by its own run (charged), or a host's.
                let (tc, ti) = if rng.below(3) == 0 {
                    let t = List::from_vec(&Heap::unmetered(), items).unwrap();
                    (t.clone(), t)
                } else {
                    match (
                        List::from_vec(&hc, items.clone()),
                        List::from_vec(&hi, items),
                    ) {
                        (Ok(c), Ok(x)) => (c, x),
                        // The heap is full: both refused it alike.
                        (Err(_), Err(_)) => continue,
                        _ => panic!("seed {seed} step {i}: the ledgers differ"),
                    }
                };
                let mut retired = Retired::default();
                let got = (
                    copy.concat(&hc, &tc),
                    inplace.concat_in_place(&hi, &ti, &mut retired),
                );
                assert_eq!(
                    ledger(&hc),
                    ledger(&hi),
                    "seed {seed} step {i}: after the concat"
                );
                match got {
                    (Ok(new), Ok(())) => {
                        fast +=
                            usize::from(retired.nodes.is_empty() && !retired.charges.is_empty());
                        copy = new;
                        retired.clear();
                    }
                    (Err(a), Err(b)) => {
                        assert_eq!(format!("{a:?}"), format!("{b:?}"));
                        assert!(retired.is_empty(), "a failed concat retired something");
                    }
                    (a, b) => panic!("seed {seed} step {i}: {:?} against {:?}", a.err(), b.err()),
                }
                drop((tc, ti));
                assert_eq!(
                    ledger(&hc),
                    ledger(&hi),
                    "seed {seed} step {i}: after the drop"
                );
                assert_eq!(seen(&copy), seen(&inplace), "seed {seed} step {i}");
                assert_eq!(
                    (copy.well_formed(), shape(&copy)),
                    (inplace.well_formed(), shape(&inplace)),
                    "seed {seed} step {i}"
                );
                for (c, x, was) in &held {
                    assert_eq!(&seen(c).0, was);
                    assert_eq!(&seen(x).0, was, "seed {seed} step {i}: a held list changed");
                }
            }
            if limit > 1 << 30 {
                assert!(
                    fast > 20,
                    "seed {seed}: few concatenations in place ({fast})"
                );
            }
        }
    }

    /// A push that fails (too deep) changes nothing and charges nothing, in place or not.
    #[test]
    fn a_failed_push_in_place_changes_nothing() {
        let mut deep = Value::int(0);
        while let Ok(l) = List::from_vec(&Heap::unmetered(), vec![deep.clone()]) {
            deep = Value::new_list(l);
        }
        let (hc, hi) = (Heap::with_limit(1 << 30), Heap::with_limit(1 << 30));
        let mut l = List::empty();
        let mut c = List::empty();
        for i in 0..40 {
            c = c.push(&hc, Value::int(i)).unwrap();
            let mut r = Retired::default();
            l.push_in_place(&hi, &Value::int(i), &mut r).unwrap();
        }
        let before = (seen(&l), ledger(&hi));
        let mut r = Retired::default();
        let copied = c.push(&hc, deep.clone());
        let err = l.push_in_place(&hi, &deep, &mut r);
        assert!(matches!(copied, Err(Fault::Depth)) && matches!(err, Err(Fault::Depth)));
        assert!(r.is_empty());
        assert_eq!((seen(&l), ledger(&hi)), before);
        assert_eq!(ledger(&hc), ledger(&hi));
    }

    /// Nodes charged to no ledger (a host's value) or to another run's are never reused.
    #[test]
    fn only_this_runs_nodes_are_reused() {
        let host = List::from_vec(&Heap::unmetered(), (0..10).map(Value::int).collect()).unwrap();
        let other = Heap::with_limit(1 << 20);
        let theirs = List::from_vec(&other, (0..10).map(Value::int).collect()).unwrap();
        let mine = Heap::with_limit(1 << 20);
        for mut l in [host, theirs] {
            let mut r = Retired::default();
            l.push_in_place(&mine, &Value::int(10), &mut r).unwrap();
            assert!(r.charges.is_empty(), "a node of another ledger was reused");
            assert_eq!(
                r.nodes.len(),
                1,
                "the old tree is kept as the copy keeps it"
            );
            assert_eq!(l.len(), 11);
        }
    }
}
