//! The evaluation's stack of open frames: the session's frame at the bottom, then each
//! entry, harness call and `with` block, with the frame paths, ledger nodes and branch paths
//! the machine needs (chapter 01, "The effect tape"; chapter 04).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use ratio_ir::Loc;

use super::config::Settings;
use super::ledger::{Ledgers, NodeId};
use super::scope::{
    BudgetKind, Caps, FrameKind, Refusal, Request, Scope, SeesItem, ToolPat, ToolSet, attenuate,
    check_within, min_cap,
};

/// What the host grants an evaluation: the session's scope, and the name its frame paths
/// start with (`turn` for a `@turn` entry, `task` for a `@task` entry).
#[derive(Clone, Debug)]
pub struct Session {
    pub scope: Scope,
    pub root: Arc<str>,
}

impl Default for Session {
    fn default() -> Self {
        Session {
            scope: Scope::session(),
            root: Arc::from("turn"),
        }
    }
}

/// The frame an effect is made in, as the host receives it with every effect: its path, its
/// scope after attenuation, its ledger node (for admissions) and its settings. A host checks
/// the scope against its own record of the frame, never trusting it to be narrow.
#[derive(Clone, Debug)]
pub struct FrameCtx {
    /// The frame path (`turn/critic@s41#0/c12#0.b2/judge@s30#1`).
    pub path: Arc<str>,
    /// The caller's frame path; `None` for the session's own frame.
    pub parent: Option<Arc<str>>,
    pub kind: FrameKind,
    /// The harness's name (the root name for the session's frame, `with` for a block).
    pub harness: Arc<str>,
    pub scope: Arc<Scope>,
    pub ledgers: Ledgers,
    pub node: NodeId,
    pub settings: Arc<Settings>,
    /// What opened the frame, from the program's IR, for the host to verify against what it
    /// loaded: the kind alone is Ratio's assertion, the origin is checkable.
    pub origin: FrameOrigin,
    /// On an entry's own frame with `context: main` whose configuration sets `system` or
    /// `system_append`: that trusted prompt's rendered text and how the host applies it to the
    /// main conversation's system prompt, before the turn's first model call there (it grants
    /// no authority). `None` everywhere else: the engine keeps its own prompt unchanged.
    pub main_system: Option<MainSystem>,
}

/// How an entry's configuration changes the main conversation's system prompt (chapter 04,
/// `context: main`): the rendered text of a trusted prompt, never labelled or untrusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MainSystem {
    /// From `system`: the host uses this text as the whole system prompt, dropping its own.
    Replace(Arc<str>),
    /// From `system_append`: the host keeps its own assembled prompt (what
    /// `context.system_default` returns) and appends this text after it as a trusted section.
    Append(Arc<str>),
}

impl MainSystem {
    /// The rendered text, whichever way it is applied.
    #[must_use]
    pub fn text(&self) -> &Arc<str> {
        match self {
            MainSystem::Replace(t) | MainSystem::Append(t) => t,
        }
    }

    /// Whether the host appends the text to its own prompt rather than replacing it.
    #[must_use]
    pub fn is_append(&self) -> bool {
        matches!(self, MainSystem::Append(_))
    }
}

/// What opened a frame (consistent with [`FrameCtx::kind`]; the interpreter refuses to open a
/// frame whose origin and kind disagree).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FrameOrigin {
    /// The session's own frame (the host's, never opened through `open_frame`).
    Session,
    /// An entry that is a harness, opening its own frame in the session the host started for
    /// it: `key` (`<module path>::<name>`) of `package`, whose IR hash is `entry_hash`. A host
    /// accepts it only as the entry it started itself, once.
    Entry {
        package: Arc<str>,
        entry_hash: [u8; 32],
        key: Arc<str>,
    },
    /// A `with { … } { … }` block at this site: the IR hash of its package and the node index.
    /// A host refuses a block whose package it never loaded.
    Block { site: ([u8; 32], u32) },
    /// A harness call entering `key` (`<module path>::<name>`) of `package`, whose IR hash is
    /// `entry_hash`. A host refuses a harness it never loaded, by package, hash and key.
    Harness {
        package: Arc<str>,
        entry_hash: [u8; 32],
        key: Arc<str>,
    },
}

