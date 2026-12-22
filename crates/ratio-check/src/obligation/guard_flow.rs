//! Reaching value dependencies for tune-sensitive guards.

use std::collections::{HashMap, HashSet};

use ratio_syntax::Span;

use crate::{ItemRef, LocalId, Res};

type BlockId = usize;
pub(super) type ValueId = usize;

#[derive(Default)]
struct Block {
    predecessors: Vec<BlockId>,
    writes: HashMap<LocalId, ValueId>,
}

#[derive(Default)]
struct Value {
    items: Vec<ItemRef>,
    inputs: Vec<ValueId>,
}

/// Local reads capture the last write in their block or a shared block-entry value.
/// The latter is resolved after the walk, so a loop head can also see its backedge.
pub(super) struct GuardFlow {
    enabled: bool,
    blocks: Vec<Block>,
    pub(super) current: BlockId,
    pub(super) control: Option<ValueId>,
    pub(super) loops: Vec<(BlockId, BlockId)>,
    pub(super) handler: Option<BlockId>,
    values: Vec<Value>,
    // At most one entry node per requested (block, local) pair, even for a cycle.
    entries: HashMap<(BlockId, LocalId), ValueId>,
    pending_entries: Vec<(BlockId, LocalId, ValueId)>,
    guards: Vec<(Span, ValueId)>,
}

impl GuardFlow {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            enabled,
            blocks: vec![Block::default()],
            current: 0,
            control: None,
            loops: Vec::new(),
            handler: None,
            values: Vec::new(),
            entries: HashMap::new(),
            pending_entries: Vec::new(),
            guards: Vec::new(),
        }
    }

    pub(super) fn block(&mut self) -> BlockId {
        if !self.enabled {
            return 0;
        }
        let index = self.blocks.len();
        self.blocks.push(Block::default());
        index
    }

    pub(super) fn link(&mut self, from: BlockId, to: BlockId) {
        if self.enabled {
            self.blocks[to].predecessors.push(from);
        }
    }

    pub(super) fn branch(&mut self, from: BlockId) {
        self.current = self.block();
        self.link(from, self.current);
    }

    pub(super) fn value(&mut self, refs: Vec<Res>) -> ValueId {
        let mut value = Value::default();
        for reference in refs {
            match reference {
                Res::Item(item) => value.items.push(item),
                Res::Local(local) => value.inputs.push(self.read(self.current, local)),
                _ => {}
            }
        }
        self.add(value)
    }

    pub(super) fn enter_control(&mut self, condition: Option<ValueId>) -> Option<ValueId> {
        let outer = self.control;
        if let Some(condition) = condition {
            let inputs = [outer, Some(condition)].into_iter().flatten().collect();
            self.control = Some(self.add(Value {
                inputs,
                ..Value::default()
            }));
        }
        outer
    }

    pub(super) fn write(&mut self, local: LocalId, refs: Vec<Res>) {
        let value = self.value(refs);
        self.values[value].inputs.extend(self.control);
        self.blocks[self.current].writes.insert(local, value);
        self.observe_exception();
    }

    pub(super) fn observe_exception(&mut self) {
        if let Some(handler) = self.handler {
            let from = self.current;
            self.link(from, handler);
            // A later write must not change the value already visible at this exit.
            self.branch(from);
        }
    }

    pub(super) fn protect(&mut self, span: Span, refs: Vec<Res>) {
        let value = self.value(refs);
        self.guards.push((span, value));
    }

    fn add(&mut self, value: Value) -> ValueId {
        let index = self.values.len();
        self.values.push(value);
        index
    }

    fn read(&mut self, block: BlockId, local: LocalId) -> ValueId {
        if let Some(&value) = self.blocks[block].writes.get(&local) {
            return value;
        }
        if let Some(&value) = self.entries.get(&(block, local)) {
            return value;
        }
        let value = self.add(Value::default());
        self.entries.insert((block, local), value);
        self.pending_entries.push((block, local, value));
        value
    }

    pub(super) fn finish(mut self, deps: Option<&HashSet<ItemRef>>) -> (Vec<Span>, Vec<ItemRef>) {
        let live = self.reachable_blocks();
        while let Some((block, local, value)) = self.pending_entries.pop() {
            let predecessors = self.blocks[block].predecessors.clone();
            for predecessor in predecessors {
                if live.contains(&predecessor) {
                    let input = self.read(predecessor, local);
                    self.values[value].inputs.push(input);
                }
            }
        }

        if let Some(deps) = deps {
            let tuned = self.tuned_values(deps);
            let failures = self
                .guards
                .into_iter()
                .filter_map(|(span, value)| tuned.contains(&value).then_some(span));
            (failures.collect(), Vec::new())
        } else {
            (Vec::new(), self.protected_items())
        }
    }

    fn reachable_blocks(&self) -> HashSet<BlockId> {
        let mut successors = vec![Vec::new(); self.blocks.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for &predecessor in &block.predecessors {
                successors[predecessor].push(index);
            }
        }
        let mut live = HashSet::new();
        let mut pending = vec![0];
        while let Some(block) = pending.pop() {
            if live.insert(block) {
                pending.extend(&successors[block]);
            }
        }
        live
    }

    fn tuned_values(&self, deps: &HashSet<ItemRef>) -> HashSet<ValueId> {
        let mut readers = vec![Vec::new(); self.values.len()];
        let mut pending = Vec::new();
        for (reader, value) in self.values.iter().enumerate() {
            if value.items.iter().any(|item| deps.contains(item)) {
                pending.push(reader);
            }
            for &input in &value.inputs {
                readers[input].push(reader);
            }
        }
        let mut tuned = HashSet::new();
        while let Some(value) = pending.pop() {
            if tuned.insert(value) {
                pending.extend(&readers[value]);
            }
        }
        tuned
    }

    fn protected_items(&self) -> Vec<ItemRef> {
        let mut pending: Vec<_> = self.guards.iter().map(|&(_, value)| value).collect();
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        while let Some(index) = pending.pop() {
            if seen.insert(index) {
                let value = &self.values[index];
                items.extend(&value.items);
                pending.extend(&value.inputs);
            }
        }
        items
    }
}
