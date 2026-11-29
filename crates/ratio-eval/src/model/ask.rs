//! The task every model-asking built-in runs as: requests, structured replies and repairs.
//!
//! A [`Job`] says what to ask and what to make of the replies; [`ModelTask`] does the rest the
//! same way for every built-in:
//!
//! 1. **Secrecy.** The labels of every argument and every reply accumulate; a request that
//!    holds any in a frame whose `sees` lacks `secrets` is refused (`Denied { by: sees }`)
//!    before it is made, and the result and every error the task raises carry them all.
//! 2. **Charges.** Rendering is charged (its work) before the call; a structured reply is
//!    charged for its parse before it is parsed; the rendered request's heap is held while it is
//!    in flight.
//! 3. **Calls.** Each request is a model effect of its own, with the attempt number.
//! 4. **Structured replies.** The first JSON value in the reply (code fences tolerated; a bare
//!    word for a string schema) is decoded at the job's type and checked by the job; on a
//!    violation the model is asked again with the reply and the violations as data, at most
//!    `repairs` times (each a model call), and then `SchemaMismatch` with the violations.

use std::sync::Arc;

use ratio_ir::Loc;

use super::util::{self, mismatch};
use super::{Effect, Fork, ModelSpec};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::steps_for;
use crate::prepare::{NodeId, Prepared};
use crate::prompt::Rendered;
use crate::value::Value;

/// A call of a built-in, as its task sees it.
#[derive(Clone, Debug)]
pub(crate) struct Ctx {
    pub p: Arc<Prepared>,
    pub builtin: Arc<str>,
    pub args: Vec<Option<Value>>,
    pub type_args: Vec<u32>,
    pub site: u32,
    pub node: NodeId,
    pub loc: Loc,
    /// Whether the frame's `sees` has `secrets`.
    pub secrets: bool,
}

/// How a reply is read.
#[derive(Clone, Debug)]
pub(crate) enum Out {
    /// As untrusted text.
    Text,
    /// As text with token log probabilities (`Unsupported` when the host gives none).
    Tokens,
    /// As a JSON value matching `schema`, decoded at a type or by the job; `bare` accepts a
    /// reply that is not JSON as a JSON string.
    Json {
        schema: String,
        decode: Decode,
        bare: bool,
    },
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Decode {
    /// At this type of the program.
    At(u32),
    /// By [`Job::decode`].
    Custom,
}

/// A request.
#[derive(Clone, Debug)]
pub(crate) struct Req {
    pub rendered: Rendered,
    pub work: u64,
    pub out: Out,
    pub temperature: Option<f64>,
    pub raw: bool,
}

impl Req {
    pub(crate) fn text(rendered: (Rendered, u64)) -> Req {
        Req {
            rendered: rendered.0,
            work: rendered.1,
            out: Out::Text,
            temperature: None,
            raw: false,
        }
    }

