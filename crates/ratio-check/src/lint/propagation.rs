//! Propagation through ordered expressions and statements.

use ratio_syntax::Span;

use crate::tables::Key;

use super::{Guard, St};

/// One scope points to a contiguous range of propagation events. Nested scopes may
/// contribute to their parent's range without copying keys.
#[derive(Clone, Copy)]
pub(super) struct PropagationScope {
    outer: bool,
    start: usize,
    guard_floor: usize,
    active: bool,
}

/// Within one active range, diagnostics only need to collect each new event once.
pub(super) struct PropagationGuard {
    recorded: usize,
    end: usize,
}

impl St<'_> {
    /// Saved propagation from outside an ordered sequence does not guard that sequence's
    /// siblings. It is restored when the sequence finishes.
    pub(super) fn begin_propagation(&mut self) -> PropagationScope {
        PropagationScope {
            outer: std::mem::take(&mut self.propagated),
            start: self.propagation_sites.len(),
            guard_floor: self.guards.len(),
            active: false,
        }
    }

    /// A derived `Result`'s `?` guards what runs after it succeeds.
    pub(super) fn note_propagation(&mut self, span: Span) {
        self.propagated = true;
        if self.collect {
            self.propagation_sites.push(Key::from(span));
        }
    }

    /// Once a sibling propagates, a single model-only guard represents the whole sequence.
    pub(super) fn activate_propagation(&mut self, scope: &mut PropagationScope) {
        if !self.propagated {
            return;
        }
        if !scope.active {
            scope.active = true;
            self.guards.push(Guard {
                derived: true,
                model_only: true,
                subject: None,
                condition: None,
            });
            if self.collect {
                self.propagation_guards.push(PropagationGuard {
                    recorded: scope.start,
                    end: self.propagation_sites.len(),
                });
            }
        } else if let Some(guard) = self.propagation_guards.last_mut() {
            guard.end = self.propagation_sites.len();
        }
    }

    /// Leaves the sequence, removing all its guards and passing pending propagation back.
    pub(super) fn end_propagation(&mut self, scope: PropagationScope) {
        self.guards.truncate(scope.guard_floor);
        if scope.active && self.collect {
            self.propagation_guards.pop();
        }
        self.propagated |= scope.outer || scope.active;
    }

    /// A closure's own propagation stops at its body. The sequence that constructs the
    /// closure only inherits propagation that was pending before the closure.
    pub(super) fn discard_propagation(&mut self, scope: PropagationScope) {
        self.propagated = scope.outer;
        self.propagation_sites.truncate(scope.start);
    }

    /// Adds propagation keys only for sites where a guard diagnostic actually fired.
    pub(super) fn record_propagation_guards(&mut self) {
        for guard in &mut self.propagation_guards {
            self.model_guard_spans.extend(
                self.propagation_sites[guard.recorded..guard.end]
                    .iter()
                    .copied(),
            );
            guard.recorded = guard.end;
        }
    }
}
