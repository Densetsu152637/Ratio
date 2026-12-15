//! Assignment to places, and the reads of fields and indexes they share.

use std::sync::Arc;

use ratio_ir::{AssignOp, BinOp, Loc};

use super::Machine;
use super::state::Mode;
use super::types::fault;
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::labels::Labels;
use crate::ops;
use crate::ops::steps_for;
use crate::prepare::{NodeId, PKind, PStep, PStmt, Prepared};
use crate::value::{Fault, Repr, Value};

impl Machine {
    /// Performs an assignment: reads the place, applies the operator, rebuilds the containers
    /// on the path (immutable values: a new value is made at each step).
    pub(super) fn assign(&mut self, p: &Prepared, block: NodeId, stmt: u32, mut vals: Vec<Value>) {
        let PKind::Block(stmts) = &p.node(block).kind else {
            return;
        };
        let Some(PStmt::Assign {
            slot,
            path,
            op,
            loc,
            ..
        }) = stmts.get(stmt as usize)
        else {
            return;
        };
        let (slot, op, loc) = (*slot, *op, *loc);
        let Some(value) = vals.pop() else {
            return self.invalid("an assignment without a value", Labels::NONE, loc);
        };
        let Some(root) = self.assign_root(slot, op, !path.is_empty(), loc) else {
            return;
        };
        let Some((mut chain, keys)) = self.assign_descend(op, path, root, vals, loc) else {
            return;
        };
        let old = chain.pop().unwrap_or_default();
        let new = if op == AssignOp::Set {
            value
        } else {
            match self.assign_operate(p, op, slot, path.is_empty(), old, &value, loc) {
                Ok(v) => v,
                Err(e) => return self.fail(e),
            }
        };
        let Some(acc) = self.assign_rebuild(path, chain, keys, new, loc) else {
            return;
        };
        self.set(slot, acc);
        // What an in-place update of this statement's call displaced is given back here, where
        // the walk drops the old value.
        self.retired.clear();
        self.mode = Mode::Ret(Value::unit());
    }

    /// The local an assignment writes, checked: `None` once it has raised.
    fn assign_root(&mut self, slot: u32, op: AssignOp, into_part: bool, loc: Loc) -> Option<Value> {
        // The branch restriction (chapter 03): a `var` declared outside a concurrent branch
        // cannot be assigned inside it.
        let declared = self.local(slot).map(|s| s.level);
        if declared != Some(self.level) {
            let mut e = raise(
                &self.p,
                Kind::Invalid,
                "a `var` declared outside a concurrent branch cannot be assigned inside it",
                Labels::NONE,
                loc,
            );
            // A program defect: fatal, so a sibling `race` branch cannot hide it.
            e.class = ErrClass::Fatal;
            self.fail(e);
            return None;
        }
        let Some(root) = self.get(slot) else {
            self.invalid("a local slot out of range", Labels::NONE, loc);
            return None;
        };
        // A compound assignment, or one into a part of a container, reads the place: a frame
        // without `secrets` may not read a secret there.
        if (op != AssignOp::Set || into_part) && self.refuses_secret(&root) {
            let e = self.sees_refusal("a secret local was read by an assignment");
            self.fail(e);
            return None;
        }
        Some(root)
    }

