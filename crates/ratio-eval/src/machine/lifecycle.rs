//! Starting an evaluation, its accessors, resuming after an effect, and the `run` loop that
//! dispatches on the machine's [`Mode`].

use std::sync::Arc;

use ratio_ir::Loc;

use super::state::{BuiltinWork, Credit, K, Mode, Signal, Waiting};
use super::types::{CHECKPOINT, CancelToken, EffectRequest, Limits, Outcome, Suspend, fault};
use super::{Machine, StartError};
use crate::builtins::{ReCache, Resume};
use crate::commitments::refinement::{BEGIN, VerifiedBegin};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::frame::stack::{FrameStack, Session};
use crate::frame::{FrameCtx, FrameKind, SeesItem};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::plist::Retired;
use crate::pool::PoolSession;
use crate::prepare::{PItemKind, Prepared};
use crate::value::Value;

impl Machine {
    /// An evaluation of `entry` with `args`.
    ///
    /// # Errors
    ///
    /// When `entry` is not a function or prompt, or takes more arguments than given and has no
    /// defaults for the rest.
    pub fn new(
        p: Arc<Prepared>,
        entry: crate::prepare::Entry,
        args: Vec<Value>,
        limits: Limits,
        cancel: CancelToken,
    ) -> Result<Machine, StartError> {
        Machine::with_session(p, entry, args, limits, cancel, &Session::default())
    }

    /// An evaluation of `entry` with `args` in a session the host describes: its scope (what
    /// every frame is attenuated from) and the root of its frame paths. A harness entry opens
    /// its own frame from the session's scope, with its declared configuration.
    ///
    /// # Errors
    ///
    /// As [`Machine::new`].
    pub fn with_session(
        p: Arc<Prepared>,
        entry: crate::prepare::Entry,
        args: Vec<Value>,
        limits: Limits,
        cancel: CancelToken,
        session: &Session,
    ) -> Result<Machine, StartError> {
        let limits = limits.clamped();
        let item = p
            .items
            .get(entry.0 as usize)
            .ok_or(StartError::NotCallable)?;
        let PItemKind::Func(func) = item.kind else {
            return Err(StartError::NotCallable);
        };
        let f = &p.funcs[func as usize];
        if args.len() > f.params.len() {
            return Err(StartError::Arguments);
        }
        let consts = vec![None; p.items.len()];
        let fast = p.fast_paths();
        let mut m = Machine {
            p,
            ctl: Vec::new(),
            slots: Vec::new(),
            bases: Vec::new(),
            base: 0,
            mode: Mode::Done,
            resuming: false,
            consts,
            overlay_pin: None,
            prompts: Vec::new(),
            heap: Heap::with_limit(limits.heap),
            limits,
            steps: 0,
            next_checkpoint: CHECKPOINT,
            depth: 0,
            level: 0,
            yield_due: false,
            cancel,
            outcome: None,
            pending: None,
            frames: FrameStack::new(session, limits.steps),
            pending_override: None,
            site_hint: 0,
            node_hint: 0,
            opening: 0,
            offload: None,
            credit: Credit::new(fast),
            fast_count: 0,
            retired: Retired::default(),
            in_place_count: 0,
            fast_stack: Vec::new(),
            fast_labels: Vec::new(),
            re_cache: ReCache::default(),
            effects: 0,
            host: None,
            fence: None,
            fenced: None,
            cancel_seen: false,
            next_scope: 1,
            step_cap: None,
            start: None,
            shared: Arc::new(crate::control::Shared::default()),
            notes: Vec::new(),
            convs: Vec::new(),
            #[cfg(debug_assertions)]
            work_log: Vec::new(),
        };
        let mut given: Vec<Option<Value>> = args.into_iter().map(Some).collect();
        given.resize(m.p.funcs[func as usize].params.len(), None);
        // The entry is entered on the first `run`, once the host frames open through is set:
        // an entry harness's frame is opened through the host like any other.
        m.start = Some((func, given.into()));
        Ok(m)
    }

