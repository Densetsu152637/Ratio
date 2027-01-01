//! Admission of a host call: reservations taken against the ledgers (live) or the recorded
//! decision taken from the tape (replay), and a cascade's `budget` node.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Blocked::{self, Refusal, Wait};
use super::resume_reissue::complete_interrupted_holds;
use super::{
    Scheduler, TaskId, embed_calls, is_compaction, is_safe_point, model_floor, model_max_tokens,
    model_ref, sub_key,
};
use crate::error::{Class as ErrClass, RtError};
use crate::frame::ledger::FloorBlocked;
use crate::frame::{
    Admission, Amounts, BudgetKind, FrameCtx, MIN_REPLY_TOKENS, ModelCall, NodeId, Reservation,
};
use crate::host::bridge::Call;
use crate::host::{EffectKey, Host};
use crate::machine::EffectRequest;
use crate::model::CapNode;
use crate::tape::{Decision, Event, Tape};

/// What every step of one call's admission needs to know.
struct Admit<'a> {
    id: TaskId,
    key: &'a EffectKey,
    frame: &'a FrameCtx,
    /// The cascade whose attempt the call is (a model call under a `budget`), if any.
    cap: Option<&'a CapNode>,
}

impl Admit<'_> {
    /// The key of the `i`th admission the call makes.
    fn sub_key(&self, i: u64) -> String {
        sub_key(self.key, i)
    }
}

/// How many calls a replayed `call` was admitted for; `None` for one the tape never admits.
fn replayed_calls(t: &dyn Tape, key: &str, call: &Call) -> Option<u64> {
    match call {
        // A tape recorded before `context.safe_point` was admitted has no admission for it.
        Call::Op(o) if is_safe_point(o) => t.admission_named(key).map(|_| 1),
        Call::Tool(_, n) => Some(*n),
        Call::Op(o) if matches!(&*o.builtin, "tools.start" | "tools.start_more") => {
            let field = if &*o.builtin == "tools.start" {
                "calls"
            } else {
                "deferred"
            };
            Some(
                o.args
                    .iter()
                    .find(|(name, _)| &**name == field)
                    .and_then(|(_, value)| value.elements())
                    .map_or(0, |items| items.len() as u64),
            )
        }
        Call::Model(_) | Call::Stream(_) | Call::Chat(..) => Some(1),
        Call::Embed(texts, _) => Some(embed_calls(texts.len())),
        Call::Op(o) if is_compaction(o) => Some(1),
        _ => None,
    }
}

/// Admission either permits a call to continue or hands off an open prefix attempt.
pub(super) enum AdmittedReservations {
    Ready(Vec<Reservation>),
    Interrupted(Vec<(String, Reservation)>),
}

impl Scheduler {
    /// Admits a call by reservation (live), or takes the recorded decision (replay). A model
    /// request gets its effective `max_tokens`; a tool call that makes `n` calls
    /// (`dispatch_all`) reserves `n`, recorded under its key and `key~1`, `key~2`, ….
    pub(super) fn admission(
        &self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        call: &mut Call,
        input: u64,
        cap: Option<&CapNode>,
    ) -> Result<AdmittedReservations, Blocked> {
        // Only a model call (`generate`) is a cascade's attempt.
        let cap = cap.filter(|_| matches!(call, Call::Model(_)));
        let a = Admit {
            id,
            key,
            frame,
            cap,
        };
        if let Some(t) = self.tape.as_ref().filter(|t| t.replaying()) {
            return self.admit_replayed(t.as_ref(), &a, call);
        }
        let reservations = match call {
            Call::Tool(_, n) => self.admit_tools(&a, *n),
            Call::Op(o) if matches!(&*o.builtin, "tools.start" | "tools.start_more") => {
                let field = if &*o.builtin == "tools.start" {
                    "calls"
                } else {
                    "deferred"
                };
                let count = o
                    .args
                    .iter()
                    .find(|(name, _)| &**name == field)
                    .and_then(|(_, value)| value.elements())
                    .map_or(0, |items| items.len() as u64);
                self.admit_tools(&a, count)
            }
            // An embedding is ⌈n / 16⌉ model calls (chapter 06, `model.embed`), each admitted
            // for its share of the input and one output token. A compaction (`context.compact`,
            // `model ×1..6`) is admitted for the one model call it always makes, on the
            // default model.
            Call::Embed(..) | Call::Op(_) => self.admit_floor(&a, call, input),
            Call::Model(_) | Call::Stream(_) | Call::Chat(..) => self.admit_model(&a, call, input),
            Call::Approve(_)
            | Call::Count(..)
            | Call::Event(_)
            | Call::Unknown(_)
            | Call::StreamNext
            | Call::StreamCancel => Ok(Vec::new()),
        }?;
        Ok(AdmittedReservations::Ready(reservations))
    }

