//! The scheduler's side of `model.stream` (chapter 06, `model`; stage 12).
//!
//! A stream is **one** model call: admitted once, by reservation, and completed once with
//! what the host reports it used. While it is open, the branch that opened it runs its
//! callbacks between deltas: the opening effect is answered with the first item, and each
//! later item is asked for by a control effect of the branch's (`StreamNext`), or the request
//! is cancelled by one (`StreamCancel`, `until` held). The stream's **tape entry** is written
//! when it closes, under the opening effect's key: every delta with its boundaries, how it
//! ended and what it used, so a replay delivers the same deltas and the callbacks see what they
//! saw live (the replaying host checks that it is stopped where it was).
//!
//! **Bounds.** At most [`MAX_STREAM_DELTAS`] deltas and [`MAX_STREAM_BYTES`] bytes: a host
//! that sends more fails the call (`ModelFailed`), and the request is cancelled and charged as
//! reported. A stream whose branch stops waiting for it (it raised, or was cancelled) is
//! **abandoned**: its token fires, and it is kept until the host ends it (or for the abort
//! grace) so its usage is charged; the turn does not end before.

use std::sync::Arc;
use std::task::{Context, Poll};

use ratio_ir::Loc;

use super::{Scheduler, State, TaskId};
use crate::frame::{Amounts, Ledgers, Reservation};
use crate::host::Host as _;
use crate::host::bridge::Call;
use crate::host::{
    EffectCtx, Finish, HostError, HostFuture, Labelled, MAX_STREAM_BYTES, MAX_STREAM_DELTAS,
    ModelRequest, ModelStream, StreamEnd, StreamItem,
};
use crate::machine::{CancelToken, EffectRequest};
use crate::value::Value;

/// A stream a branch has open.
pub(super) struct OpenStream {
    stream: Box<dyn ModelStream>,
    /// The opening effect (its key names the tape entry).
    req: EffectRequest,
    token: CancelToken,
    ledgers: Ledgers,
    reservations: Vec<Reservation>,
    /// The input its admission counted (a failure without a report is charged it).
    input: u64,
    deltas: Vec<Labelled<String>>,
    bytes: usize,
    /// `until` held: waiting for the host to end the cancelled request.
    cancelling: bool,
    /// The grace a cancelled request has to end.
    bound: Option<HostFuture<()>>,
    /// The bounds were passed: the call fails once the host has ended it.
    overrun: bool,
}

/// What a stream's close answers the branch with.
enum Closed {
    End(StreamEnd),
    Failed(HostError),
}

impl Scheduler {
    /// Opens a stream (live or replayed), once admitted like any model call: the host's
    /// stream.
    pub(super) fn start_stream(
        &mut self,
        id: TaskId,
        req: EffectRequest,
        m: ModelRequest,
        reservations: Vec<Reservation>,
        ecx: EffectCtx,
        input: u64,
    ) {
        // The request's own cancellation token, the one its effect context carries.
        let token = ecx.cancel.clone();
        let frame = req.frame.clone();
        let stream = Arc::clone(&self.host).stream(frame, ecx, m);
        let ledgers = req.frame.ledgers.clone();
        self.tasks[id].stream = Some(Box::new(OpenStream {
            stream,
            req,
            token,
            ledgers,
            reservations,
            input,
            deltas: Vec::new(),
            bytes: 0,
            cancelling: false,
            bound: None,
            overrun: false,
        }));
        self.tasks[id].state = State::Streaming;
    }

    /// A control effect of the open stream (`StreamNext`, `StreamCancel`).
    pub(super) fn stream_control(&mut self, id: TaskId, call: &Call, loc: Loc) {
        let Some(s) = self.tasks[id].stream.as_mut() else {
            let e = self.fatal("a stream control without an open stream");
            let _ = loc;
            self.resume(id, Err(e));
            return;
        };
        if matches!(call, Call::StreamCancel) && !s.cancelling {
            s.token.cancel();
            s.cancelling = true;
            let bound = self.stream_grace();
            if let Some(s) = self.tasks[id].stream.as_mut() {
                s.bound = bound;
            }
        }
        self.tasks[id].state = State::Streaming;
    }

    /// A polled stream that was open a moment ago is gone: fatal, as for a control without one.
    fn stream_lost(&mut self, id: TaskId) {
        let e = self.fatal("a polled stream was not open");
        self.resume(id, Err(e));
    }

