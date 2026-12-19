//! The main conversation: noting its handles and refusing outside ones.

use ratio_ir::Loc;

use super::Machine;
use super::control::MAX_MAIN_CONVS;
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::labels::Labels;
use crate::value::Value;

impl Machine {
    /// Records conversations an effect made in this branch (or call of `step`), and the main
    /// conversation's handles (at most [`MAX_MAIN_CONVS`]): the only ones
    /// a branch may append to or run a model on (chapter 03, branch restrictions).
    pub(super) fn note_conversation(&mut self, builtin: &str, answer: &Value) {
        if builtin == "context.main" {
            let mut mains = self
                .shared
                .main_convs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if mains.len() < MAX_MAIN_CONVS && !mains.iter().any(|c| crate::ops::eq(c, answer)) {
                mains.push(answer.clone());
            }
        }
        if self.level > 0
            && matches!(builtin, "context.new" | "context.fork" | "context.fork_at")
            && self.convs.len() < 4096
        {
            self.convs.push(answer.clone());
        }
    }

    /// Refuses `context.main()`, and every built-in whose `conv` is the main conversation,
    /// while an authored frame that is not a declared `@task` entry is open (stage 21): such a
    /// harness could otherwise append notices or user messages to the user's conversation or
    /// read it. `Denied { by: attenuation }`.
    pub(super) fn authored_main(
        &self,
        builtin: &str,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Option<RtError> {
        let held = self
            .frames
            .origins()
            .any(|o| self.p.is_authored(o) && !self.p.is_task_entry(o));
        if !held {
            return None;
        }
        let reaches = builtin == "context.main"
            || crate::host::bridge::traits(builtin)
                .is_some_and(|t| t.params.first().map(|p| &**p) == Some("conv"))
                && args.first().cloned().flatten().is_some_and(|conv| {
                    let mains = self
                        .shared
                        .main_convs
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Once the record is full, every handle counts as the main one (fails
                    // closed: a handle it could not record is never let through).
                    mains.len() >= MAX_MAIN_CONVS || mains.iter().any(|c| crate::ops::eq(c, &conv))
                });
        reaches.then(|| {
            raise(
                &self.p,
                Kind::Denied("attenuation"),
                &format!(
                    "`{builtin}` reaches the main conversation, which an authored harness that is \
                     not a `@task` entry may not use"
                ),
                Labels::NONE,
                loc,
            )
        })
    }

    /// Inside a branch or `step`: refuses an effect that appends to or runs a model on a
    /// conversation the branch did not make (a built-in, not `@local` or `@pure`, whose first
    /// parameter is the conversation `conv`).
    pub(super) fn outside_conversation(
        &self,
        builtin: &str,
        args: &[Option<Value>],
        loc: Loc,
    ) -> Option<RtError> {
        if self.level == 0 {
            return None;
        }
        let t = crate::host::bridge::traits(builtin)?;
        if t.local || t.pure || t.params.first().map(|p| &**p) != Some("conv") {
            return None;
        }
        let conv = args.first().cloned().flatten().unwrap_or_default();
        if self.convs.iter().any(|c| crate::ops::eq(c, &conv)) {
            return None;
        }
        let mut e = raise(
            &self.p,
            Kind::Invalid,
            &format!(
                "`{builtin}` on a conversation made outside this concurrent branch (or this call \
                 of `par_fold`'s step)"
            ),
            Labels::NONE,
            loc,
        );
        // A program defect (chapter 03, branch restrictions).
        e.class = ErrClass::Fatal;
        Some(e)
    }
}
