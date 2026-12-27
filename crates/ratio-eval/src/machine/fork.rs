//! Concurrent constructs, timeouts and what the scheduler needs (stage 11a).

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::fold::FoldState;
use super::state::{Branches, Credit, ForkState, HostRef, K, Mode, Signal};
use super::types::{CHECKPOINT, fault};
use crate::builtins::{CallArgs, ReCache};
use crate::error::{Kind, RtError, raise, raise_with};
use crate::fork::{Fence, ForkInfo, ForkKind, Joined, TimeoutScope};
use crate::frame::NodeId as LedgerNode;
use crate::frame::stack::FrameStack;
use crate::host::{FrameOutcome, Host};
use crate::labels::Labels;
use crate::plist::{List, Retired};
use crate::prepare::{NodeId, PKind, Prepared};
use crate::value::{Repr, Value};

/// The control built-ins the scheduler runs instead of a host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Control {
    Par,
    Race,
    ParMap,
    ParMapSettled,
    Timeout,
}

pub(super) fn control(name: &str) -> Option<Control> {
    Some(match name {
        "par" => Control::Par,
        "race" => Control::Race,
        "par_map" => Control::ParMap,
        "par_map_settled" => Control::ParMapSettled,
        "timeout" => Control::Timeout,
        _ => return None,
    })
}

/// A `limit:` argument: at least 1 (`Err` with its labels otherwise).
pub(super) fn branch_limit(v: Option<Value>) -> Result<Option<u32>, Labels> {
    match v {
        None => Ok(None),
        Some(v) if v.is_none() => Ok(None),
        Some(v) => match v.as_int().and_then(|n| u32::try_from(n).ok()) {
            Some(n) if n >= 1 => Ok(Some(n)),
            _ => Err(v.labels),
        },
    }
}

/// Concurrent constructs, timeouts and what the scheduler needs (stage 11a).
impl Machine {
    /// A control built-in: `par([…])`, `race([…])`, `par_map`, `par_map_settled`, `timeout`.
    pub(super) fn fork_call(
        &mut self,
        p: &Prepared,
        node: NodeId,
        c: Control,
        args: &[Option<Value>],
        loc: Loc,
    ) {
        let arg = |i: usize| args.get(i).cloned().flatten();
        match c {
            Control::Timeout => {
                let d = arg(0).unwrap_or_default();
                let Repr::Duration(us) = d.repr else {
                    return self.invalid("`timeout` takes a Duration", d.labels, loc);
                };
                let f = arg(1).unwrap_or_default();
                self.push_timeout(node, us);
                self.invoke(p, &f, CallArgs::none(), &[], loc);
            }
            Control::Par | Control::Race => {
                let fs = arg(0).unwrap_or_default();
                let Some(items) = fs.elements() else {
                    return self.invalid("a list of functions was expected", fs.labels, loc);
                };
                let lim = if c == Control::Par { arg(1) } else { None };
                let lim = match branch_limit(lim) {
                    Ok(l) => l,
                    Err(l) => return self.invalid("`limit` must be at least 1", l, loc),
                };
                if items.is_empty() {
                    if c == Control::Race {
                        return self.invalid("an empty race", fs.labels, loc);
                    }
                    self.mode = Mode::Ret(Value::new_list(List::empty()).with_labels(fs.labels));
                    return;
                }
                let kind = if c == Control::Par {
                    ForkKind::All
                } else {
                    ForkKind::Race
                };
                self.fork(node, kind, Branches::Thunks(items), lim, fs.labels, loc);
            }
            Control::ParMap | Control::ParMapSettled => {
                let xs = arg(0).unwrap_or_default();
                let Some(items) = xs.elements() else {
                    return self.invalid("`par_map` takes a list", xs.labels, loc);
                };
                let f = arg(1).unwrap_or_default();
                let lim = match branch_limit(arg(2)) {
                    Ok(l) => l.or(Some(4)),
                    Err(l) => return self.invalid("`limit` must be at least 1", l, loc),
                };
                // Reading an element adds the list's own labels.
                let own = xs.labels;
                let items: Vec<Value> = items.into_iter().map(|x| x.with_labels(own)).collect();
                if items.is_empty() {
                    self.mode = Mode::Ret(Value::new_list(List::empty()).with_labels(own));
                    return;
                }
                let kind = if c == Control::ParMap {
                    ForkKind::All
                } else {
                    ForkKind::Settled
                };
                self.fork(node, kind, Branches::Map { f, xs: items }, lim, own, loc);
            }
        }
    }

