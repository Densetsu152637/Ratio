//! Reachability and alternate selection within a block.

use ratio_syntax::Span;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reachability {
    Unreachable,
    FallsThrough,
    Diverges,
}

/// Tracks the current statement separately from later siblings. A stated return or break
/// within a statement can select its fallthrough without selecting the statement itself.
pub(super) struct BlockFlow {
    pub(super) span: Span,
    pub(super) alternate: bool,
    later_alternate: bool,
    reachability: Reachability,
}

impl BlockFlow {
    pub(super) fn new(span: Span, alternate: bool, reachable: bool) -> Self {
        let reachability = if reachable {
            Reachability::FallsThrough
        } else {
            Reachability::Unreachable
        };
        Self {
            span,
            alternate,
            later_alternate: alternate,
            reachability,
        }
    }

    /// A diverging statement is reachable itself, even though later siblings are unreachable.
    pub(super) fn reachable(&self) -> bool {
        self.reachability != Reachability::Unreachable
    }

    pub(super) fn select_fallthrough(&mut self) {
        if self.reachability == Reachability::FallsThrough {
            self.later_alternate = true;
        }
    }

    /// Advances to the next sibling and returns whether it is reachable.
    pub(super) fn begin_statement(&mut self, diverges: bool) -> bool {
        if self.reachability != Reachability::FallsThrough {
            self.reachability = Reachability::Unreachable;
            return false;
        }
        self.alternate = self.later_alternate;
        if diverges {
            self.reachability = Reachability::Diverges;
        }
        true
    }
}
