//! `model.stream(p, on_text, until, opts)` (chapter 06, `model`): one streamed model call.
//!
//! The task opens the stream (an effect admitted like any model call), then, for each delta,
//! calls `on_text(delta)` and, when given, `until(delta, text so far)`; when `until` holds it
//! cancels the request and returns the text so far with `stopped: until`. The scheduler keeps
//! the stream open between deltas and tapes it whole when it closes (`driver::stream`), so a
//! replay delivers the same deltas and the callbacks run as they did.
//!
//! The text so far is rebuilt for each `until` call, charged for its length (a proposed
//! erratum: chapter 06 asks for an O(1) prefix view of one shared buffer, which needs a text
//! representation this interpreter does not have yet).

use std::sync::Arc;

use super::ask::Ctx;
use super::util::{self, arg, rec, unit};
use super::{CallKind, Effect, ModelSpec};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::{Kind, RtError, raise};
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::steps_for;
use crate::value::{Str, Value};

/// Builds the task.
///
/// # Errors
///
/// A prompt that does not render, or a secret in a frame without `secrets`.
pub(crate) fn start(c: Ctx, _heap: &Heap) -> Result<Box<dyn Task>, RtError> {
    let p = arg(&c, "p").unwrap_or_default();
    let labels = util::args_labels(&c.args);
    let (rendered, work) =
        crate::prompt::render::render(&c.p, &p).map_err(|e| util::render_error(&c, e, labels))?;
    let labels = labels | rendered.labels();
    if !c.secrets && !labels.is_empty() {
        return Err(raise(
            &c.p,
            Kind::Denied("sees"),
            "`model.stream` would send a secret from a frame whose `sees` lacks `secrets`",
            Labels::NONE,
            c.loc,
        ));
    }
    Ok(Box::new(StreamTask {
        on_text: arg(&c, "on_text").unwrap_or_default(),
        until: arg(&c, "until").filter(|u| !u.is_none()),
        c,
        rendered: Some(rendered),
        work,
        labels,
        text: String::new(),
        st: St::Begin,
        delta: Value::unit(),
    }))
}

#[derive(Debug, PartialEq, Eq)]
enum St {
    Begin,
    Charged,
    /// Waiting for the next item.
    Item,
    /// `on_text` runs.
    OnText,
    /// The text so far is being charged before `until` sees it.
    SoFar,
    /// `until` runs.
    Until,
    /// The cancellation is acknowledged with the end.
    Cancelling,
    Over,
}

#[derive(Debug)]
struct StreamTask {
    c: Ctx,
    on_text: Value,
    until: Option<Value>,
    rendered: Option<crate::prompt::Rendered>,
    work: u64,
    labels: Labels,
    text: String,
    st: St,
    delta: Value,
}

impl StreamTask {
    fn control(&mut self, kind: CallKind, st: St) -> TaskStep {
        self.st = st;
        TaskStep::Model(Box::new(Effect {
            builtin: Arc::clone(&self.c.builtin),
            args: self.c.args.clone(),
            site: self.c.site,
            spec: Arc::new(ModelSpec::control(kind)),
        }))
    }

    fn done(&mut self, cx: &mut Cx<'_>, stopped: &str) -> Result<TaskStep, RtError> {
        self.st = St::Over;
        let fault = |f| util::fault(&self.c, f, self.labels);
        let text = Str::new(cx.heap, std::mem::take(&mut self.text)).map_err(fault)?;
        let r = rec(
            cx.heap,
            vec![
                ("text", Value::from_str(text).with_labels(self.labels)),
                ("stopped", unit(cx.p, "StreamStop", stopped).map_err(fault)?),
            ],
        )
        .map_err(fault)?;
        Ok(TaskStep::Done(r.with_labels(self.labels)))
    }

    fn after_on_text(&mut self) -> TaskStep {
        if self.until.is_some() {
            self.st = St::SoFar;
            return TaskStep::Charge(steps_for(self.text.len() as u64));
        }
        self.control(CallKind::StreamNext, St::Item)
    }

    /// The request is paid for: asks the host for the stream.
    fn start_model(&mut self, cx: &mut Cx<'_>) -> Result<TaskStep, RtError> {
        let rendered = self.rendered.take().unwrap_or_default();
        let charge = cx
            .heap
            .alloc(rendered.len() as u64)
            .map_err(|_| util::fault(&self.c, crate::value::Fault::Heap, self.labels))?;
        let spec = ModelSpec {
            rendered: Arc::new(rendered),
            schema: None,
            require_schema: false,
            attempt: 0,
            temperature: None,
            logprobs: false,
            raw: false,
            kind: CallKind::Stream,
            cap: None,
            rated: false,
            once: false,
            charge: Some(charge),
        };
        self.st = St::Item;
        Ok(TaskStep::Model(Box::new(Effect {
            builtin: Arc::clone(&self.c.builtin),
            args: self.c.args.clone(),
            site: self.c.site,
            spec: Arc::new(spec),
        })))
    }