    /// Suspends for the scheduler to run `branches`.
    pub(super) fn fork(
        &mut self,
        node: NodeId,
        kind: ForkKind,
        branches: Branches,
        limit: Option<u32>,
        own: Labels,
        loc: Loc,
    ) {
        if !self.frames.branch_within_bounds() {
            return self.invalid(
                "concurrent constructs nested too deeply for their branch paths to be recorded",
                own,
                loc,
            );
        }
        let count = match &branches {
            Branches::Nodes(xs) => xs.len(),
            Branches::Thunks(fs) => fs.len(),
            Branches::Map { xs, .. } => xs.len(),
        };
        let site = self.p.node(node).site;
        let occurrence = self.frames.next_occ(site);
        let info = ForkInfo {
            kind,
            count: u32::try_from(count).unwrap_or(u32::MAX),
            limit,
            site,
            occurrence,
            frame: self.frames.top().ctx.clone(),
            loc,
        };
        self.ctl.push(K::Join(Box::new(ForkState {
            info: info.clone(),
            node,
            branches,
            own,
            fold: None,
        })));
        self.mode = Mode::Fork(info);
    }

    /// Suspends for the scheduler to run a `par_fold`: `f` over `xs` as branches, and `step`
    /// in a machine of its own ([`Machine::spawn_step`]).
    #[allow(clippy::too_many_arguments, reason = "a fold's parts")]
    pub(super) fn fork_fold(
        &mut self,
        node: NodeId,
        f: Value,
        xs: Vec<Value>,
        limit: Option<u32>,
        own: Labels,
        loc: Loc,
        init: Value,
        step: Value,
        completion: bool,
    ) {
        self.fork(
            node,
            ForkKind::Fold { completion },
            Branches::Map { f, xs },
            limit,
            own,
            loc,
        );
        if let Some(K::Join(fs)) = self.ctl.last_mut() {
            fs.fold = Some(FoldState { step, init });
        }
    }

    /// Branch `idx` of the construct this machine waits for, as a machine of its own: the
    /// same program, heap ledger, frames (with the branch element on its path), locals (which
    /// it may read but not assign) and limits, and its own step count.
    #[must_use]
    pub fn spawn(&self, idx: u32) -> Option<Machine> {
        let Some(K::Join(fs)) = self.ctl.last() else {
            return None;
        };
        let i = idx as usize;
        let frames = self.frames.child(fs.info.site, fs.info.occurrence, idx);
        let mut m = self.spawn_with(frames);
        let loc = fs.info.loc;
        let p: &Prepared = &self.p;
        match &fs.branches {
            Branches::Nodes(xs) => m.mode = Mode::Eval(*xs.get(i)?),
            Branches::Thunks(fs) => m.invoke(p, fs.get(i)?, CallArgs::none(), &[], loc),
            Branches::Map { f, xs } => m.invoke(p, f, CallArgs::one(xs.get(i)?.clone()), &[], loc),
        }
        Some(m)
    }

    /// A machine for a branch (or a fold's step) with these frames.
    pub(super) fn spawn_with(&self, frames: FrameStack) -> Machine {
        Machine {
            p: Arc::clone(&self.p),
            ctl: vec![K::BranchRoot],
            slots: self.env_slots().to_vec(),
            bases: vec![0],
            base: 0,
            mode: Mode::Done,
            resuming: self.resuming,
            consts: self.consts.clone(),
            overlay_pin: self.overlay_pin,
            prompts: Vec::new(),
            heap: self.heap.clone(),
            limits: self.limits,
            steps: 0,
            next_checkpoint: CHECKPOINT,
            depth: self.depth,
            level: self.level + 1,
            yield_due: false,
            cancel: self.cancel.clone(),
            outcome: None,
            pending: None,
            frames,
            pending_override: None,
            site_hint: 0,
            node_hint: 0,
            opening: 0,
            offload: self.offload.clone(),
            credit: Credit::new(self.p.fast_paths()),
            fast_count: 0,
            retired: Retired::default(),
            in_place_count: 0,
            fast_stack: Vec::new(),
            fast_labels: Vec::new(),
            re_cache: ReCache::default(),
            effects: 0,
            host: self.host.clone(),
            fence: self.fence.clone(),
            fenced: None,
            cancel_seen: false,
            next_scope: 1,
            step_cap: None,
            start: None,
            shared: Arc::clone(&self.shared),
            notes: Vec::new(),
            convs: Vec::new(),
            #[cfg(debug_assertions)]
            work_log: Vec::new(),
        }
    }