    pub(crate) fn install_overlay(
        &mut self,
        approved: &crate::overlay::ApprovedOverlay,
    ) -> Result<(), StartError> {
        let overlay = approved.overlay();
        let (func, _) = self.start.as_ref().ok_or(StartError::OverlayMismatch)?;
        let module = self.p.node(self.p.funcs[*func as usize].body).loc.module as usize;
        let package = &self.p.modules[module].0;
        if package.as_ref() != overlay.package()
            || !self
                .p
                .closures
                .iter()
                .any(|(name, hash)| name == package && *hash == overlay.pin().closure_hash)
        {
            return Err(StartError::OverlayMismatch);
        }
        for (name, value) in overlay.values() {
            let (index, ty) = self
                .p
                .tunes
                .get(&(package.to_string(), name.clone()))
                .ok_or(StartError::OverlayMismatch)?;
            self.consts[*index as usize] =
                Some(value.to_runtime_value(&self.heap, &self.p, *ty).map_err(
                    |fault| match fault {
                        crate::Fault::Invalid(_) => StartError::OverlayMismatch,
                        _ => StartError::OverlayTooLarge,
                    },
                )?);
        }
        self.overlay_pin = Some(overlay.pin());
        Ok(())
    }

    /// The steps charged so far.
    #[must_use]
    pub fn steps(&self) -> u64 {
        self.steps
    }

    /// The run's heap ledger.
    #[must_use]
    pub fn heap(&self) -> &Heap {
        &self.heap
    }

    /// How many times this machine took a fast path, for tests that compare the
    /// fast paths with the general walk.
    #[doc(hidden)]
    #[must_use]
    pub fn fast_count(&self) -> u64 {
        self.fast_count
    }

    /// How many `s = list.push(s, x)` and `s = map.set(s, k, v)` calls this machine made on
    /// the slot's own value, for tests that check the in-place updates ran.
    #[doc(hidden)]
    #[must_use]
    pub fn in_place_count(&self) -> u64 {
        self.in_place_count
    }

    /// Runs pure built-ins over large inputs on `session`'s pool (chapter 01): the same
    /// results, labels and charges, while [`Machine::run`] returns [`Suspend::Wait`].
    pub fn set_offload(&mut self, session: Option<PoolSession>) {
        self.offload = session;
    }

    /// The evaluation's cancellation token.
    #[must_use]
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// Every pure built-in call so far, with its charge and its counted work (debug builds).
    #[cfg(debug_assertions)]
    #[must_use]
    pub fn work_log(&self) -> &[BuiltinWork] {
        &self.work_log
    }

    /// The prepared program being run.
    #[must_use]
    pub fn prepared(&self) -> &Arc<Prepared> {
        &self.p
    }

    /// The frame the evaluation is in now.
    #[must_use]
    pub fn frame(&self) -> &FrameCtx {
        &self.frames.top().ctx
    }

    /// Answers the effect the last [`Suspend::Effect`] asked for.
    ///
    /// For `declassify`, the host answers only whether the user agreed (`true`): the
    /// interpreter itself removes the labels, from the argument alone, so no host can remove
    /// a label from anything else. Any other answer is refused (`Denied { by: user }` for
    /// `false`).
    ///
    /// Private refinement begins require verification by the scheduler.
    pub fn resume_effect(&mut self, result: Result<Value, RtError>) {
        if let Some(K::Effect) = self.ctl.last() {
            self.ctl.pop();
            let pending = self.pending.take();
            let builtin = pending.as_ref().map(|r| Arc::clone(&r.builtin));
            let result = match pending.as_ref() {
                Some(req)
                    if &*req.builtin == "session.turn"
                        && !self.frame().scope.sees.has(SeesItem::Attachments) =>
                {
                    result.and_then(|answer| {
                        crate::args::hidden_turn_attachments(&self.heap, &answer)
                            .map(|hidden| hidden.unwrap_or(answer))
                            .map_err(|f| fault(&self.p, f, Labels::NONE, req.loc))
                    })
                }
                _ => result,
            };
            let result = match (pending, result) {
                (Some(req), Ok(_)) if &*req.builtin == BEGIN => Err(raise(
                    &self.p,
                    Kind::Invalid,
                    "a refinement begin requires verified host evidence",
                    Labels::NONE,
                    req.loc,
                )),
                (Some(req), Ok(answer)) if &*req.builtin == "declassify" => {
                    self.declassify(&req, &answer)
                }
                // A frame without `secrets` cannot run an effect whose result is labelled.
                (Some(req), Ok(answer)) if self.refuses_secret(&answer) => Err(raise(
                    &self.p,
                    Kind::Denied("sees"),
                    &format!(
                        "`{}` returned a secret into a frame whose `sees` lacks `secrets`",
                        req.builtin
                    ),
                    Labels::NONE,
                    req.loc,
                )),
                // So does a catchable error whose message or data is labelled.
                (Some(req), Err(e))
                    if e.class == ErrClass::Catchable && self.refuses_secret(&e.value) =>
                {
                    Err(raise(
                        &self.p,
                        Kind::Denied("sees"),
                        &format!(
                            "`{}` failed with a secret in a frame whose `sees` lacks `secrets`",
                            req.builtin
                        ),
                        Labels::NONE,
                        req.loc,
                    ))
                }
                (_, r) => r,
            };
            if let (Ok(v), Some(b)) = (&result, &builtin) {
                self.note_conversation(b, v);
            }
            self.mode = match result {
                Ok(v) => Mode::Ret(v),
                Err(e) => Mode::Unwind(Signal::Raise(e)),
            };
        }
    }