    /// Walks down the path from `root`, keeping each container (the chain, ending in the old
    /// value of the place) and each index key; `None` once it has raised. `idx` holds the
    /// evaluated index operands.
    fn assign_descend(
        &mut self,
        op: AssignOp,
        path: &[PStep],
        root: Value,
        idx: Vec<Value>,
        loc: Loc,
    ) -> Option<(Vec<Value>, Vec<Value>)> {
        let mut chain = vec![root];
        let mut idx = idx.into_iter();
        let mut keys: Vec<Value> = Vec::new();
        for (i, step) in path.iter().enumerate() {
            let cur = chain.last().cloned().unwrap_or_default();
            // A plain `=` does not read the place it writes (a map key may be new).
            let reads = op != AssignOp::Set || i + 1 < path.len();
            let next = match step {
                PStep::Field(name) => cur.field(name),
                PStep::Index(_) if !reads => {
                    keys.push(idx.next().unwrap_or_default());
                    Some(Value::unit())
                }
                PStep::Index(_) => {
                    let k = idx.next().unwrap_or_default();
                    if let Repr::Map(m) = &cur.repr
                        && let Err(e) = self.charge(ops::key_charge(m.len(), &k), loc)
                    {
                        self.fail(e);
                        return None;
                    }
                    let got = self.index_value(&cur, &k, loc);
                    keys.push(k);
                    match got {
                        Ok(v) => Some(v),
                        Err(e) => {
                            self.fail(e);
                            return None;
                        }
                    }
                }
            };
            let Some(next) = next else {
                self.invalid(
                    "an assignment to a field the value does not have",
                    cur.labels,
                    loc,
                );
                return None;
            };
            chain.push(next);
        }
        Some((chain, keys))
    }

    /// The new value of a compound assignment: `old` operated on by `value`.
    #[allow(clippy::too_many_arguments, reason = "the parts of one assignment")]
    fn assign_operate(
        &mut self,
        p: &Prepared,
        op: AssignOp,
        slot: u32,
        whole_local: bool,
        old: Value,
        value: &Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        let bop = match op {
            AssignOp::Add => BinOp::Add,
            AssignOp::Sub => BinOp::Sub,
            AssignOp::Mul => BinOp::Mul,
            _ => BinOp::Div,
        };
        // `s += t` reads and writes the whole local: the last use of its value.
        if bop == BinOp::Add && whole_local && p.fast_paths() {
            self.add_in_place(p, slot, old, value, loc, false)
        } else {
            self.binary(p, bop, &old, value, loc)
        }
    }

    /// Rebuilds the containers from the leaf up, `new` being the place's new value: the new
    /// value of the local, or `None` once it has raised.
    fn assign_rebuild(
        &mut self,
        path: &[PStep],
        mut chain: Vec<Value>,
        keys: Vec<Value>,
        new: Value,
        loc: Loc,
    ) -> Option<Value> {
        let mut acc = new;
        let mut keys = keys.into_iter().rev();
        for step in path.iter().rev() {
            let container = chain.pop().unwrap_or_default();
            let rebuilt = match step {
                PStep::Field(name) => self.with_field(&container, name, acc, loc),
                PStep::Index(_) => {
                    let k = keys.next().unwrap_or_default();
                    if let Repr::Map(m) = &container.repr
                        && let Err(e) = self.charge(ops::key_charge(m.len(), &k), loc)
                    {
                        self.fail(e);
                        return None;
                    }
                    self.with_index(&container, &k, acc, loc)
                }
            };
            match rebuilt {
                Ok(v) => acc = v,
                Err(e) => {
                    self.fail(e);
                    return None;
                }
            }
        }
        Some(acc)
    }