impl FrameOrigin {
    /// Whether the origin fits `kind`.
    #[must_use]
    pub fn fits(&self, kind: FrameKind) -> bool {
        matches!(
            (self, kind),
            (
                FrameOrigin::Session | FrameOrigin::Entry { .. },
                FrameKind::Entry
            ) | (FrameOrigin::Block { .. }, FrameKind::Block)
                | (FrameOrigin::Harness { .. }, FrameKind::Harness)
        )
    }
}

/// What the opening frame's harness is, for the authored rules (chapter 07; stage 21): whether
/// its package is authored ([`crate::Prepared::is_authored`], from the package's source) and
/// whether it is a declared `@task` entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct AuthoredGate {
    pub authored: bool,
    pub task_entry: bool,
    /// The harness's (or block's) file is written in the Lite dialect: the frame's tools are
    /// limited to the read tools, whatever it inherits, is passed or imports (R-HL/S10A).
    pub lite: bool,
}

/// The tools a Lite frame may hold: the four read tools (chapter 02, "Dialects"). One list with
/// the checker's `LITE_TOOLS`, which a test compares.
pub const LITE_TOOLS: [&str; 4] = ["read_file", "list_dir", "glob", "grep"];

/// One element of a branch path: `c<construct site>#<occurrence>.b<branch index>`, or for the
/// `step` of a `par_fold`, `c<site>#<occurrence>.fold` (index [`FOLD`]).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct BranchEl {
    site: u32,
    occ: u32,
    idx: u32,
}

/// The branch index of a `par_fold`'s `step` element (`.fold`), after every branch.
pub(crate) const FOLD: u32 = u32::MAX;

/// Who called a harness frame.
#[derive(Clone, Debug)]
pub(crate) struct Caller {
    pub harness: Arc<str>,
    pub loc: Loc,
}

impl AuthoredGate {
    /// A Lite frame holds only the read tools; an authored harness never sees secrets, at
    /// either tier (chapter 07): asking for them
    /// is refused, and inheriting them (an entry, a `fork` frame) drops them. Its blocks and
    /// callees are attenuated from it, so they never regain them.
    fn apply(self, request: &Request, scope: &mut Scope) -> Result<(), Refusal> {
        // A Lite file's frame holds at most the read tools: one meet here covers an inherited
        // set, a set passed in or imported, a call's override and a block. Its callees and
        // blocks are attenuated from it, so they never regain a tool.
        if self.lite {
            let read = ToolSet::of(LITE_TOOLS.iter().map(|t| ToolPat::Name(Arc::from(*t))));
            scope.tools = scope.tools.meet(&read);
        }
        if !self.authored {
            return Ok(());
        }
        if request.sees.set.has(SeesItem::Secrets) {
            return Err(Refusal {
                depth: false,
                dimension: super::scope::Dimension::Sees,
                message: "an authored harness never sees `secrets`".to_owned(),
            });
        }
        scope.sees = scope.sees.without(SeesItem::Secrets);
        // Only a declared `@task` entry may hold its own main conversation: any other
        // authored frame there could replace the main system prompt or append to the
        // user's conversation (the main system prompt and every main-conversation setting
        // come with `context: main`, so refusing it refuses them).
        if scope.context == super::scope::Context::Main && !self.task_entry {
            return Err(Refusal {
                depth: false,
                dimension: super::scope::Dimension::Context,
                message: "an authored harness that is not a `@task` entry may not use the main conversation"
                    .to_owned(),
            });
        }
        Ok(())
    }
}