    /// Answers the construct this machine waits for. `branch_steps` are the steps its
    /// branches were charged (already debited on the ledgers by them).
    pub fn join(&mut self, joined: Joined, branch_steps: u64) {
        let arc = Arc::clone(&self.p);
        let p: &Prepared = &arc;
        self.steps = self.steps.saturating_add(branch_steps);
        self.frames.absorb(self.steps, branch_steps);
        if self.steps >= self.next_checkpoint {
            self.yield_due = true;
            self.next_checkpoint = (self.steps / CHECKPOINT + 1) * CHECKPOINT;
        }
        let Some(K::Join(fs)) = self.ctl.pop() else {
            return self.invalid(
                "no construct waits for its branches",
                Labels::NONE,
                Loc::default(),
            );
        };
        let ForkState {
            info, node, own, ..
        } = *fs;
        let loc = info.loc;
        let result = match joined {
            Joined::Failed(e) => Err(e),
            Joined::Won(v) => Ok(v),
            Joined::Values(vals) => {
                if matches!(self.p.node(node).kind, PKind::Par(_)) {
                    return self.finish(p, node, vals);
                }
                self.branch_list(vals, own, loc)
            }
            Joined::Settled(rs) => {
                let mut items = Vec::with_capacity(rs.len());
                let mut out = Ok(());
                for r in rs {
                    let (ok, v) = match r {
                        Ok(v) => (true, v),
                        Err(e) => (false, e.value),
                    };
                    match crate::builtins::result_variant(&self.p, &self.heap, ok, v, loc) {
                        Ok(v) => items.push(v),
                        Err(e) => {
                            out = Err(e);
                            break;
                        }
                    }
                }
                out.and_then(|()| self.branch_list(items, own, loc))
            }
        };
        match result {
            Ok(v) => self.mode = Mode::Ret(v),
            Err(e) => self.fail(e),
        }
    }

    fn branch_list(&self, vals: Vec<Value>, own: Labels, loc: Loc) -> Result<Value, RtError> {
        List::from_vec(&self.heap, vals)
            .map(|l| Value::new_list(l).with_labels(own))
            .map_err(|f| fault(&self.p, f, own, loc))
    }

    /// Delivers the scheduler's cancellation of this branch (`scope` 0), or of its timeout
    /// scope `scope`, at the point it is suspended: an effect it awaits is answered
    /// `Cancelled`, a construct it waits for is failed with it, and anything else unwinds
    /// with it. `defer` blocks then run, and observe it.
    pub fn cancel_branch(&mut self, scope: u32) {
        if self.outcome.is_some() {
            return;
        }
        if scope == 0 {
            if self.cancel_seen {
                return;
            }
            self.cancel_seen = true;
        }
        let mut e = raise(
            &self.p,
            Kind::Cancelled,
            if scope == 0 {
                "the branch was cancelled"
            } else {
                "the timeout elapsed"
            },
            Labels::NONE,
            Loc::default(),
        );
        e.scope = scope;
        match self.ctl.last() {
            Some(K::Effect) => self.resume_effect(Err(e)),
            Some(K::Join(_)) => self.join(Joined::Failed(e), 0),
            _ => self.mode = Mode::Unwind(Signal::Raise(e)),
        }
    }

    /// The timeout scopes active in this machine, outermost first.
    #[must_use]
    pub fn timeouts(&self) -> Vec<TimeoutScope> {
        self.ctl
            .iter()
            .filter_map(|k| match k {
                K::TimeoutScope { scope, .. } => Some(*scope),
                _ => None,
            })
            .collect()
    }

    /// The effects made so far.
    #[must_use]
    pub fn effects(&self) -> u64 {
        self.effects
    }

    /// The top frame's branch path (`c12#0.b2/c30#1.b0`; empty outside concurrent branches).
    #[must_use]
    pub fn branch_path(&self) -> String {
        self.frames.branch_path()
    }

    /// The session's frame's ledger node (the turn's).
    pub(crate) fn session_node(&self) -> LedgerNode {
        self.frames.session_node()
    }

    /// The path of the open frame whose ledger node is `node`.
    pub(crate) fn path_of(&self, node: LedgerNode) -> Option<Arc<str>> {
        self.frames.path_of(node)
    }

    /// The ledger nodes of the frames open in this machine.
    pub(crate) fn open_nodes(&self) -> Vec<LedgerNode> {
        self.frames.nodes()
    }

    /// In replay: the branch stops at `steps`, its recorded total, with `Budget { which:
    /// steps }` if it would pass it (chapter 01: a replay raises at the recorded steps
    /// exhaustion, whatever its siblings spent meanwhile; a branch that completed never
    /// reaches its cap).
    pub(crate) fn cap_steps(&mut self, steps: u64) {
        self.step_cap = Some(steps);
    }

    /// In replay: each frame opens with the room the recording had (`rooms`, by its path).
    pub(crate) fn set_rooms(&mut self, rooms: crate::frame::stack::Rooms) {
        self.frames.set_rooms(rooms);
    }

    /// Frames open and close through `host` (the scheduler's guarded host), which checks
    /// each against its own record of the parent.
    pub(crate) fn set_host(&mut self, host: Arc<dyn Host>) {
        self.host = Some(HostRef(host));
    }