    pub(crate) fn json(rendered: (Rendered, u64), schema: String, decode: Decode) -> Req {
        Req {
            rendered: rendered.0,
            work: rendered.1,
            out: Out::Json {
                schema,
                decode,
                bare: false,
            },
            temperature: None,
            raw: false,
        }
    }
}

/// What a job asks for next.
#[derive(Debug)]
pub(crate) enum Next {
    Ask(Req),
    Call(Value, Vec<Value>),
    Fork(Fork),
    Done(Value),
}

/// A reply: its text, and the decoded value (the text for a text reply).
#[derive(Debug)]
pub(crate) struct Reply {
    pub text: Value,
    pub value: Value,
    pub tokens: Option<Value>,
}

/// What a built-in asks, and what it makes of the answers.
pub(crate) trait Job: Send + std::fmt::Debug {
    fn start(&mut self, cx: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError>;
    fn reply(&mut self, cx: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError>;
    /// A callback's result, or a construct's.
    fn called(&mut self, _cx: &mut Cx<'_>, c: &Ctx, _v: Value) -> Result<Next, RtError> {
        Err(util::invalid(
            c,
            "an unexpected callback result",
            Labels::NONE,
        ))
    }
    /// A custom decoding of the reply's JSON.
    fn decode(&self, _cx: &mut Cx<'_>, _c: &Ctx, _j: &Value) -> Result<Value, Vec<String>> {
        Err(vec!["no decoder".to_owned()])
    }
    /// Checks a decoded reply: its violations (repaired like a schema's).
    fn check(&self, _c: &Ctx, _v: &Value) -> Vec<String> {
        Vec::new()
    }
    /// How many repairs a structured request may make.
    fn repairs(&self) -> u32 {
        0
    }
    /// Steps for work the job did itself (comparisons), charged before its result is given.
    fn extra_steps(&self) -> u64 {
        0
    }
}

#[derive(Debug)]
enum St {
    Begin,
    /// The request's rendering is being charged.
    Charging(Req),
    /// The request is in flight.
    Asking(Req),
    /// A structured reply's parse is being charged.
    Parsing(Req, Value),
    /// A callback or construct runs.
    Calling,
    /// The job's own work is being charged before the result is given.
    Finishing(Value),
    Over,
}

/// A model-asking built-in as a task (see the module documentation).
#[derive(Debug)]
pub(crate) struct ModelTask {
    c: Ctx,
    job: Box<dyn Job>,
    labels: Labels,
    st: St,
    /// Model calls made so far (each request's attempt number).
    attempt: u32,
    /// Repairs of the current question so far.
    repaired: u32,
}

impl ModelTask {
    pub(crate) fn new(c: Ctx, job: Box<dyn Job>) -> ModelTask {
        let labels = util::args_labels(&c.args);
        ModelTask {
            c,
            job,
            labels,
            st: St::Begin,
            attempt: 0,
            repaired: 0,
        }
    }

    /// Numbers its first request `attempt` (a sample of several).
    pub(crate) fn set_attempt(&mut self, attempt: u32) {
        self.attempt = attempt;
    }

    fn next(&mut self, n: Next) -> Result<TaskStep, RtError> {
        match n {
            Next::Ask(req) => {
                self.repaired = 0;
                self.ask(req)
            }
            Next::Call(f, args) => {
                self.st = St::Calling;
                Ok(TaskStep::Call(f, args))
            }
            Next::Fork(f) => {
                self.st = St::Calling;
                Ok(TaskStep::Fork(Box::new(f)))
            }
            Next::Done(v) => {
                let extra = self.job.extra_steps();
                if extra > 0 {
                    self.st = St::Finishing(v);
                    return Ok(TaskStep::Charge(extra));
                }
                self.st = St::Over;
                Ok(TaskStep::Done(v.with_labels(self.labels)))
            }
        }
    }

    fn ask(&mut self, req: Req) -> Result<TaskStep, RtError> {
        let labels = self.labels | req.rendered.labels();
        // A secret may not be sent from a frame that may not hold one (its reply would be
        // labelled): refused before anything is sent.
        if !self.c.secrets && !labels.is_empty() {
            return Err(raise(
                &self.c.p,
                Kind::Denied("sees"),
                &format!(
                    "`{}` would send a secret from a frame whose `sees` lacks `secrets`",
                    self.c.builtin
                ),
                Labels::NONE,
                self.c.loc,
            ));
        }
        let steps = steps_for(req.work);
        self.st = St::Charging(req);
        Ok(TaskStep::Charge(steps))
    }

    fn send(&mut self, cx: &mut Cx<'_>, req: Req) -> Result<TaskStep, RtError> {
        let charge = cx
            .heap
            .alloc(req.rendered.len() as u64)
            .map_err(|_| util::fault(&self.c, crate::value::Fault::Heap, self.labels))?;
        let schema = match &req.out {
            Out::Json { schema, .. } => Some(Arc::from(schema.as_str())),
            _ => None,
        };
        let spec = ModelSpec {
            rendered: Arc::new(req.rendered.clone()),
            schema,
            attempt: self.attempt,
            temperature: req.temperature,
            logprobs: matches!(req.out, Out::Tokens),
            raw: req.raw,
            kind: super::CallKind::Generate,
            charge: Some(charge),
        };
        self.attempt = self.attempt.saturating_add(1);
        self.st = St::Asking(req);
        Ok(TaskStep::Model(Box::new(Effect {
            builtin: Arc::clone(&self.c.builtin),
            args: self.c.args.clone(),
            site: self.c.site,
            spec: Arc::new(spec),
        })))
    }

    fn answered(&mut self, cx: &mut Cx<'_>, req: Req, answer: &Value) -> Result<TaskStep, RtError> {
        self.labels |= answer.quick();
        let text = match answer.as_text() {
            Some(_) => answer.clone(),
            None => answer.field("text").unwrap_or_default(),
        }
        .with_labels(self.labels);
        match &req.out {
            Out::Text => {
                let n = self.job.reply(
                    cx,
                    &self.c,
                    Reply {
                        value: text.clone(),
                        text,
                        tokens: None,
                    },
                )?;
                self.next(n)
            }
            Out::Tokens => {
                let Some(tokens) = answer.field("tokens") else {
                    return Err(raise(
                        &self.c.p,
                        Kind::Unsupported,
                        "the model gave no token log probabilities",
                        Labels::NONE,
                        self.c.loc,
                    ));
                };
                let n = self.job.reply(
                    cx,
                    &self.c,
                    Reply {
                        value: text.clone(),
                        text,
                        tokens: Some(tokens.with_labels(self.labels)),
                    },
                )?;
                self.next(n)
            }
            Out::Json { .. } => {
                let len = text.as_text().map_or(0, str::len) as u64;
                self.st = St::Parsing(req, text);
                // The worst case, paid before it runs: the whole reply parsed (and, for a bare
                // reply, quoted and parsed again), then at each candidate position a balanced
                // scan to the end and a parse of what it found.
                Ok(TaskStep::Charge(steps_for(
                    len.saturating_mul(2 * CANDIDATES as u64 + 3),
                )))
            }
        }
    }

    fn parsed(&mut self, cx: &mut Cx<'_>, req: Req, text: Value) -> Result<TaskStep, RtError> {
        let Out::Json { decode, bare, .. } = &req.out else {
            return Err(util::invalid(
                &self.c,
                "not a structured request",
                self.labels,
            ));
        };
        let decoded = match first_json(cx, text.as_text().unwrap_or_default(), *bare, self.labels) {
            Ok(j) => match decode {
                Decode::At(ty) => match crate::json::decode(cx.p, cx.heap, &j, *ty) {
                    Ok(Ok(v)) => Ok(v),
                    Ok(Err(v)) => Err(v),
                    Err(f) => return Err(util::fault(&self.c, f, self.labels)),
                },
                Decode::Custom => self.job.decode(cx, &self.c, &j),
            },
            Err(e) => Err(vec![e]),
        };
        let decoded = decoded.and_then(|v| {
            let problems = self.job.check(&self.c, &v);
            if problems.is_empty() {
                Ok(v)
            } else {
                Err(problems)
            }
        });
        match decoded {
            Ok(v) => {
                let n = self.job.reply(
                    cx,
                    &self.c,
                    Reply {
                        text,
                        value: v.with_labels(self.labels),
                        tokens: None,
                    },
                )?;
                self.next(n)
            }
            Err(violations) if self.repaired < self.job.repairs() => {
                self.repaired += 1;
                let rendered = util::repair(cx.p, &req.rendered, &text, &violations)
                    .map_err(|e| util::render_error(&self.c, e, self.labels))?;
                let mut again = req;
                again.work = rendered.1;
                again.rendered = rendered.0;
                self.ask(again)
            }
            Err(violations) => Err(mismatch(&self.c, &violations, self.labels)),
        }
    }
}

impl Task for ModelTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, St::Over);
        match (st, input) {
            (St::Begin, Resume::Start) => {
                let n = self.job.start(cx, &self.c)?;
                self.next(n)
            }
            (St::Charging(req), Resume::Charged) => self.send(cx, req),
            (St::Asking(req), Resume::Value(v)) => self.answered(cx, req, &v),
            (St::Parsing(req, text), Resume::Charged) => self.parsed(cx, req, text),
            (St::Finishing(v), Resume::Charged) => Ok(TaskStep::Done(v.with_labels(self.labels))),
            (St::Calling, Resume::Value(v)) => {
                self.labels |= v.quick();
                let c = self.c.clone();
                let n = self.job.called(cx, &c, v)?;
                self.next(n)
            }
            // A model call or callback failed: the error carries every label so far.
            (_, Resume::Raised(e)) => {
                let mut e = e;
                e.value = e.value.with_labels(self.labels);
                Err(e)
            }
            _ => Err(util::invalid(
                &self.c,
                "a model task resumed out of order",
                self.labels,
            )),
        }
    }