/// Every setting left out is inherited from the caller, except a harness's title, which
/// defaults to its name (chapter 04), `system_append`, which is only ever the frame's own, and
/// `sections`, which is an entry's own and its blocks'.
fn inherit_settings(kind: FrameKind, settings: Settings, parent: &Settings) -> Settings {
    match kind {
        FrameKind::Entry | FrameKind::Harness => settings.over(&Settings {
            title: None,
            system_append: None,
            sections: None,
            ..parent.clone()
        }),
        FrameKind::Block => settings.over(&Settings {
            system_append: None,
            ..parent.clone()
        }),
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Frame {
    pub ctx: FrameCtx,
    branch: Vec<BranchEl>,
    occ: HashMap<(Vec<BranchEl>, u32), u32>,
    /// This frame's random generator in this branch (chapter 06, `rand`), made at its first
    /// draw: a function of the turn's seed, the frame path and the branch path alone.
    pub rng: Option<crate::rng::BranchRng>,
    /// The frame (an index into the stack) whose `limits.depth` binds; 0 is the turn's.
    depth_scope: u32,
    pub caller: Option<Caller>,
}

impl Frame {
    /// The occurrence the next frame opened at `site` here takes.
    fn peek_occ(&self, site: u32) -> u32 {
        self.occ
            .get(&(self.branch.clone(), site))
            .copied()
            .unwrap_or(0)
    }

    fn next_occ(&mut self, site: u32) -> u32 {
        let n = self.occ.entry((self.branch.clone(), site)).or_insert(0);
        let occ = *n;
        *n = n.saturating_add(1);
        occ
    }

    fn branch_prefix(&self) -> String {
        let mut out = String::new();
        for b in &self.branch {
            if b.idx == FOLD {
                let _ = write!(out, "c{}#{}.fold/", b.site, b.occ);
            } else {
                let _ = write!(out, "c{}#{}.b{}/", b.site, b.occ, b.idx);
            }
        }
        out
    }
}

/// A frame could not open: the refusal, and the frame whose limit it was (0: the turn's).
#[derive(Debug)]
pub(crate) struct OpenError {
    pub refusal: Refusal,
    pub scope: u32,
}

/// In replay, the room each frame opens with, by its path ([`crate::tape::Tape::frame_room`]):
/// the room the recording's ledgers had, whatever order the replay resolved its siblings in.
#[derive(Clone)]
pub(crate) struct Rooms(pub Arc<RoomOf>);

/// The room a frame of this path opens with, if the tape has it.
pub(crate) type RoomOf = dyn Fn(&str) -> Option<Caps> + Send + Sync;

impl std::fmt::Debug for Rooms {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rooms")
    }
}

#[derive(Clone, Debug)]
pub(crate) struct FrameStack {
    frames: Vec<Frame>,
    ledgers: Ledgers,
    /// In replay, where a frame's room comes from (live: its parent's ledgers).
    rooms: Option<Rooms>,
    /// The machine's step count already debited on the ledgers.
    flushed: u64,
    /// The absolute step count the top frame may reach, and the frame whose cap that is.
    pub step_limit: u64,
    pub step_scope: u32,
}

impl FrameStack {
    /// In replay: each frame opens with the room `rooms` gives for its path.
    pub(crate) fn set_rooms(&mut self, rooms: Rooms) {
        self.rooms = Some(rooms);
    }

    /// The session's frame, with the run's step limit as its `steps` cap.
    pub(crate) fn new(session: &Session, steps: u64) -> FrameStack {
        let mut scope = session.scope.clone();
        scope.budget.steps = min_cap(scope.budget.steps, Some(steps));
        let (ledgers, node) = Ledgers::new(scope.budget, scope.width);
        let ctx = FrameCtx {
            path: Arc::clone(&session.root),
            parent: None,
            kind: FrameKind::Entry,
            harness: Arc::clone(&session.root),
            scope: Arc::new(scope),
            ledgers: ledgers.clone(),
            node,
            settings: Arc::new(Settings::default()),
            origin: FrameOrigin::Session,
            main_system: None,
        };
        let mut s = FrameStack {
            frames: vec![Frame {
                ctx,
                branch: Vec::new(),
                occ: HashMap::new(),
                rng: None,
                depth_scope: 0,
                caller: None,
            }],
            ledgers,
            rooms: None,
            flushed: 0,
            step_limit: 0,
            step_scope: 0,
        };
        s.limits(0);
        s
    }

    pub(crate) fn top(&self) -> &Frame {
        // The session's frame is never popped.
        &self.frames[self.frames.len() - 1]
    }

    /// Sets the top frame's main-conversation system prompt (an entry's, stage 12).
    pub(crate) fn set_main_system(&mut self, system: MainSystem) {
        self.top_mut().ctx.main_system = Some(system);
    }

    fn top_mut(&mut self) -> &mut Frame {
        let i = self.frames.len() - 1;
        &mut self.frames[i]
    }

    /// The top frame's index (0: the session's).
    pub(crate) fn index(&self) -> u32 {
        u32::try_from(self.frames.len() - 1).unwrap_or(u32::MAX)
    }

    /// The session's scope (the bottom frame's).
    pub(crate) fn session_scope(&self) -> &Scope {
        &self.frames[0].ctx.scope
    }

    /// Debits the steps charged since the last flush to the top frame's ledgers. The machine
    /// has already kept them within [`FrameStack::step_limit`].
    pub(crate) fn flush(&mut self, steps: u64) {
        let delta = steps.saturating_sub(self.flushed);
        if delta > 0 {
            self.ledgers.record_steps(self.top().ctx.node, delta);
        }
        self.flushed = steps;
    }

    /// Recomputes the top frame's step limit from its ledgers.
    fn limits(&mut self, steps: u64) {
        let node = self.top().ctx.node;
        let room = self.ledgers.remaining(node).steps;
        self.step_limit = room.map_or(u64::MAX, |r| steps.saturating_add(r));
        self.step_scope = self
            .ledgers
            .binding(node, BudgetKind::Steps)
            .and_then(|n| self.frames.iter().position(|f| f.ctx.node == n))
            .and_then(|i| u32::try_from(i).ok())
            .unwrap_or(0);
    }

    /// The comparisons opening a frame with `request` makes over the top frame, every pass
    /// counted (one step each): for tools, each required tool met with the parent's, the
    /// request's own cover filter, the pairwise meet and the cover filter over its result, and
    /// `check_within`; for paths, the request's cover filter, both directions of the meet, the
    /// cover filter over the result and `check_within`; the rules copied and compared; and a
    /// constant for the other dimensions.
    pub(crate) fn open_work(&self, request: &Request) -> u64 {
        let s = &self.top().ctx.scope;
        let n = |x: usize| x as u64;
        let (pt, pp) = (n(s.tools.len()), n(s.paths.len()));
        let (need, rt) = request.tools.as_ref().map_or((0, 0), |t| {
            (n(t.need.len()), n(t.need.len() + t.want.len()))
        });
        let rp = request.paths.as_ref().map_or(0, |p| n(p.len()));
        let rules = n(s.rules.allow.len() + s.rules.ask.len() + s.rules.deny.len())
            .saturating_add(n(request.deny.len() + request.ask.len()));
        let mul = u64::saturating_mul;
        let square = |x: u64| x.saturating_mul(x);
        let (ct, cp) = (rt.saturating_add(pt), rp.saturating_add(pp));
        let tools = [
            mul(need, pt),
            square(rt),
            mul(rt, pt),
            square(ct),
            mul(ct, pt),
        ];
        let paths = [square(rp), mul(2, mul(rp, pp)), square(cp), mul(cp, pp)];
        tools
            .into_iter()
            .chain(paths)
            .fold(mul(3, rules).saturating_add(32), u64::saturating_add)
    }

    /// The ledger node of a frame at `path`: refused when the path would not fit a tape, or the
    /// caller's ledger is closed.
    fn open_node(&mut self, parent: NodeId, scope: &Scope, path: &str) -> Result<NodeId, Refusal> {
        // The path stays within what a tape can hold (`tape::MAX_RUN_PATH_*`).
        if !path_within_bounds(path) {
            return Err(Refusal {
                depth: true,
                dimension: super::scope::Dimension::Depth,
                message: "frames nested too deeply for their path to be recorded".to_owned(),
            });
        }
        self.ledgers
            .open(parent, scope.budget, scope.width)
            .ok_or_else(|| Refusal {
                depth: false,
                dimension: super::scope::Dimension::Budget(BudgetKind::Steps),
                message: "the caller's ledger is closed".to_owned(),
            })
    }

    /// A would-be frame path with no recorded room, computed without taking an occurrence.
    pub(crate) fn pending_path(&self, kind: FrameKind, name: &str, site: u32) -> Option<String> {
        let rooms = self.rooms.as_ref()?;
        let parent = self.top();
        let path = frame_path(
            kind,
            &parent.ctx.path,
            parent,
            name,
            site,
            parent.peek_occ(site),
        );
        (rooms.0)(&path).is_none().then_some(path)
    }

    /// The room a frame opens with: the recording's, in a replay whose tape has it (if not, the
    /// host's check diverges on the frame anyway), else what the parent's ledgers have left.
    fn room_for(&self, kind: FrameKind, name: &Arc<str>, site: u32) -> Caps {
        let parent = self.top();
        self.rooms
            .as_ref()
            .and_then(|r| {
                let occ = parent.peek_occ(site);
                (r.0)(&frame_path(kind, &parent.ctx.path, parent, name, site, occ))
            })
            .unwrap_or_else(|| self.ledgers.remaining(parent.ctx.node))
    }

    /// Opens a frame of `kind` over the top frame with `request`; `site` is the call site
    /// (or the block's) and `name` the harness's.
    #[allow(
        clippy::too_many_arguments,
        reason = "what a frame opens with, each from a different source"
    )]
    pub(crate) fn open(
        &mut self,
        steps: u64,
        kind: FrameKind,
        request: &Request,
        settings: Settings,
        name: &Arc<str>,
        site: u32,
        loc: Loc,
        origin: FrameOrigin,
        gate: AuthoredGate,
    ) -> Result<(), OpenError> {
        if !origin.fits(kind) {
            return Err(OpenError {
                refusal: Refusal {
                    depth: false,
                    dimension: super::scope::Dimension::Tools,
                    message: "a frame whose origin does not fit its kind (an interpreter bug)"
                        .to_owned(),
                },
                scope: 0,
            });
        }
        self.flush(steps);
        let index = u32::try_from(self.frames.len()).unwrap_or(u32::MAX);
        let parent = self.top();
        let room = self.room_for(kind, name, site);
        let parent_scope = Arc::clone(&parent.ctx.scope);
        let depth_scope = parent.depth_scope;
        let refuse = |refusal| OpenError {
            refusal,
            scope: depth_scope,
        };
        let mut scope = attenuate(&parent_scope, &room, request, kind).map_err(refuse)?;
        gate.apply(request, &mut scope).map_err(refuse)?;
        // Defence in depth: what attenuation computed must pass the host's own check.
        if let Err(d) = check_within(&parent_scope, &scope, kind) {
            return Err(refuse(Refusal {
                depth: false,
                dimension: d,
                message: format!("attenuation widened `{}` (an interpreter bug)", d.name()),
            }));
        }
        let depth_scope = match request.depth {
            Some(d) if d < parent_scope.max_depth => index,
            _ => depth_scope,
        };
        let parent_path = Arc::clone(&parent.ctx.path);
        let parent_settings = Arc::clone(&parent.ctx.settings);
        let caller_name = Arc::clone(&parent.ctx.harness);
        let parent_node = parent.ctx.node;
        let top = self.top_mut();
        let occ = if kind == FrameKind::Entry {
            0
        } else {
            top.next_occ(site)
        };
        let path: Arc<str> = Arc::from(frame_path(kind, &parent_path, top, name, site, occ));
        let node = self.open_node(parent_node, &scope, &path).map_err(refuse)?;
        self.ledgers.limit_agents(node, settings.max_agents);
        let settings = inherit_settings(kind, settings, &parent_settings);
        self.frames.push(Frame {
            ctx: FrameCtx {
                path,
                parent: (kind != FrameKind::Entry).then_some(parent_path),
                kind,
                harness: Arc::clone(name),
                scope: Arc::new(scope),
                ledgers: self.ledgers.clone(),
                node,
                settings: Arc::new(settings),
                origin,
                main_system: None,
            },
            branch: Vec::new(),
            occ: HashMap::new(),
            rng: None,
            depth_scope,
            caller: (kind == FrameKind::Harness).then_some(Caller {
                harness: caller_name,
                loc,
            }),
        });
        self.limits(steps);
        Ok(())
    }

    /// Closes the top frame (never the session's) and returns it.
    pub(crate) fn close(&mut self, steps: u64) -> Option<Frame> {
        if self.frames.len() < 2 {
            return None;
        }
        self.flush(steps);
        let f = self.frames.pop()?;
        self.ledgers.close(f.ctx.node);
        self.limits(steps);
        Some(f)
    }

    /// The next occurrence of `site` in the top frame and branch path (an effect, a harness
    /// call or a concurrent construct).
    pub(crate) fn next_occ(&mut self, site: u32) -> u32 {
        self.top_mut().next_occ(site)
    }

    /// The frames of branch `idx` of the construct at `site` (occurrence `occ`) in the top
    /// frame: the same frames, the branch element pushed onto the top frame's branch path,
    /// and its own step count (from 0). The occurrence counts below are not copied: the
    /// branch's paths are its own, so none of them can be counted yet.
    pub(crate) fn child(&self, site: u32, occ: u32, idx: u32) -> FrameStack {
        let mut frames: Vec<Frame> = self
            .frames
            .iter()
            .map(|f| Frame {
                ctx: f.ctx.clone(),
                branch: f.branch.clone(),
                occ: HashMap::new(),
                rng: None,
                depth_scope: f.depth_scope,
                caller: f.caller.clone(),
            })
            .collect();
        if let Some(top) = frames.last_mut() {
            top.branch.push(BranchEl { site, occ, idx });
        }
        let mut s = FrameStack {
            frames,
            ledgers: self.ledgers.clone(),
            rooms: self.rooms.clone(),
            flushed: 0,
            step_limit: 0,
            step_scope: 0,
        };
        s.limits(0);
        s
    }

    /// The top frame's random generator, made from `seed` at its first use.
    pub(crate) fn rng(&mut self, seed: &[u8; 32]) -> &mut crate::rng::BranchRng {
        let path = Arc::clone(&self.top().ctx.path);
        let branch = self.branch_path();
        self.top_mut()
            .rng
            .get_or_insert_with(|| crate::rng::BranchRng::new(seed, &path, &branch))
    }

    /// The frames, bottom first: their kinds and context modes (for the state-write rule).
    pub(crate) fn kinds(&self) -> Vec<(FrameKind, super::scope::Context)> {
        self.frames
            .iter()
            .map(|f| (f.ctx.kind, f.ctx.scope.context))
            .collect()
    }

    /// Debits the steps since the last flush and recomputes the top frame's step limit from
    /// the ledgers (which concurrent branches debit too).
    pub(crate) fn refresh(&mut self, steps: u64) {
        self.flush(steps);
        self.limits(steps);
    }

    /// Adds a finished branch's steps (already debited on the ledgers by the branch).
    pub(crate) fn absorb(&mut self, steps: u64, branch_steps: u64) {
        self.flushed = self.flushed.saturating_add(branch_steps);
        self.limits(steps);
    }

    /// The session's frame's ledger node.
    pub(crate) fn session_node(&self) -> NodeId {
        self.frames[0].ctx.node
    }

    /// The path of the open frame whose ledger node is `node`.
    pub(crate) fn path_of(&self, node: NodeId) -> Option<Arc<str>> {
        self.frames
            .iter()
            .find(|f| f.ctx.node == node)
            .map(|f| Arc::clone(&f.ctx.path))
    }

    /// The ledger nodes of the open frames, bottom first.
    pub(crate) fn nodes(&self) -> Vec<NodeId> {
        self.frames.iter().map(|f| f.ctx.node).collect()
    }

    /// The stack index of the frame whose ledger node is `node` (0: the turn's).
    pub(crate) fn index_of(&self, node: NodeId) -> u32 {
        self.frames
            .iter()
            .position(|f| f.ctx.node == node)
            .and_then(|i| u32::try_from(i).ok())
            .unwrap_or(0)
    }

    /// The frame below the top one (the caller of the top frame), if any.
    /// The origins of every open frame, innermost first.
    pub(crate) fn origins(&self) -> impl Iterator<Item = &FrameOrigin> {
        self.frames.iter().rev().map(|f| &f.ctx.origin)
    }

    pub(crate) fn below_top(&self) -> Option<&FrameCtx> {
        let n = self.frames.len();
        (n >= 2).then(|| &self.frames[n - 2].ctx)
    }

    /// Whether a branch of the top frame's next construct would have a path within the
    /// tape's bounds (its element counted at its longest).
    pub(crate) fn branch_within_bounds(&self) -> bool {
        let top = self.top();
        let bytes = top.ctx.path.len() + top.branch_prefix().len() + 40;
        let segments = top.ctx.path.matches('/').count() + top.branch.len() + 2;
        bytes <= crate::tape::MAX_RUN_PATH_BYTES && segments <= crate::tape::MAX_RUN_PATH_SEGMENTS
    }

    /// The top frame's branch path, rendered (empty outside concurrent constructs).
    pub(crate) fn branch_path(&self) -> String {
        let mut s = self.top().branch_prefix();
        s.pop();
        s
    }
}

/// Whether a frame path is within the run-time bounds a tape can hold.
/// The path of a frame of `kind` opened at `site` (occurrence `occ`) in `top`, whose path
/// is `parent`: an entry runs in its caller's path.
fn frame_path(
    kind: FrameKind,
    parent: &str,
    top: &Frame,
    name: &str,
    site: u32,
    occ: u32,
) -> String {
    if kind == FrameKind::Entry {
        parent.to_owned()
    } else {
        format!("{parent}/{}{name}@s{site}#{occ}", top.branch_prefix())
    }
}

fn path_within_bounds(path: &str) -> bool {
    path.len() <= crate::tape::MAX_RUN_PATH_BYTES
        && path.matches('/').count() < crate::tape::MAX_RUN_PATH_SEGMENTS
}