    /// Polls the open stream of a task in `State::Streaming`; whether it progressed.
    pub(super) fn poll_stream(&mut self, id: TaskId, cx: &mut Context<'_>) -> bool {
        let Some(s) = self.tasks[id].stream.as_mut() else {
            self.tasks[id].state = State::Ready;
            return true;
        };
        if s.bound
            .as_mut()
            .is_some_and(|b| b.as_mut().poll(cx).is_ready())
        {
            self.stream_overdue(id);
            return true;
        }
        let Poll::Ready(item) = s.stream.poll_next(cx) else {
            return false;
        };
        match item {
            StreamItem::Delta(d) => self.stream_delta(id, &d),
            StreamItem::End(end) => self.stream_ended(id, end),
            StreamItem::Failed(e, usage) => self.stream_failed(id, e, usage),
        }
        true
    }

    /// The cancelled request was not ended within the grace: charged all it held, and taped so
    /// (a replay charges the same).
    fn stream_overdue(&mut self, id: TaskId) {
        let Some(s) = self.tasks[id].stream.take() else {
            return self.stream_lost(id);
        };
        let usage = self.close_held(&s);
        let outcome = if s.overrun {
            Err(overrun())
        } else {
            Ok(Finish::Cancelled)
        };
        self.stream_entry(&s, &outcome, usage);
        let c = match outcome {
            Ok(_) => Closed::End(StreamEnd {
                usage,
                finish: Finish::Cancelled,
            }),
            Err(e) => Closed::Failed(e),
        };
        self.answer_end(id, &s, c);
    }

    /// A delta of the open stream: handed to the branch, or discarded after a cancellation,
    /// or the overrun of the stream's bounds, which cancels it.
    fn stream_delta(&mut self, id: TaskId, d: &Labelled<String>) {
        let Some(s) = self.tasks[id].stream.as_mut() else {
            return self.stream_lost(id);
        };
        if s.cancelling || s.overrun {
            // Deltas after the cancellation are discarded.
            self.tasks[id].state = State::Streaming;
            return;
        }
        s.bytes = s.bytes.saturating_add(d.value.len());
        s.deltas.push(d.clone());
        if s.deltas.len() > MAX_STREAM_DELTAS || s.bytes > MAX_STREAM_BYTES {
            s.deltas.pop();
            s.overrun = true;
            s.token.cancel();
            let bound = self.stream_grace();
            if let Some(s) = self.tasks[id].stream.as_mut() {
                s.bound = bound;
            }
            self.tasks[id].state = State::Streaming;
            return;
        }
        let v = Value::text(&d.value).with_labels(d.labels);
        self.tasks[id].state = State::Ready;
        if let Some(m) = &mut self.tasks[id].machine {
            m.resume_effect(Ok(v));
        }
    }

    /// The open stream ended.
    fn stream_ended(&mut self, id: TaskId, end: StreamEnd) {
        let Some(s) = self.tasks[id].stream.take() else {
            return self.stream_lost(id);
        };
        self.close_stream(&s, end.usage);
        if s.overrun {
            let e = overrun();
            self.stream_entry(&s, &Err(e.clone()), end.usage);
            self.answer_end(id, &s, Closed::Failed(e));
        } else {
            self.stream_entry(&s, &Ok(end.finish), end.usage);
            self.answer_end(id, &s, Closed::End(end));
        }
    }

    /// The open stream failed: charged what the host reports, or the text it delivered.
    fn stream_failed(&mut self, id: TaskId, e: HostError, usage: Option<crate::host::Usage>) {
        let Some(s) = self.tasks[id].stream.take() else {
            return self.stream_lost(id);
        };
        let usage = usage.unwrap_or_else(|| delivered(&s));
        self.close_stream(&s, usage);
        let e = if s.overrun { overrun() } else { e };
        self.stream_entry(&s, &Err(e.clone()), usage);
        self.answer_end(id, &s, Closed::Failed(e));
    }

    /// The abort grace a cancelled stream has to end, or none while replaying: the replayed
    /// stream ends at once with the taped outcome and the taped usage, and a host timer that
    /// fires early must not swap that charge for all the request held.
    fn stream_grace(&self) -> Option<HostFuture<()>> {
        (!self.replaying()).then(|| self.bound_timer(self.abort_grace))
    }

