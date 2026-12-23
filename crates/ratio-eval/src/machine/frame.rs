//! Frames (stage 10): refusal rules, opening a host frame, and `with` blocks.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::{HostRef, K, Mode, Opening, Signal};
use crate::error::{Class as ErrClass, Kind, RtError, raise};
use crate::frame::{FrameKind, FrameOrigin, Request, SeesItem, Settings};
use crate::host::FrameOutcome;
use crate::labels::Labels;
use crate::prepare::{NodeId, PKind, PatId, Prepared};
use crate::value::Value;

/// Configured frame and body, retained while a replay waits for its live phase.
#[derive(Debug)]
pub(super) struct FrameOpening {
    kind: FrameKind,
    config: (Request, Settings),
    name: Arc<str>,
    site: u32,
    loc: Loc,
    origin: FrameOrigin,
    lite: bool,
    body: NodeId,
    inputs: [Option<Value>; 2],
    turn: Option<(PatId, Value)>,
}

impl Machine {
    // ---- frames (stage 10) ----

    /// Whether `v` holds a secret and the current frame's `sees` lacks `secrets`. A clear
    /// summary passes in O(1); a set one falls back to the leaf scan.
    pub(super) fn refuses_secret(&self, v: &Value) -> bool {
        !self.frames.top().ctx.scope.sees.has(SeesItem::Secrets)
            && !v.quick().is_empty()
            && !v.scan().is_empty()
    }

    /// Whether anything a new frame received (its bound parameters, configuration values and
    /// settings) holds a secret its `sees` does not allow.
    fn frame_refuses(&self, values: &[Option<&Value>], settings: bool, params: bool) -> bool {
        if self.frames.top().ctx.scope.sees.has(SeesItem::Secrets) {
            return false;
        }
        let s = &self.frames.top().ctx.settings;
        let from_settings = settings
            && [
                &s.model,
                &s.effort,
                &s.thinking,
                &s.sampling,
                &s.system,
                &s.system_append,
                &s.sections,
                &s.title,
            ]
            .into_iter()
            .flatten()
            .any(|v| self.refuses_secret(v));
        let from_params = params
            && self
                .env_slots()
                .iter()
                .any(|slot| self.refuses_secret(&slot.value));
        from_settings || from_params || values.iter().flatten().any(|v| self.refuses_secret(v))
    }

    pub(super) fn sees_refusal(&self, what: &str) -> RtError {
        raise(
            &self.p,
            Kind::Denied("sees"),
            &format!("{what} into a frame whose `sees` lacks `secrets`"),
            Labels::NONE,
            Loc::default(),
        )
    }

    /// A signal leaving the frame that was `index` (now closed): a `Budget` of that frame's
    /// own becomes catchable by its caller (chapter 03), and a secret the caller may not see
    /// is refused.
    pub(super) fn crossing(&self, s: Signal, index: u32) -> Signal {
        match s {
            Signal::Raise(mut e) => {
                if e.class == ErrClass::Budget && e.scope == index && index > 0 {
                    e.class = ErrClass::Catchable;
                    e.scope = 0;
                }
                if e.class == ErrClass::Catchable && self.refuses_secret(&e.value) {
                    Signal::Raise(self.sees_refusal("an error carrying a secret crossed"))
                } else {
                    Signal::Raise(e)
                }
            }
            Signal::Return(v) if self.refuses_secret(&v) => {
                Signal::Raise(self.sees_refusal("a secret was returned"))
            }
            Signal::Break(v) if self.refuses_secret(&v) => {
                Signal::Raise(self.sees_refusal("a secret was carried out of a block"))
            }
            s => s,
        }
    }

    fn open_frame(&mut self, opening: FrameOpening) {
        if self.resuming
            && let Some(path) = self
                .frames
                .pending_path(opening.kind, &opening.name, opening.site)
        {
            self.mode = Mode::FrameOpen(path, Box::new(opening));
            return;
        }
        self.finish_open_frame(opening);
    }

