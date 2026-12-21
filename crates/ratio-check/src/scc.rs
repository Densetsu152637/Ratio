//! Strongly connected components of a directed graph given as adjacency lists (Tarjan's
//! algorithm with an explicit stack, so a deep graph never overflows the call stack).
//!
//! One implementation serves the call-graph analysis and the constant-cycle check. The graph's
//! nodes are the indices of the edge list, and every edge target is such an index: the callers
//! build the lists from node tables, so a target out of range is a bug in the caller, not an
//! input.

/// The mark of a node not yet visited.
const UNSEEN: usize = usize::MAX;

/// The components of the graph, each after every component it reaches (callees first), its
/// members in the order they leave the stack (the component's first-visited node last).
pub(crate) fn components(edges: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = edges.len();
    let mut walk = Walk {
        edges,
        index: vec![UNSEEN; n],
        low: vec![0; n],
        on_stack: vec![false; n],
        stack: Vec::new(),
        next: 0,
        found: Vec::new(),
    };
    for root in 0..n {
        if walk.index[root] == UNSEEN {
            walk.visit(root);
        }
    }
    walk.found
}

/// The state of one walk: each node's visit number and lowest reachable visit number.
struct Walk<'a> {
    edges: &'a [Vec<usize>],
    index: Vec<usize>,
    low: Vec<usize>,
    on_stack: Vec<bool>,
    stack: Vec<usize>,
    next: usize,
    found: Vec<Vec<usize>>,
}

impl Walk<'_> {
    /// Numbers `v` and puts it on the component stack.
    fn enter(&mut self, v: usize) {
        self.index[v] = self.next;
        self.low[v] = self.next;
        self.next += 1;
        self.stack.push(v);
        self.on_stack[v] = true;
    }

    /// Walks everything reachable from `root`, emitting each component that closes.
    fn visit(&mut self, root: usize) {
        let mut frames: Vec<(usize, usize)> = vec![(root, 0)];
        self.enter(root);
        while let Some(&mut (v, ref mut edge)) = frames.last_mut() {
            if let Some(&w) = self.edges[v].get(*edge) {
                *edge += 1;
                if self.index[w] == UNSEEN {
                    self.enter(w);
                    frames.push((w, 0));
                } else if self.on_stack[w] {
                    self.low[v] = self.low[v].min(self.index[w]);
                }
                continue;
            }
            frames.pop();
            if let Some(&(parent, _)) = frames.last() {
                self.low[parent] = self.low[parent].min(self.low[v]);
            }
            if self.low[v] == self.index[v] {
                let component = self.pop_component(v);
                self.found.push(component);
            }
        }
    }

    /// The members of the component rooted at `v`, popped off the stack.
    fn pop_component(&mut self, v: usize) -> Vec<usize> {
        let mut members = Vec::new();
        while let Some(w) = self.stack.pop() {
            self.on_stack[w] = false;
            members.push(w);
            if w == v {
                break;
            }
        }
        members
    }
}

#[cfg(test)]
mod tests {
    use super::components;

    #[test]
    fn callees_come_first_and_cycles_stay_together() {
        // 0 -> 1 -> 2 -> 1, 2 -> 3, 4 alone with a self loop.
        let edges = vec![vec![1], vec![2], vec![1, 3], vec![], vec![4]];
        let found = components(&edges);
        let position = |node: usize| found.iter().position(|c| c.contains(&node));
        assert_eq!(found.len(), 4);
        assert_eq!(position(1), position(2));
        assert!(position(3) < position(1));
        assert!(position(1) < position(0));
        assert_eq!(found[position(4).unwrap_or(0)], vec![4]);
    }
}