    // ---- replay: the recorded decisions ----

    fn admit_replayed(
        &self,
        t: &dyn Tape,
        a: &Admit<'_>,
        call: &mut Call,
    ) -> Result<AdmittedReservations, Blocked> {
        let key = a.key.to_string();
        if t.resuming() {
            t.consume_prefix_admission(&key);
        }
        let answered = !t.resuming() || t.prefix_has_entry(&key);
        let refused = t.resuming() && t.prefix_refused(&key);
        let open = t.resuming() && t.prefix_is_open(&key);
        // An absent opening belongs to a live admission after the barrier.
        if let Some(cap) = a.cap
            && cap.name().is_none()
            && (answered || refused || open || t.cap(&key).is_some())
        {
            self.replay_open_cap(t, a, cap).map_err(Refusal)?;
        }
        let Some(n) = replayed_calls(t, &key, call) else {
            return Ok(if open {
                AdmittedReservations::Interrupted(Vec::new())
            } else {
                AdmittedReservations::Ready(Vec::new())
            });
        };
        self.replay_earlier_charges(t, a, open || (!answered && !refused))
            .map_err(Refusal)?;
        if !answered && !refused && !open {
            return Ok(AdmittedReservations::Ready(Vec::new()));
        }
        if open && t.prefix_admitted_count(&key) as u64 > n {
            return Err(Refusal(self.diverged(
                a.id,
                &format!("the tape admits too many reservations for `{key}`"),
                Loc::default(),
            )));
        }
        if open {
            self.replay_open_holds(t, a, call, n)
                .map(AdmittedReservations::Interrupted)
                .map_err(Refusal)
        } else {
            self.replay_holds(t, a, call, n)
                .map(AdmittedReservations::Ready)
        }
    }

    /// Unwinds a recorded cancellation after accounting for an already closed call.
    pub(super) fn deliver_closed_replay_call(&mut self, id: TaskId, request: &EffectRequest) {
        if let Err(error) = self.replay_closed_cancelled_admission(id, request) {
            self.resume(id, Err(error));
            return;
        }
        self.deliver_replay(id);
    }

    fn replay_closed_cancelled_admission(
        &self,
        id: TaskId,
        request: &EffectRequest,
    ) -> Result<(), RtError> {
        let Some(tape) = self.tape.as_ref().filter(|tape| tape.resuming()) else {
            return Ok(());
        };
        let key = request.key();
        let name = key.to_string();
        let outcome = tape.prefix_end_outcome(&name);
        let missing_terminal = if tape.prefix_has_entry(&name) {
            tape.consume_prefix_discarded_answer(request)
                .map_err(|message| self.diverged(id, &message, request.loc))?
        } else {
            None
        };
        let mut call = crate::host::bridge::classify(request);
        tape.consume_prefix_admission(&name);
        if let Some(event) = crate::tape::issue_event(&key, &call) {
            tape.consume_prefix_event(&event);
        }
        tape.check_ended(&key)
            .map_err(|message| self.diverged(id, &message, request.loc))?;
        let cap = request
            .model
            .as_ref()
            .and_then(|spec| spec.cap.as_deref())
            .filter(|_| matches!(call, Call::Model(_)));
        let admission = Admit {
            id,
            key: &key,
            frame: &request.frame,
            cap,
        };
        if let Some(cap) = cap
            && cap.name().is_none()
            && tape.cap(&name).is_some()
        {
            self.replay_open_cap(tape.as_ref(), &admission, cap)?;
        }
        self.replay_earlier_charges(tape.as_ref(), &admission, true)?;
        if let Some(ended) = missing_terminal {
            // The switch appends the terminal event for the already verified answer.
            // The cancelled task never receives the answer and never runs the call again.
            self.record(ended);
        }
        if outcome.as_deref() == Some("interrupted")
            && let Some(count) = replayed_calls(tape.as_ref(), &name, &call)
        {
            // Ended was durable before this cut, but some or all of its completions
            // may have been lost. Settle only those still owed in the switch buffer.
            let reservations =
                self.replay_open_holds(tape.as_ref(), &admission, &mut call, count)?;
            complete_interrupted_holds(&request.frame.ledgers, reservations, |event| {
                self.record(event);
            })
            .map_err(|error| {
                self.diverged(
                    id,
                    &format!("cannot complete the tape's interrupted effect `{name}`: {error:?}"),
                    request.loc,
                )
            })?;
        }
        Ok(())
    }