    /// Arm grace for cancellations made while the resume was still replaying.
    pub(super) fn activate_stream_grace(&mut self) {
        for id in 0..self.tasks.len() {
            if self.tasks[id]
                .stream
                .as_ref()
                .is_some_and(|stream| stream.cancelling && stream.bound.is_none())
            {
                let bound = self.stream_grace();
                if let Some(stream) = &mut self.tasks[id].stream {
                    stream.bound = bound;
                }
            }
        }
        for index in 0..self.abandoned.len() {
            if self.abandoned[index].bound.is_none() {
                let bound = self.stream_grace();
                self.abandoned[index].bound = bound;
            }
        }
    }

    /// Completes a closed stream's reservations with what it used.
    fn close_stream(&self, s: &OpenStream, usage: crate::host::Usage) {
        let actual = Amounts {
            tokens: usage.input_tokens.saturating_add(usage.output_tokens),
            cost: usage.cost,
            model_calls: 1,
            ..Amounts::default()
        };
        for (i, r) in s.reservations.iter().enumerate() {
            let a = self.charged(&super::sub_key(&s.req.key(), i as u64), actual);
            let _ = s.ledgers.complete(r, a);
            self.record_complete(&s.req, i, a);
        }
    }

    /// Completes a stream's reservations with all they held (a request not ended within the
    /// grace); what that is as usage, for the tape.
    fn close_held(&self, s: &OpenStream) -> crate::host::Usage {
        let mut usage = crate::host::Usage::default();
        for (i, r) in s.reservations.iter().enumerate() {
            let a = self.charged(&super::sub_key(&s.req.key(), i as u64), r.held);
            let _ = s.ledgers.complete(r, a);
            self.record_complete(&s.req, i, a);
            usage.input_tokens = usage.input_tokens.saturating_add(r.held.tokens);
            usage.cost = usage.cost.saturating_add(r.held.cost);
        }
        usage
    }

    fn record_complete(&self, req: &EffectRequest, i: usize, a: Amounts) {
        self.record(crate::tape::Event::Complete {
            key: super::sub_key(&req.key(), i as u64),
            actual: a.into(),
        });
    }

    /// The stream's tape entry (record mode), or the replay's check that it ended as taped.
    fn stream_entry(
        &mut self,
        s: &OpenStream,
        outcome: &Result<Finish, HostError>,
        charged: crate::host::Usage,
    ) {
        let Some(t) = &self.tape else {
            return;
        };
        // A replay charges what the tape holds, or it diverges.
        if let Err(msg) = t.check_stream_usage(&s.req.key().to_string(), charged) {
            let loc = s.req.loc;
            self.abort = Some(self.diverged(0, &msg, loc));
            return;
        }
        let Ok(v) = stream_record(&s.deltas, outcome, charged) else {
            return;
        };
        if let Err(msg) = t.answered(&s.req, &Ok(v)) {
            let loc = s.req.loc;
            self.abort = Some(self.diverged(0, &msg, loc));
        }
    }

    /// Answers the branch's pending stream effect with the end (a record `{ end, … }`), or the
    /// failure.
    fn answer_end(&mut self, id: TaskId, s: &OpenStream, c: Closed) {
        let loc = s.req.loc;
        let r = match c {
            Closed::End(end) => end_value(end).map_err(|e| self.rt(id, e, loc)),
            Closed::Failed(e) => Err(self.rt(id, e, loc)),
        };
        self.resume(id, r);
    }

    /// Abandons the open stream of a task that stopped waiting for it: its token fires, and it
    /// is kept until the host ends it so its usage is charged.
    pub(super) fn abandon_stream(&mut self, id: TaskId) {
        let Some(s) = self.tasks[id].stream.take() else {
            return;
        };
        s.token.cancel();
        let mut s = *s;
        s.cancelling = true;
        s.bound = self.stream_grace();
        self.abandoned.push(s);
    }