    /// The next item of the stream: a text delta for `on_text`, or the end.
    fn item(&mut self, cx: &mut Cx<'_>, item: &Value) -> Result<TaskStep, RtError> {
        self.labels |= item.quick();
        let Some(d) = item.as_text() else {
            let finish = item
                .field("end")
                .and_then(|e| e.as_text().map(str::to_owned))
                .unwrap_or_default();
            let stopped = if finish == "max_tokens" {
                "max_tokens"
            } else {
                "done"
            };
            return self.done(cx, stopped);
        };
        self.text.push_str(d);
        if self.text.len() > crate::value::MAX_STR_BYTES {
            return Err(raise(
                &self.c.p,
                Kind::ModelFailed,
                "the streamed text is longer than 16 MiB",
                self.labels,
                self.c.loc,
            ));
        }
        let delta = Value::text(d).with_labels(self.labels);
        self.delta = delta.clone();
        self.st = St::OnText;
        Ok(TaskStep::Call(self.on_text.clone(), vec![delta]))
    }
}

impl Task for StreamTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, St::Over);
        match (st, input) {
            (St::Begin, Resume::Start) => {
                self.st = St::Charged;
                Ok(TaskStep::Charge(steps_for(self.work)))
            }
            (St::Charged, Resume::Charged) => self.start_model(cx),
            (St::Item, Resume::Value(item)) => self.item(cx, &item),
            (St::OnText, Resume::Value(_)) => Ok(self.after_on_text()),
            (St::SoFar, Resume::Charged) => {
                let so_far = Str::new(cx.heap, self.text.clone())
                    .map_err(|_| util::fault(&self.c, crate::value::Fault::Heap, self.labels))?;
                let so_far = Value::from_str(so_far).with_labels(self.labels);
                self.st = St::Until;
                let u = self.until.clone().unwrap_or_default();
                Ok(TaskStep::Call(u, vec![self.delta.clone(), so_far]))
            }
            (St::Until, Resume::Value(stop)) => {
                // The answer decides how much text comes back and why the stream stopped: its
                // labels join the result's, whichever way it went.
                self.labels |= stop.quick();
                if stop.as_bool() == Some(true) {
                    return Ok(self.control(CallKind::StreamCancel, St::Cancelling));
                }
                Ok(self.control(CallKind::StreamNext, St::Item))
            }
            (St::Cancelling, Resume::Value(end)) => {
                self.labels |= end.quick();
                self.done(cx, "until")
            }
            (_, Resume::Raised(mut e)) => {
                e.value = e.value.with_labels(self.labels);
                Err(e)
            }
            _ => Err(util::invalid(
                &self.c,
                "a stream resumed out of order",
                self.labels,
            )),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use ratio_names::{
        Loader, MemoryRegistry, PackageId, PackageName, QualifiedName, RelPath, Source,
    };

    use crate::CancelToken;
    use crate::prepare::Prepared;

    fn prepared() -> Arc<Prepared> {
        let package = PackageId::new(Source::User, PackageName::parse("app").unwrap());
        let mut registry = MemoryRegistry::new();
        let rel = RelPath::parse("main.ratio").unwrap();
        registry.set_entry(&package, rel.clone());
        registry.add_file(&package, rel, b"fn main() -> Int { 1 }\n".to_vec());
        let builtin = MemoryRegistry::new();
        let loaded =
            Loader::new(&registry, &builtin).load(&QualifiedName::parse("user:app").unwrap());
        let checked = ratio_check::check(&loaded);
        assert!(checked.is_clean(), "{:?}", checked.diagnostics);
        crate::prepare(&ratio_ir::lower(&loaded, &checked).unwrap()).unwrap()
    }

    /// An `until` answer's labels reach the result, whether it stops the stream or not.
    #[test]
    fn the_until_answer_labels_the_result() {
        let p = prepared();
        let secret = Labels::source(1);
        for stop in [true, false] {
            let mut task = StreamTask {
                c: Ctx {
                    p: Arc::clone(&p),
                    builtin: Arc::from("model.stream"),
                    args: Vec::new(),
                    type_args: Vec::new(),
                    site: 0,
                    node: 0,
                    loc: ratio_ir::Loc::default(),
                    secrets: true,
                },
                on_text: Value::unit(),
                until: Some(Value::unit()),
                rendered: None,
                work: 0,
                labels: Labels::NONE,
                text: "1 ".to_owned(),
                st: St::Until,
                delta: Value::unit(),
            };
            let heap = Heap::unmetered();
            let cancel = CancelToken::new();
            let mut cx = Cx {
                p: &p,
                heap: &heap,
                loc: ratio_ir::Loc::default(),
                type_args: &[],
                cancel: &cancel,
                debit: 0,
                regex: None,
                steps_left: u64::MAX,
                work: 0,
            };
            let answer = Value::bool(stop).with_labels(secret);
            task.resume(&mut cx, Resume::Value(answer)).unwrap();
            let end = if stop {
                Value::unit()
            } else {
                Value::record(vec![("end", Value::text("stop"))]).unwrap()
            };
            let TaskStep::Done(r) = task.resume(&mut cx, Resume::Value(end)).unwrap() else {
                panic!("the stream did not end");
            };
            assert!(r.scan().bits() & secret.bits() != 0, "until = {stop}");
        }
    }
}