    pub(super) fn finish_open_frame(&mut self, opening: FrameOpening) {
        let FrameOpening {
            kind,
            config,
            name,
            site,
            loc,
            origin,
            lite,
            body,
            inputs,
            turn,
        } = opening;
        if !self.admit_frame(kind, config, &name, site, loc, (origin, lite)) {
            return;
        }
        if self.frame().scope.sees.has(SeesItem::Attachments)
            && let Some((pat, turn)) = turn
        {
            let p = Arc::clone(&self.p);
            match self.matches(&p, pat, &turn, loc) {
                Ok(true) => {}
                Ok(false) => {
                    self.close_top(FrameOutcome::Raised);
                    return self.invalid(
                        "the turn does not match its parameter",
                        turn.labels(),
                        loc,
                    );
                }
                Err(error) => {
                    self.close_top(FrameOutcome::Raised);
                    return self.fail(error);
                }
            }
        }
        if self.frame_refuses(
            &inputs.each_ref().map(Option::as_ref),
            true,
            kind != FrameKind::Block,
        ) {
            self.close_top(FrameOutcome::Raised);
            let what = if kind == FrameKind::Block {
                "a secret setting or configuration value went"
            } else {
                "a secret argument, setting or configuration value went"
            };
            let e = self.sees_refusal(what);
            self.fail(e);
            return;
        }
        self.ctl.push(K::FrameClose);
        self.mode = Mode::Eval(body);
    }

    /// Admits a frame of `kind` with `request`; a refusal raises in the caller's frame.
    fn admit_frame(
        &mut self,
        kind: FrameKind,
        (request, settings): (Request, Settings),
        name: &Arc<str>,
        site: u32,
        loc: Loc,
        (origin, lite): (crate::frame::FrameOrigin, bool),
    ) -> bool {
        // The meets are charged for the work they do (bounded by the configuration's list
        // limits, chapter 07).
        let work = self.frames.open_work(&request);
        if let Err(e) = self.charge(work, loc) {
            self.fail(e);
            return false;
        }
        let gate = crate::frame::stack::AuthoredGate {
            authored: self.p.is_authored(&origin),
            task_entry: self.p.is_task_entry(&origin),
            lite,
        };
        match self.frames.open(
            self.steps, kind, &request, settings, name, site, loc, origin, gate,
        ) {
            Ok(()) => {
                // An entry with `context: main` whose configuration sets `system` replaces
                // the main conversation's whole system prompt, and one that sets
                // `system_append` adds to the engine's own (the host applies either before
                // the turn's first model call there); with neither the engine keeps its own.
                // `system_append` anywhere else, or beside `system`, is refused (the checker
                // refuses it first, `C0046`; this holds whatever reaches here regardless).
                match self.main_system(kind) {
                    Ok(Some(m)) => self.frames.set_main_system(m),
                    Ok(None) => {}
                    Err(e) => {
                        self.frames.close(self.steps);
                        let e = raise(&self.p, e.0, &e.1, Labels::NONE, loc);
                        self.fail(e);
                        return false;
                    }
                }
                // The host checks the child against its own record of the parent.
                let Some(HostRef(host)) = self.host.clone() else {
                    return true;
                };
                let refused = match self.frames.below_top() {
                    Some(parent) => host.open_frame(parent, &self.frames.top().ctx).err(),
                    None => None,
                };
                let Some(e) = refused else {
                    return true;
                };
                self.frames.close(self.steps);
                let e = self.host_error(e, loc);
                self.fail(e);
                false
            }
            Err(o) => {
                let mut e = if o.refusal.depth {
                    raise(
                        &self.p,
                        Kind::Budget("depth"),
                        &o.refusal.message,
                        Labels::NONE,
                        loc,
                    )
                } else {
                    raise(
                        &self.p,
                        Kind::Denied("attenuation"),
                        &o.refusal.message,
                        Labels::NONE,
                        loc,
                    )
                };
                if o.refusal.depth {
                    e.scope = o.scope;
                }
                self.fail(e);
                false
            }
        }
    }