    /// Polls the abandoned streams; whether any ended.
    pub(super) fn poll_abandoned(&mut self, cx: &mut Context<'_>) -> bool {
        let mut progressed = false;
        let mut i = 0;
        while let Some(s) = self.abandoned.get_mut(i) {
            let expired = s
                .bound
                .as_mut()
                .is_some_and(|b| b.as_mut().poll(cx).is_ready());
            let ended = match s.stream.poll_next(cx) {
                Poll::Ready(StreamItem::End(end)) => Some(end.usage),
                Poll::Ready(StreamItem::Failed(_, usage)) => {
                    Some(usage.unwrap_or_else(|| delivered(s)))
                }
                Poll::Ready(StreamItem::Delta(_)) => {
                    cx.waker().wake_by_ref();
                    None
                }
                Poll::Pending => None,
            };
            if ended.is_none() && !expired {
                i += 1;
                continue;
            }
            let s = self.abandoned.swap_remove(i);
            let usage = if let Some(usage) = ended {
                self.close_stream(&s, usage);
                usage
            } else {
                self.close_held(&s)
            };
            // Taped with the deltas its branch saw and what it was charged, so a replay stops
            // it at the same delta and charges the same.
            self.stream_entry(&s, &Ok(Finish::Cancelled), usage);
            progressed = true;
        }
        progressed
    }
}

/// The failure of a stream past its bounds.
fn overrun() -> HostError {
    HostError::ModelFailed {
        message: Labelled::plain(format!(
            "the stream passed {MAX_STREAM_DELTAS} deltas or {MAX_STREAM_BYTES} bytes"
        )),
    }
}

/// What a stream that failed without a report used: the input its admission counted, and the
/// text it delivered, counted as the host would (a token per four bytes).
fn delivered(s: &OpenStream) -> crate::host::Usage {
    crate::host::Usage {
        input_tokens: s.input,
        output_tokens: (s.bytes as u64).div_ceil(4),
        cost: 0,
    }
}

/// The value a closed stream's tape entry holds: `{ deltas, finish, usage: [in, out, cost] }`
/// with the usage it was charged, and for a failed stream `finish: "failed"` with the
/// failure's `message`.
pub(crate) fn stream_record(
    deltas: &[Labelled<String>],
    outcome: &Result<Finish, HostError>,
    usage: crate::host::Usage,
) -> Result<Value, crate::value::Fault> {
    let ds: Vec<Value> = deltas
        .iter()
        .map(|d| Value::text(&d.value).with_labels(d.labels))
        .collect();
    let (finish, message) = match outcome {
        Ok(f) => (f.name(), None),
        Err(e) => {
            let m = match e {
                HostError::ModelFailed { message } => {
                    Value::text(&message.value).with_labels(message.labels)
                }
                other => Value::text(&format!("{other:?}")),
            };
            ("failed", Some(m))
        }
    };
    let usage = Value::list(vec![
        Value::int(i64::try_from(usage.input_tokens).unwrap_or(i64::MAX)),
        Value::int(i64::try_from(usage.output_tokens).unwrap_or(i64::MAX)),
        Value::int(i64::try_from(usage.cost).unwrap_or(i64::MAX)),
    ])?;
    let mut fields = vec![
        ("deltas", Value::list(ds)?),
        ("finish", Value::text(finish)),
        ("usage", usage),
    ];
    if let Some(m) = message {
        fields.push(("message", m));
    }
    Value::record(fields)
}

/// What the machine is answered with at a stream's end: `{ end: "<finish>" }`.
fn end_value(end: StreamEnd) -> Result<Value, HostError> {
    Value::record(vec![("end", Value::text(end.finish.name()))]).map_err(|_| HostError::Invalid {
        message: "the stream's end could not be built".to_owned(),
    })
}

/// A stream's tape entry read back: its deltas, how it ended and the usage it was charged
/// (every field bounded: at most [`MAX_STREAM_DELTAS`] deltas of at most [`MAX_STREAM_BYTES`]
/// in all, a known finish, a failure's message, and three non-negative usage counts).
pub(crate) type Taped = (
    Vec<Labelled<String>>,
    Result<Finish, HostError>,
    crate::host::Usage,
);