    /// The outstanding drains a frame close must wait for.
    pub(crate) fn set_fence(&mut self, fence: Arc<Fence>) {
        self.fence = Some(fence);
    }

    fn push_timeout(&mut self, node: NodeId, micros: i64) {
        let id = self.next_scope;
        self.next_scope = self.next_scope.saturating_add(1);
        self.ctl.push(K::TimeoutScope {
            node,
            scope: TimeoutScope {
                id,
                micros: micros.max(0),
                frame: self.frames.top().ctx.node,
            },
        });
    }

    pub(super) fn enter_timeout(&mut self, p: &Prepared, node: NodeId, d: &Value) {
        let pn = p.node(node);
        let (Repr::Duration(us), PKind::Timeout(_, body, _)) = (&d.repr, &pn.kind) else {
            return self.invalid("`with timeout` takes a Duration", d.labels, pn.loc);
        };
        self.push_timeout(node, *us);
        self.mode = Mode::Eval(*body);
    }

    /// A timeout scope was fired: its `else` block, or `Timeout`.
    pub(super) fn timed_out(&mut self, p: &Prepared, node: NodeId) {
        let pn = p.node(node);
        if let PKind::Timeout(_, _, Some(e)) = pn.kind {
            self.mode = Mode::Eval(e);
            return;
        }
        let e = raise(
            p,
            Kind::Timeout,
            "the timeout elapsed",
            Labels::NONE,
            pn.loc,
        );
        self.fail(e);
    }

    /// Whether the fence holds the top frame's close (it owns outstanding drains); `run`
    /// then reports [`Suspend::Fence`].
    pub(super) fn fence_holds(&mut self) -> bool {
        let node = self.frames.top().ctx.node;
        if self.fence.as_ref().is_some_and(|f| f.holds(node)) {
            self.fenced = Some(node);
            return true;
        }
        false
    }

    /// Closes the top frame, telling the host.
    pub(super) fn close_top(&mut self, outcome: FrameOutcome) {
        if let Some(HostRef(h)) = &self.host {
            h.close_frame(&self.frames.top().ctx, outcome);
        }
        let path = Arc::clone(&self.frames.top().ctx.path);
        if self.frames.close(self.steps).is_some() {
            self.notes.push(crate::control::Note::FrameClosed(path));
        }
    }

    /// The error a host's answer raises.
    pub(crate) fn host_error(&self, e: crate::host::HostError, loc: Loc) -> RtError {
        use crate::host::HostError as H;
        let p = &self.p;
        match e {
            H::Denied { by, message } => {
                raise(p, Kind::Denied(by.name()), &message, Labels::NONE, loc)
            }
            H::ToolFailed { message, data } => raise_with(
                p,
                Kind::ToolFailed,
                Value::text(&message.value).with_labels(message.labels),
                Some(data),
                loc,
            ),
            H::ModelFailed { message } => raise_with(
                p,
                Kind::ModelFailed,
                Value::text(&message.value).with_labels(message.labels),
                None,
                loc,
            ),
            H::Timeout { message } => raise(p, Kind::Timeout, &message, Labels::NONE, loc),
            H::NotFound { message } => raise(p, Kind::NotFound, &message, Labels::NONE, loc),
            H::Unsupported { message } => raise(p, Kind::Unsupported, &message, Labels::NONE, loc),
            H::Invalid { message } => raise(p, Kind::Invalid, &message, Labels::NONE, loc),
            H::RateLimited { message } => raise(p, Kind::RateLimited, &message, Labels::NONE, loc),
            H::Cancelled(o) => raise(
                p,
                Kind::Cancelled,
                &format!("the call was cancelled ({})", o.name()),
                Labels::NONE,
                loc,
            ),
        }
    }

    /// `Budget { which }` for a refusal by `node`'s ledger: catchable once it leaves the frame
    /// whose cap it was.
    pub(crate) fn budget_error(
        &self,
        which: crate::frame::BudgetKind,
        node: LedgerNode,
        loc: Loc,
    ) -> RtError {
        self.scoped_budget_error(which.name(), node, loc)
    }

    pub(crate) fn scoped_budget_error(
        &self,
        which: &'static str,
        node: LedgerNode,
        loc: Loc,
    ) -> RtError {
        let mut e = raise(
            &self.p,
            Kind::Budget(which),
            &format!("the `{which}` budget ran out"),
            Labels::NONE,
            loc,
        );
        e.scope = self.frames.index_of(node);
        e
    }

    /// A `Replay` divergence (never catchable).
    pub(crate) fn replay_error(&self, message: &str, loc: Loc) -> RtError {
        raise(&self.p, Kind::Replay, message, Labels::NONE, loc)
    }
}
