//! The scheduler's task table: every task of the evaluation, addressed by [`TaskId`].

use std::ops::{Index, IndexMut};

use super::{Task, TaskId};

/// The tasks of an evaluation. A task is only ever added (the root first, then branches and
/// fold steps), never removed, so a [`TaskId`] taken from the table stays valid for the
/// evaluation's life; that is the invariant the indexing below relies on.
pub(super) struct Tasks(Vec<Task>);

impl Tasks {
    /// A table holding only the root task, which is [`TaskId`] 0.
    pub(super) fn with_root(root: Task) -> Tasks {
        Tasks(vec![root])
    }

    /// The number of tasks, which is also the next task's id.
    pub(super) fn len(&self) -> usize {
        self.0.len()
    }

    /// Adds a task; its id is the length before the call.
    pub(super) fn push(&mut self, task: Task) {
        self.0.push(task);
    }

    pub(super) fn iter(&self) -> std::slice::Iter<'_, Task> {
        self.0.iter()
    }
}

impl Index<TaskId> for Tasks {
    type Output = Task;

    /// # Panics
    ///
    /// Never for an id this table issued (see the type's invariant).
    #[allow(
        clippy::indexing_slicing,
        reason = "task ids are issued by this table and never invalidated"
    )]
    fn index(&self, id: TaskId) -> &Task {
        &self.0[id]
    }
}

impl IndexMut<TaskId> for Tasks {
    #[allow(
        clippy::indexing_slicing,
        reason = "task ids are issued by this table and never invalidated"
    )]
    fn index_mut(&mut self, id: TaskId) -> &mut Task {
        &mut self.0[id]
    }
}