    /// Consumes the verified begin for the parked task. The scheduler has matched the evidence
    /// to this effect key, frame and operation before handing it to the machine.
    pub(crate) fn resume_refinement_begin(&mut self, verified: VerifiedBegin) {
        let pending = self.pending.take();
        if matches!(self.mode, Mode::Done)
            && matches!(self.ctl.as_slice(), [.., K::Task { .. }, K::Effect])
            && pending.as_ref().is_some_and(|req| &*req.builtin == BEGIN)
        {
            self.ctl.pop();
            self.mode = Mode::ResumeTask(Resume::RefinementBegan(Box::new(verified)));
            return;
        }

        if matches!(self.ctl.last(), Some(K::Effect)) {
            self.ctl.pop();
        }
        self.start = None;
        let loc = pending.map_or_else(Loc::default, |req| req.loc);
        self.invalid("a refinement begin resumed out of order", Labels::NONE, loc);
    }

    fn declassify(&self, req: &EffectRequest, answer: &Value) -> Result<Value, RtError> {
        match answer.as_bool() {
            Some(true) => {
                let x = req.args.first().cloned().flatten().unwrap_or_default();
                x.declassified(&self.heap)
                    .map_err(|f| fault(&self.p, f, Labels::NONE, req.loc))
            }
            Some(false) => Err(raise(
                &self.p,
                Kind::Denied("user"),
                "the user did not declassify the value",
                Labels::NONE,
                req.loc,
            )),
            None => Err(raise(
                &self.p,
                Kind::Invalid,
                "a host answered `declassify` with something other than a Bool",
                Labels::NONE,
                req.loc,
            )),
        }
    }

    /// Tells the machine whether the scheduler is replaying a resume prefix.
    pub(crate) fn set_resuming(&mut self, resuming: bool) {
        self.resuming = resuming;
    }

    /// Releases a suspended frame after the scheduler crosses the replay barrier.
    pub fn resume_frame_open(&mut self) {
        if self.resuming {
            return;
        }
        self.mode = match std::mem::replace(&mut self.mode, Mode::Done) {
            Mode::FrameOpen(_, opening) => Mode::OpenFrame(opening),
            mode => mode,
        };
    }