    fn replay_earlier_charges(
        &self,
        tape: &dyn Tape,
        admission: &Admit<'_>,
        include_latest: bool,
    ) -> Result<(), RtError> {
        let hold_on = admission
            .cap
            .and_then(CapNode::node)
            .unwrap_or(admission.frame.node);
        let ledgers = &admission.frame.ledgers;
        for (key, actual) in tape.replayed_charges(&admission.key.to_string(), include_latest) {
            if actual == Amounts::default() {
                continue;
            }
            let error = || {
                self.diverged(
                    admission.id,
                    &format!("the tape's completed reservation of `{key}` cannot be charged"),
                    Loc::default(),
                )
            };
            let reservation = ledgers.hold(hold_on, actual, None).ok_or_else(error)?;
            ledgers
                .complete(&reservation, actual)
                .map_err(|_| error())?;
        }
        Ok(())
    }

    fn replay_open_holds(
        &self,
        t: &dyn Tape,
        a: &Admit<'_>,
        call: &mut Call,
        n: u64,
    ) -> Result<Vec<(String, Reservation)>, RtError> {
        let hold_on = a.cap.and_then(CapNode::node).unwrap_or(a.frame.node);
        let mut held = Vec::new();
        for index in 0..n {
            let key = a.sub_key(index);
            let reservation = if t.prefix_held(&key) {
                self.replay_hold(t, a, call, hold_on, index).map(Some)
            } else if t.prefix_completed(&key).is_some()
                && matches!(t.admission_named(&key), Some(Decision::Admit(_)))
            {
                // Its charge was already restored. Recover the admission identity and
                // effective max_tokens without recreating its reservation.
                self.replay_admission_max(t, a, call, &key, index)
                    .map(|_| None)
            } else {
                continue;
            };
            match reservation {
                Ok(Some(reservation)) => held.push((key, reservation)),
                Ok(None) => {}
                Err(error) => {
                    for (_, reservation) in held {
                        let _ = a.frame.ledgers.cancel(&reservation);
                    }
                    return Err(error);
                }
            }
        }
        Ok(held)
    }

    fn replay_holds(
        &self,
        t: &dyn Tape,
        a: &Admit<'_>,
        call: &mut Call,
        n: u64,
    ) -> Result<Vec<Reservation>, Blocked> {
        // The replay holds what the recording held, and (`complete`) charges what it
        // charged, so its ledgers are the recording's at every point. A cascade's attempt
        // holds on its node (and so its ancestors), as recorded.
        let hold_on = a.cap.and_then(CapNode::node).unwrap_or(a.frame.node);
        (0..n).try_fold(Vec::new(), |mut held, i| {
            match self.replay_hold(t, a, call, hold_on, i) {
                Ok(r) => {
                    held.push(r);
                    Ok(held)
                }
                Err(fail) => {
                    // The calls admitted before it are given back, as recorded.
                    Self::give_back_replayed(t, a, &held);
                    Err(Refusal(fail))
                }
            }
        })
    }