    fn catches(&self) -> bool {
        true
    }
}

/// The most candidate positions the reply is searched at for its first JSON value.
const CANDIDATES: usize = 32;

/// The first JSON value in a reply: the whole reply (inside a code fence, if it is fenced),
/// else the first bracketed span that parses; with `bare`, a reply that holds none is taken as
/// a JSON string.
pub(crate) fn first_json(
    cx: &mut Cx<'_>,
    text: &str,
    bare: bool,
    labels: Labels,
) -> Result<Value, String> {
    let t = strip_fence(text.trim());
    if let Ok(v) = crate::json::parse(cx.heap, t, labels) {
        return Ok(v);
    }
    let starts = t
        .bytes()
        .enumerate()
        .filter(|(_, b)| matches!(b, b'{' | b'['))
        .map(|(i, _)| i)
        .take(CANDIDATES);
    for start in starts {
        if let Some(end) = balanced(&t.as_bytes()[start..])
            && let Ok(v) = crate::json::parse(cx.heap, &t[start..start + end], labels)
        {
            return Ok(v);
        }
    }
    if bare {
        let mut quoted = String::new();
        crate::json::quote(t, &mut quoted);
        if let Ok(v) = crate::json::parse(cx.heap, &quoted, labels) {
            return Ok(v);
        }
    }
    Err("the reply holds no JSON value".to_owned())
}

fn strip_fence(t: &str) -> &str {
    let Some(rest) = t.strip_prefix("```") else {
        return t;
    };
    let body = rest.split_once('\n').map_or("", |(_, b)| b);
    body.trim_end().strip_suffix("```").unwrap_or(body).trim()
}

/// The length of the bracketed span at the start of `b`, skipping brackets in strings.
fn balanced(b: &[u8]) -> Option<usize> {
    let mut depth = 0usize;
    let (mut in_str, mut escaped) = (false, false);
    for (i, &c) in b.iter().enumerate() {
        if in_str {
            match (escaped, c) {
                (true, _) => escaped = false,
                (false, b'\\') => escaped = true,
                (false, b'"') => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            b'"' => in_str = true,
            b'{' | b'[' => {
                depth += 1;
                if depth > crate::json::MAX_JSON_DEPTH {
                    return None;
                }
            }
            b'}' | b']' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
}