    /// Runs until the next checkpoint, effect, construct or the end.
    pub fn run(&mut self) -> Suspend {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        if let Some((func, given)) = self.start.take() {
            self.enter_as(p, func, given, &[], Loc::default(), FrameKind::Entry);
        }
        // Concurrent branches debit the same ledgers between this machine's slices.
        self.frames.refresh(self.steps);
        loop {
            if let Some(node) = self.fenced.take() {
                return Suspend::Fence(node);
            }
            if self.yield_due
                || (matches!(self.mode, Mode::OpenFrame(_)) && self.cancel.is_cancelled())
            {
                self.yield_due = false;
                if let Some(suspend) = self.checkpoint() {
                    return suspend;
                }
            }
            match std::mem::replace(&mut self.mode, Mode::Done) {
                Mode::Eval(n) => self.eval(p, n),
                Mode::Ret(v) => self.ret(p, v),
                Mode::ResumeTask(input) => self.drive_task(p, input),
                Mode::Unwind(s) => self.unwind(p, s),
                Mode::Fast => self.fast_resume(p),
                Mode::Effect(req) => {
                    self.ctl.push(K::Effect);
                    self.pending = Some(req.clone());
                    return Suspend::Effect(req);
                }
                Mode::Fork(info) => {
                    // A machine waiting for its branches holds no unused credit.
                    self.credit.settle();
                    self.frames.flush(self.steps);
                    return Suspend::Branches(info);
                }
                Mode::Control(req) => {
                    self.frames.flush(self.steps);
                    return Suspend::Control(crate::control::ControlRequest(req));
                }
                Mode::FrameOpen(path, opening) => {
                    self.credit.settle();
                    self.frames.flush(self.steps);
                    self.mode = Mode::FrameOpen(path.clone(), opening);
                    return Suspend::FrameOpen(path);
                }
                Mode::OpenFrame(opening) => self.finish_open_frame(*opening),
                Mode::Wait(w) => {
                    if let Some(suspend) = self.run_wait(w) {
                        return suspend;
                    }
                }
                Mode::Done => {
                    if let Some(suspend) = self.run_done() {
                        return suspend;
                    }
                }
            }
        }
    }

    /// A yield is due: the cancellation check, or the yield itself (`Some`).
    fn checkpoint(&mut self) -> Option<Suspend> {
        self.check_credit();
        if self.cancel.is_cancelled() && !matches!(self.mode, Mode::Done | Mode::Effect(_)) {
            let loc = Loc::default();
            let e = raise(
                &self.p,
                Kind::Cancelled,
                "the evaluation was cancelled",
                Labels::NONE,
                loc,
            );
            self.mode = Mode::Unwind(Signal::Raise(e));
            None
        } else {
            self.frames.flush(self.steps);
            Some(Suspend::Yield)
        }
    }

    /// The machine waits for a built-in running on the pool: its result, a cancellation, or
    /// the wait itself (`Some`).
    fn run_wait(&mut self, w: Box<Waiting>) -> Option<Suspend> {
        match w.job.try_take() {
            Some(Ok(ran)) => {
                let Waiting {
                    builtin,
                    n,
                    pre,
                    loc,
                    ..
                } = *w;
                self.finish_pure(builtin, n, pre, loc, ran, true);
            }
            Some(Err(_)) => {
                self.invalid("a built-in failed on the pool", Labels::NONE, w.loc);
            }
            None if self.cancel.is_cancelled() => {
                // Stop waiting at once. The job runs to its end and keeps its place
                // in the session's cap, its steps and its heap until then.
                let e = raise(
                    &self.p,
                    Kind::Cancelled,
                    "the evaluation was cancelled",
                    Labels::NONE,
                    w.loc,
                );
                self.mode = Mode::Unwind(Signal::Raise(e));
            }
            None => {
                let waiter = w.job.waiter();
                self.mode = Mode::Wait(w);
                return Some(Suspend::Wait(waiter));
            }
        }
        None
    }