    /// What the just-opened top frame, of `kind`, does to the main conversation's system
    /// prompt: `system` replaces it and `system_append` adds to it, on an entry's own frame
    /// with `context: main` only. `Err` is the error kind and message to raise.
    fn main_system(
        &self,
        kind: FrameKind,
    ) -> Result<Option<crate::frame::MainSystem>, (Kind<'static>, String)> {
        let top = &self.frames.top().ctx;
        let entry_main =
            kind == FrameKind::Entry && top.scope.context == crate::frame::Context::Main;
        let s = &top.settings;
        // The checker refuses these first (`C0070`); this holds whatever reaches here. A block
        // inherits the policy of the entry it is written in.
        if kind != FrameKind::Block
            && let Some(sections) = &s.sections
        {
            if !entry_main {
                return Err((
                    Kind::Invalid,
                    "a section policy is only for an entry's own frame with `context: main`"
                        .to_owned(),
                ));
            }
            crate::context_policy::read(&self.p, sections).map_err(|m| (Kind::Invalid, m))?;
        }
        // An authored frame that is not a `@task` entry never touches the main system prompt
        // (stage 21; `FrameStack::open` already refuses it `context: main`, so this holds
        // whatever reaches here).
        if (s.system_append.is_some() || (entry_main && s.system.is_some()))
            && self.p.is_authored(&top.origin)
            && !self.p.is_task_entry(&top.origin)
        {
            return Err((
                Kind::Denied("attenuation"),
                "an authored harness that is not a `@task` entry may not set the main \
                 conversation's system prompt"
                    .to_owned(),
            ));
        }
        let (v, append) = match (&s.system, &s.system_append) {
            (_, Some(_)) if !entry_main => {
                return Err((
                    Kind::Invalid,
                    "`system_append` is only for an entry's own frame with `context: main`"
                        .to_owned(),
                ));
            }
            (Some(_), Some(_)) => {
                return Err((
                    Kind::Invalid,
                    "`system` and `system_append` on one frame".to_owned(),
                ));
            }
            (None, Some(v)) => (v, true),
            (Some(v), None) if entry_main => (v, false),
            (_, None) => return Ok(None),
        };
        let text =
            crate::model::main_system(&self.p, v).map_err(|m| (Kind::Denied("secrecy"), m))?;
        Ok(Some(if append {
            crate::frame::MainSystem::Append(text)
        } else {
            crate::frame::MainSystem::Replace(text)
        }))
    }

    /// Reads a configuration value (`None`: nothing configured), or raises `Invalid`.
    pub(super) fn config(&mut self, v: Option<&Value>, loc: Loc) -> Option<(Request, Settings)> {
        let Some(v) = v else {
            return Some((Request::default(), Settings::default()));
        };
        // Reading the lists is paid for before it is done (their length is bounded too).
        if let Err(e) = self.charge(crate::frame::config_work(v), loc) {
            self.fail(e);
            return None;
        }
        match crate::frame::read_config(&self.p, v) {
            Ok(c) => Some(c),
            Err(m) => {
                let e = raise(&self.p, Kind::Invalid, &m, v.labels, loc);
                self.fail(e);
                None
            }
        }
    }

    /// Opens a harness's frame (the declared configuration evaluated, when it has one) and
    /// runs its body.
    pub(super) fn open_harness(&mut self, p: &Prepared, o: &Opening, declared: Option<&Value>) {
        let f = &p.funcs[o.func as usize];
        let Some((req, settings)) = self.config(declared, o.loc) else {
            return;
        };
        let Some((over, over_settings)) = self.config(o.overrides.as_ref(), o.loc) else {
            return;
        };
        let merged = (Request::merge(req, over), over_settings.over(&settings));
        let origin = match (o.kind, p.harness_origin(o.func)) {
            (
                FrameKind::Entry,
                crate::frame::FrameOrigin::Harness {
                    package,
                    entry_hash,
                    key,
                },
            ) => crate::frame::FrameOrigin::Entry {
                package,
                entry_hash,
                key,
            },
            (_, origin) => origin,
        };
        self.open_frame(FrameOpening {
            kind: o.kind,
            config: merged,
            name: Arc::clone(&f.name),
            site: o.site,
            loc: o.loc,
            origin,
            lite: p.is_lite_func(o.func),
            body: f.body,
            inputs: [declared.cloned(), o.overrides.clone()],
            turn: o
                .turn
                .as_ref()
                .zip(f.params.first())
                .map(|(turn, (pat, _))| (*pat, turn.clone())),
        });
    }

    /// Opens a `with` block's frame and runs its body.
    pub(super) fn open_block(&mut self, p: &Prepared, node: NodeId, cfg: &Value) {
        let n = p.node(node);
        let PKind::With(_, body) = n.kind else {
            return self.invalid("a `with` frame on something else", Labels::NONE, n.loc);
        };
        let Some(config) = self.config(Some(cfg), n.loc) else {
            return;
        };
        if config.1.sections.is_some() {
            return self.invalid(
                "a section policy is an entry's own, not a `with` block's",
                cfg.labels(),
                n.loc,
            );
        }
        let hash = p
            .hashes
            .get(n.loc.module as usize)
            .copied()
            .unwrap_or([0; 32]);
        let origin = crate::frame::FrameOrigin::Block {
            site: (hash, n.site),
        };
        self.open_frame(FrameOpening {
            kind: FrameKind::Block,
            config,
            name: Arc::from("with"),
            site: n.site,
            loc: n.loc,
            origin,
            lite: p.is_lite_module(n.loc.module),
            body,
            inputs: [Some(cfg.clone()), None],
            turn: None,
        });
    }
}