    pub(super) fn with_field(
        &self,
        r: &Value,
        name: &str,
        v: Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        if matches!(r.repr, Repr::Computed(_)) {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a `Computed` is read, never assigned into: only an evaluator makes one",
                r.labels,
                loc,
            ));
        }
        if matches!(r.repr, Repr::Quote(_)) {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a `Quote` is read, never assigned into: only a check against evidence makes one",
                r.labels,
                loc,
            ));
        }
        let Repr::Record(rd) = &r.repr else {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "a field assignment on something that is not a record",
                r.labels,
                loc,
            ));
        };
        let Some(i) = rd.layout.index(name) else {
            return Err(raise(
                &self.p,
                Kind::Invalid,
                "no such field",
                r.labels,
                loc,
            ));
        };
        let mut items = rd.items.to_vec();
        items[i] = v;
        Value::new_record(&self.heap, Arc::clone(&rd.layout), items)
            .map(|x| x.with_labels(r.labels))
            .map_err(|f| fault(&self.p, f, r.labels, loc))
    }

    pub(super) fn with_index(
        &self,
        c: &Value,
        k: &Value,
        v: Value,
        loc: Loc,
    ) -> Result<Value, RtError> {
        // Which element changed depends on the index, and for a map on every key the index
        // was compared with (and what is inside a composite key).
        let labels = c.labels
            | k.quick()
            | match &c.repr {
                Repr::Map(m) => m.probe(k).1,
                _ => Labels::NONE,
            };
        let out = match (&c.repr, &k.repr) {
            (Repr::List(l), Repr::Int(i)) => {
                let i = u64::try_from(*i).map_err(|_| {
                    raise(
                        &self.p,
                        Kind::Invalid,
                        "a list index out of range",
                        labels,
                        loc,
                    )
                })?;
                l.set(&self.heap, i, v).map(Value::new_list)
            }
            (Repr::Map(m), _) => m.insert(&self.heap, k.clone(), v).map(Value::new_map),
            _ => Err(Fault::Invalid(
                "an index assignment on something that is not a list or map".to_owned(),
            )),
        };
        out.map(|x| x.with_labels(labels))
            .map_err(|f| fault(&self.p, f, labels, loc))
    }

    /// A local's value: refused when it is a secret the frame may not see (a `with` block that
    /// dropped `secrets` cannot read one its enclosing scope holds).
    pub(super) fn read_local(&self, slot: u32, loc: Loc) -> Result<Value, RtError> {
        match self.get(slot) {
            Some(v) if self.refuses_secret(&v) => Err(self.sees_refusal("a secret local was read")),
            Some(v) => Ok(v),
            None => Err(raise(
                &self.p,
                Kind::Invalid,
                "a local slot out of range",
                Labels::NONE,
                loc,
            )),
        }
    }

    /// The value of an `Index` node: `c[k]`, with its charge beyond the node's step (indexing
    /// `Json` looks through the node, `linear` in its size; a map's key comparisons walk the
    /// key).
    pub(super) fn index_node(&mut self, c: &Value, k: &Value, loc: Loc) -> Result<Value, RtError> {
        let extra = match &c.repr {
            Repr::Json(_) => steps_for(ops::size(c)),
            Repr::Map(m) => ops::key_charge(m.len(), k),
            _ => 0,
        };
        self.charge(extra, loc)?;
        self.index_value(c, k, loc)
    }

    /// `c[k]`.
    pub(super) fn index_value(&self, c: &Value, k: &Value, loc: Loc) -> Result<Value, RtError> {
        // A map lookup (a hit or a miss) depends on every key on its path, composite keys'
        // parts included.
        let labels = c.labels
            | k.quick()
            | match &c.repr {
                Repr::Map(m) => m.probe(k).1,
                _ => Labels::NONE,
            };
        match (&c.repr, &k.repr) {
            (Repr::List(l), Repr::Int(i)) => u64::try_from(*i)
                .ok()
                .and_then(|i| l.get(i))
                .map(|v| v.clone().with_labels(labels))
                .ok_or_else(|| {
                    raise(
                        &self.p,
                        Kind::Invalid,
                        "a list index out of range",
                        labels,
                        loc,
                    )
                }),
            (Repr::Map(m), _) => m
                .get_entry(k)
                .map(|(stored, v)| v.clone().with_labels(labels | stored.quick()))
                .ok_or_else(|| {
                    raise(
                        &self.p,
                        Kind::NotFound,
                        "no such key in the map",
                        labels,
                        loc,
                    )
                }),
            (Repr::Json(_), _) => Ok(crate::json::index(c, k).with_labels(labels)),
            _ => Err(raise(
                &self.p,
                Kind::Invalid,
                "`[…]` on something that is not a list, map or JSON",
                labels,
                loc,
            )),
        }
    }
}