    /// Opens, as recorded, the cascade node the first call of `cap` names.
    fn replay_open_cap(&self, t: &dyn Tape, a: &Admit<'_>, cap: &CapNode) -> Result<(), RtError> {
        let loc = Loc::default();
        let name = a.key.to_string();
        match t.cap(&name) {
            Some((f, caps)) if *f == *a.key.frame && caps == cap.caps() => {
                // Opened under the frame's node as recorded, so the replay's ledgers
                // hold and charge on it as the recording's did.
                let Some(node) = a.frame.ledgers.open(a.frame.node, caps, 1) else {
                    return Err(self.diverged(
                        a.id,
                        &format!("the cascade node `{name}` cannot be opened"),
                        loc,
                    ));
                };
                cap.opened(Arc::from(name), Some((a.frame.ledgers.clone(), node)));
                Ok(())
            }
            _ => Err(self.diverged(
                a.id,
                &format!(
                    "the tape's `cap` event for `{name}` is missing or differs from \
                     the cascade's `budget`"
                ),
                loc,
            )),
        }
    }

    /// The reservation the tape recorded for the `i`th admission of the call, or why this run
    /// does not match it.
    fn replay_hold(
        &self,
        t: &dyn Tape,
        a: &Admit<'_>,
        call: &mut Call,
        hold_on: NodeId,
        i: u64,
    ) -> Result<Reservation, RtError> {
        let key = a.sub_key(i);
        let max = self.replay_admission_max(t, a, call, &key, i)?;
        t.held_named(&key)
            .and_then(|held| a.frame.ledgers.hold(hold_on, held, max))
            .ok_or_else(|| {
                self.diverged(
                    a.id,
                    &format!("the tape's admission of `{key}` cannot be held"),
                    Loc::default(),
                )
            })
    }

    /// Checks the recorded admission and restores its effective max without holding budget.
    fn replay_admission_max(
        &self,
        t: &dyn Tape,
        a: &Admit<'_>,
        call: &mut Call,
        key: &str,
        index: u64,
    ) -> Result<Option<u64>, RtError> {
        let loc = Loc::default();
        // The admission must name the ledgers it holds on (the load checks it too): a
        // cascade's attempt its node, since a tape that admitted it in the frame alone
        // would lift the node's caps; any other call its own frame.
        let node = a.cap.and_then(CapNode::name);
        let own = node.as_deref().unwrap_or(&*a.key.frame);
        let named = t.admitted_in(key);
        match t.admission_named(key) {
            Some(_) if named.as_deref() != Some(own) => Err(self.diverged(
                a.id,
                &if node.is_some() {
                    format!("the tape does not admit `{key}` against its cascade node `{own}`")
                } else {
                    format!("the tape admits `{key}` outside its frame `{own}`")
                },
                loc,
            )),
            Some(Decision::Admit(_)) if index == 0 && self.card_differs(t, key, a.frame, call) => {
                Err(self.diverged(
                    a.id,
                    &format!(
                        "the decoding capabilities of the model card admitted at `{key}` \
                         differ from the tape's"
                    ),
                    loc,
                ))
            }
            Some(Decision::Admit(max)) => {
                if let Some(slot) = model_max_tokens(call) {
                    *slot = max;
                }
                Ok(max)
            }
            Some(Decision::Refuse(which)) => {
                let mut e = self.budget(a.id, which, a.frame.node, loc);
                if let Some(cap) = a.cap
                    && t.cap_refused(key)
                {
                    cap.set_refused();
                    e.class = ErrClass::Catchable;
                }
                Err(e)
            }
            None => {
                Err(self.diverged(a.id, &format!("the tape has no admission for `{key}`"), loc))
            }
        }
    }