    /// The stack is done: the evaluation's outcome, or what an unanswered effect left (`None`
    /// once the machine has more to run).
    fn run_done(&mut self) -> Option<Suspend> {
        if let Some(o) = self.outcome.take() {
            self.check_credit();
            self.credit.settle();
            self.frames.flush(self.steps);
            return Some(Suspend::Done(o));
        }
        // An effect is outstanding and was not answered.
        if let Some(K::Effect) = self.ctl.last() {
            let loc = Loc::default();
            let e = raise(
                &self.p,
                Kind::Unsupported,
                "an effect was not answered",
                Labels::NONE,
                loc,
            );
            self.resume_effect(Err(e));
            return None;
        }
        let e = raise(
            &self.p,
            Kind::Invalid,
            "the evaluation has ended",
            Labels::NONE,
            Loc::default(),
        );
        Some(Suspend::Done(Outcome::Raised(e)))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use ratio_ir::Loc;
    use ratio_names::{
        Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    };

    use super::{
        BEGIN, CancelToken, Limits, Machine, Mode, Outcome, Resume, Suspend, VerifiedBegin,
    };
    use crate::builtins::{Class, Task, TaskStep};
    use crate::commitments::refinement::Snapshot;
    use crate::error::RtError;
    use crate::labels::Labels;
    use crate::machine::Cx;
    use crate::value::Value;

    #[derive(Debug)]
    struct AwaitBegin {
        snapshot: Arc<Snapshot>,
        result: Value,
    }

    impl Task for AwaitBegin {
        fn resume(&mut self, _cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
            let Resume::RefinementBegan(verified) = input else {
                panic!("expected verified begin, got {input:?}");
            };
            assert_eq!(verified.receipt, "begin-receipt");
            assert!(Arc::ptr_eq(&verified.snapshot, &self.snapshot));
            Ok(TaskStep::Done(self.result.clone()))
        }
    }

    fn wait_for_effect(builtin: &str, with_task: bool) -> (Machine, VerifiedBegin) {
        let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
        let mut registry = MemoryRegistry::new();
        let path = RelPath::parse("main.ratio").unwrap();
        registry.set_entry(&package, path.clone());
        registry.add_file(&package, path, b"fn main() -> Int { 0 }".to_vec());
        let builtin_registry = MemoryRegistry::new();
        let loaded = Loader::new(&registry, &builtin_registry)
            .load(&QualifiedName::parse("user:app").unwrap());
        let checked = ratio_check::check(&loaded);
        let prepared = crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap();
        let entry = prepared.find("main.ratio", "main").unwrap();
        let mut machine = Machine::new(
            prepared,
            entry,
            Vec::new(),
            Limits::default(),
            CancelToken::new(),
        )
        .unwrap();

        // Stand in for the task just after it asks for a host operation. Snapshot verification
        // itself is the scheduler's responsibility and is outside this machine test.
        machine.start = None;
        let snapshot = Arc::new(Snapshot {
            fields: BTreeMap::new(),
            visible: BTreeMap::new(),
        });
        let loc = Loc::default();
        if with_task {
            machine.park_task(
                Box::new(AwaitBegin {
                    snapshot: Arc::clone(&snapshot),
                    result: Value::text("parked value").with_labels(Labels::source(2)),
                }),
                Class::Const,
                0,
                loc,
            );
        }
        let request = machine.effect_request(Arc::from(builtin), Vec::new(), 0, loc, None);
        machine.mode = Mode::Effect(request);
        assert!(matches!(machine.run(), Suspend::Effect(req) if &*req.builtin == builtin));
        (
            machine,
            VerifiedBegin {
                receipt: "begin-receipt".to_owned(),
                snapshot,
            },
        )
    }

    #[test]
    fn verified_begin_resumes_its_parked_task() {
        let (mut machine, verified) = wait_for_effect(BEGIN, true);
        machine.resume_refinement_begin(verified);
        let Suspend::Done(Outcome::Returned(value)) = machine.run() else {
            panic!("the task did not return");
        };
        assert_eq!(value.as_text(), Some("parked value"));
        assert_eq!(value.labels(), Labels::source(2));
    }

    #[test]
    fn verified_begin_refuses_the_wrong_effect_or_a_missing_task() {
        for (builtin, with_task) in [("time.now", true), (BEGIN, false)] {
            let (mut machine, verified) = wait_for_effect(builtin, with_task);
            machine.resume_refinement_begin(verified);
            assert!(matches!(machine.run(), Suspend::Done(Outcome::Raised(_))));
        }
    }

    #[test]
    fn verified_begin_cannot_resume_the_same_effect_twice() {
        let (mut machine, verified) = wait_for_effect(BEGIN, true);
        machine.resume_refinement_begin(verified.clone());
        machine.resume_refinement_begin(verified);
        assert!(matches!(machine.run(), Suspend::Done(Outcome::Raised(_))));
    }

    #[test]
    fn raw_begin_receipt_cannot_resume_a_waiting_task() {
        let (mut machine, verified) = wait_for_effect(BEGIN, true);
        machine.resume_effect(Ok(Value::text(&verified.receipt)));
        assert!(matches!(machine.run(), Suspend::Done(Outcome::Raised(_))));
    }
}