pub(crate) fn read_stream_record(v: &Value) -> Result<Taped, String> {
    let bad = |what: &str| format!("a malformed stream entry: {what}");
    let deltas = v
        .field("deltas")
        .and_then(|d| d.elements())
        .ok_or_else(|| bad("no deltas"))?;
    if deltas.len() > MAX_STREAM_DELTAS {
        return Err(bad("too many deltas"));
    }
    let mut out = Vec::with_capacity(deltas.len());
    let mut bytes = 0usize;
    for d in &deltas {
        let t = d.as_text().ok_or_else(|| bad("a delta that is not text"))?;
        bytes = bytes.saturating_add(t.len());
        if bytes > MAX_STREAM_BYTES {
            return Err(bad("too long"));
        }
        out.push(Labelled::new(t.to_owned(), d.quick()));
    }
    let usage = v
        .field("usage")
        .and_then(|u| u.elements())
        .filter(|u| u.len() == 3)
        .ok_or_else(|| bad("no usage"))?;
    let n = |i: usize| {
        usage
            .get(i)
            .and_then(Value::as_int)
            .and_then(|x| u64::try_from(x).ok())
            .ok_or_else(|| bad("a usage count that is not a non-negative integer"))
    };
    let usage = crate::host::Usage {
        input_tokens: n(0)?,
        output_tokens: n(1)?,
        cost: n(2)?,
    };
    let finish = v
        .field("finish")
        .and_then(|f| f.as_text().map(str::to_owned))
        .ok_or_else(|| bad("no finish"))?;
    if finish == "failed" {
        let m = v
            .field("message")
            .ok_or_else(|| bad("a failure without its message"))?;
        let message = Labelled::new(
            m.as_text()
                .ok_or_else(|| bad("a message that is not text"))?
                .to_owned(),
            m.quick(),
        );
        return Ok((out, Err(HostError::ModelFailed { message }), usage));
    }
    let finish = Finish::named(&finish).ok_or_else(|| bad("an unknown finish"))?;
    Ok((out, Ok(finish), usage))
}

/// Whether a suspension may happen while the branch's stream is open: its callbacks may only
/// stream and log (output-only events), and the branch asks for the next item or the
/// cancellation; anything else abandons the stream.
pub(super) fn allowed_while_open(call: &Call) -> bool {
    matches!(call, Call::StreamNext | Call::StreamCancel | Call::Event(_))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(deltas: Vec<Value>, finish: &str, usage: Vec<Value>) -> Value {
        Value::record(vec![
            ("deltas", Value::list(deltas).unwrap()),
            ("finish", Value::text(finish)),
            ("usage", Value::list(usage).unwrap()),
        ])
        .unwrap()
    }

    #[test]
    fn a_taped_stream_is_bounded_and_checked_field_by_field() {
        let ok = rec(
            vec![Value::text("a"), Value::text("b")],
            "cancelled",
            vec![Value::int(1), Value::int(2), Value::int(0)],
        );
        let (d, end, usage) = read_stream_record(&ok).expect("reads");
        assert_eq!(d.len(), 2);
        assert_eq!(end.unwrap(), Finish::Cancelled);
        assert_eq!(usage.output_tokens, 2);
        let usage = || vec![Value::int(0), Value::int(0), Value::int(0)];
        let too_many = rec(
            vec![Value::text("x"); MAX_STREAM_DELTAS + 1],
            "done",
            usage(),
        );
        assert!(read_stream_record(&too_many).is_err());
        let not_text = rec(vec![Value::int(1)], "done", usage());
        assert!(read_stream_record(&not_text).is_err());
        let unknown = rec(Vec::new(), "maybe", usage());
        assert!(read_stream_record(&unknown).is_err());
        let negative = rec(
            Vec::new(),
            "done",
            vec![Value::int(-1), Value::int(0), Value::int(0)],
        );
        assert!(read_stream_record(&negative).is_err());
        let short = rec(Vec::new(), "done", vec![Value::int(0)]);
        assert!(read_stream_record(&short).is_err());
        let failed = rec(Vec::new(), "failed", usage());
        assert!(
            read_stream_record(&failed).is_err(),
            "a failure needs its message"
        );
        // Round trip.
        let deltas = vec![Labelled::plain("p".to_owned())];
        let usage = crate::host::Usage {
            input_tokens: 4,
            output_tokens: 5,
            cost: 6,
        };
        let v = stream_record(&deltas, &Ok(Finish::Done), usage).unwrap();
        let (d, e, u) = read_stream_record(&v).unwrap();
        assert_eq!((d, e.unwrap(), u), (deltas.clone(), Finish::Done, usage));
        // A failure keeps the usage it was charged.
        let failed = HostError::ModelFailed {
            message: Labelled::plain("broke".to_owned()),
        };
        let v = stream_record(&deltas, &Err(failed), usage).unwrap();
        let (_, e, u) = read_stream_record(&v).unwrap();
        assert!(e.is_err());
        assert_eq!(u, usage);
    }
}