    /// Completes, charging nothing more than recorded, what a replay held before a later
    /// admission of the same call failed.
    fn give_back_replayed(t: &dyn Tape, a: &Admit<'_>, held: &[Reservation]) {
        for (j, r) in held.iter().enumerate() {
            let key = a.sub_key(j as u64);
            let missing = t.resuming() && t.prefix_held(&key);
            let charge = if missing {
                // A more recent admission can have no give-back yet even though the
                // same subkey has a completion from the lost attempt.
                Amounts::default()
            } else {
                t.completed_named(&key).unwrap_or_default()
            };
            let _ = a.frame.ledgers.complete(r, charge);
            if missing {
                t.record(Event::Complete {
                    key,
                    actual: Amounts::default().into(),
                });
            }
        }
    }

    /// In replay: whether the card capabilities recorded with a model call's admission
    /// (`structured`, `logprobs`; slice D) differ from what the replaying host resolves now, so a
    /// decision taken from them would not be the recording's. An embedding is not checked.
    pub(super) fn card_differs(
        &self,
        t: &dyn Tape,
        key: &str,
        frame: &FrameCtx,
        call: &Call,
    ) -> bool {
        if !matches!(call, Call::Model(_) | Call::Stream(_) | Call::Chat(..)) {
            return false;
        }
        let Some(recorded) = t.admitted_card(key) else {
            return false;
        };
        match self.host.resolve_model(frame, &model_ref(call)) {
            Ok(live) => {
                live.card.structured != recorded.structured
                    || live.card.logprobs != recorded.logprobs
            }
            Err(_) => true,
        }
    }

    // ---- live: reservations against the ledgers ----

    /// The reservations of a tool call that makes `n` calls, or the refusal that gives back
    /// those already taken.
    fn admit_tools(&self, a: &Admit<'_>, n: u64) -> Result<Vec<Reservation>, Blocked> {
        (0..n).try_fold(Vec::new(), |mut held, i| {
            let k = a.sub_key(i);
            match a.frame.ledgers.admit_tool(a.frame.node) {
                Ok(r) => {
                    self.record(Event::admit_named(&k, &a.key.frame, &r, None));
                    held.push(r);
                    Ok(held)
                }
                Err(r) => {
                    self.record(Event::refuse_named(&k, &a.key.frame, r.which, None));
                    self.release_held(a, &held);
                    Err(Refusal(self.budget(a.id, r.which, r.node, Loc::default())))
                }
            }
        })
    }

    /// Cancels the reservations of a call that could not be admitted whole, each recorded as
    /// completed with nothing used.
    fn release_held(&self, a: &Admit<'_>, held: &[Reservation]) {
        for (j, h) in held.iter().enumerate() {
            let _ = a.frame.ledgers.cancel(h);
            self.record(Event::Complete {
                key: a.sub_key(j as u64),
                actual: Amounts::default().into(),
            });
        }
    }

    /// The reservations of an embedding, a compaction or a safe point (which may compact): one
    /// model call each, for its share of the input and one output token. Any other operation
    /// admits nothing.
    fn admit_floor(
        &self,
        a: &Admit<'_>,
        call: &Call,
        input: u64,
    ) -> Result<Vec<Reservation>, Blocked> {
        let loc = Loc::default();
        let Some((model, calls)) = model_floor(call) else {
            return Ok(Vec::new());
        };
        let name = model.unwrap_or_else(|| crate::host::ModelRef(Arc::from("default")));
        let card = self
            .host
            .resolve_model(a.frame, &name)
            .map_err(|e| Refusal(self.rt(a.id, e, loc)))?
            .card;
        let mc = ModelCall {
            input: input.div_ceil(calls),
            max_tokens: Some(1),
            card,
            min_reply: MIN_REPLY_TOKENS,
        };
        match a.frame.ledgers.admit_floor_batch(a.frame.node, &mc, calls) {
            Ok(held) => {
                for (i, r) in held.iter().enumerate() {
                    let k = a.sub_key(i as u64);
                    self.record(Event::admit_named(&k, &a.key.frame, r, Some(mc)));
                }
                Ok(held)
            }
            Err(failure) => {
                for (i, &(held, max)) in failure.provisional.iter().enumerate() {
                    self.record(Event::Admit {
                        key: a.sub_key(i as u64),
                        frame: a.key.frame.to_string(),
                        held: held.into(),
                        max,
                        model: Some(mc),
                    });
                }
                if let FloorBlocked::Refused(r) = &failure.blocked {
                    let k = a.sub_key(failure.provisional.len() as u64);
                    self.record(Event::refuse_named(&k, &a.key.frame, r.which, Some(mc)));
                }
                for i in 0..failure.provisional.len() {
                    self.record(Event::Complete {
                        key: a.sub_key(i as u64),
                        actual: Amounts::default().into(),
                    });
                }
                Err(match failure.blocked {
                    FloorBlocked::Wait(epoch) => Wait(epoch),
                    FloorBlocked::Refused(r) => Refusal(self.budget(a.id, r.which, r.node, loc)),
                })
            }
        }
    }

    /// The reservation of a model call (`generate`, `stream`, `chat`), against its cascade's
    /// node when it is an attempt of one.
    fn admit_model(
        &self,
        a: &Admit<'_>,
        call: &mut Call,
        input: u64,
    ) -> Result<Vec<Reservation>, Blocked> {
        let loc = Loc::default();
        let frame = a.frame;
        let name = model_ref(call);
        let card = self
            .host
            .resolve_model(frame, &name)
            .map_err(|e| Refusal(self.rt(a.id, e, loc)))?
            .card;
        let max = model_max_tokens(call).and_then(|m| *m);
        let mc = ModelCall {
            input,
            max_tokens: max,
            card,
            min_reply: MIN_REPLY_TOKENS,
        };
        // A cascade's attempt is admitted against its node, named on the tape.
        let (node, named) = match a.cap {
            Some(cap) => {
                let (n, name) = self.open_cap(a.id, a.key, frame, cap).map_err(Refusal)?;
                (n, Some(name))
            }
            None => (frame.node, None),
        };
        let k = a.key.to_string();
        let at = named.as_deref().unwrap_or(&a.key.frame);
        // A cascade's attempt that both its node and the frame (or an ancestor) would
        // refuse is the frame's refusal.
        let admitted = if named.is_some() {
            frame.ledgers.admit_model_within(node, frame.node, &mc)
        } else {
            frame.ledgers.admit_model(node, &mc)
        };
        match admitted {
            Admission::Admitted(r) => {
                if let Some(slot) = model_max_tokens(call) {
                    *slot = r.max_tokens;
                }
                self.record(Event::admit_named(&k, at, &r, Some(mc)));
                Ok(vec![r])
            }
            Admission::Wait { epoch, .. } => Err(Wait(epoch)),
            Admission::Refused(r) => {
                let by_cap = named.is_some() && r.node == node;
                let mut ev = Event::refuse_named(&k, at, r.which, Some(mc));
                if let Event::Refuse { by_cap: b, .. } = &mut ev {
                    *b = by_cap;
                }
                self.record(ev);
                let mut e = self.budget(a.id, r.which, r.node, loc);
                if let Some(cap) = a.cap.filter(|_| by_cap) {
                    cap.set_refused();
                    e.class = ErrClass::Catchable;
                }
                Err(Refusal(e))
            }
        }
    }

    /// A cascade's `budget` node (live): opened under the frame's at its first call, named by
    /// that call's key, and recorded as the tape's `cap` event.
    fn open_cap(
        &self,
        id: TaskId,
        key: &EffectKey,
        frame: &FrameCtx,
        cap: &CapNode,
    ) -> Result<(NodeId, Arc<str>), RtError> {
        if let (Some(name), Some(node)) = (cap.name(), cap.node()) {
            return Ok((node, name));
        }
        let Some(node) = frame.ledgers.open(frame.node, cap.caps(), 1) else {
            return Err(self.budget(id, BudgetKind::ModelCalls, frame.node, Loc::default()));
        };
        let name: Arc<str> = Arc::from(key.to_string());
        self.record(Event::Cap {
            node: name.to_string(),
            frame: key.frame.to_string(),
            caps: cap.caps(),
        });
        cap.opened(Arc::clone(&name), Some((frame.ledgers.clone(), node)));
        Ok((node, name))
    }
}
