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
//! 5. **Log probabilities** (slice R). A request with [`Req::logprobs`] asks
//!    for them on a structured reply too; the reply's tokens are kept on it, with the raw byte
//!    range of a top-level string's contents ([`first_json_span`]), and are charged
//!    `⌈t / 64⌉` steps for `t` tokens with the parse, before the span is computed. A request
//!    with [`Req::rated`] gets the call's usage and resolved model with each answer; the task
//!    sums the usage of every call it makes, repairs included.
//! 6. **Decoding** (slice D). `opts.decoding` says how a structured request's
//!    schema is used: `auto` (absent) sends it for the host to enforce as it can; `prompted`
//!    sends none (the `format` part of the rendered request still holds it); `constrained`
//!    sends it with [`ModelSpec::require_schema`], refused before admission on a card that
//!    cannot enforce it (the scheduler's check). A schema over [`MAX_SCHEMA_SENT`] bytes or with
//!    more than [`MAX_ENUM_MEMBERS`] enum members is `Invalid` under `constrained` and not sent
//!    under `auto` (a warning once per site). The reply is validated whatever the host did; the
//!    mechanism it reports is checked against what was sent (a claim for a request without a
//!    schema, or none for a `constrained` one, is `Unsupported`) and kept for `Rated`.

use std::sync::Arc;

use ratio_ir::Loc;

use super::quote::{self, Plan};
use super::util::{self, mismatch};
use super::{Effect, Fork, ModelSpec};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::{Kind, RtError, raise};
use crate::json::QuoteMode;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::steps_for;
use crate::prepare::{NodeId, Prepared};
use crate::prompt::Rendered;
use crate::value::Value;

/// The most bytes of JSON sent as a request's schema.
pub(crate) const MAX_SCHEMA_SENT: usize = 64 * 1024;

/// The most enum members a schema sent to a host may have: the elements of every `enum`
/// list and every `const` in it.
pub(crate) const MAX_ENUM_MEMBERS: usize = 1024;

/// How a structured request's schema is used (`GenOpts.decoding`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Decoding {
    /// Sent for the host to enforce with the strongest mechanism it has.
    #[default]
    Auto,
    /// Sent, and the backend must enforce it ([`ModelSpec::require_schema`]).
    Constrained,
    /// Not sent: validation and repairs only.
    Prompted,
}

/// The call's `opts.decoding` (`auto` when absent).
pub(crate) fn decoding_of(c: &Ctx) -> Decoding {
    let Some(d) = util::arg(c, "opts")
        .and_then(|o| o.field("decoding"))
        .filter(|d| !d.is_none())
    else {
        return Decoding::Auto;
    };
    match util::variant_of(&c.p, &d)
        .map(|(_, name, _)| name)
        .as_deref()
    {
        Some("constrained") => Decoding::Constrained,
        Some("prompted") => Decoding::Prompted,
        _ => Decoding::Auto,
    }
}

/// The enum members of a schema: the elements of every `enum` list and every `const` key.
pub(crate) fn schema_members(schema: &str) -> usize {
    let b = schema.as_bytes();
    let mut members = 0usize;
    let mut i = 0usize;
    while i < b.len() {
        if b[i] != b'"' {
            i += 1;
            continue;
        }
        // A string: find its end, then whether it is a key.
        let start = i + 1;
        let mut j = start;
        while j < b.len() && b[j] != b'"' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        let key = schema.get(start..j.min(b.len())).unwrap_or("");
        i = j + 1;
        let mut k = i;
        while k < b.len() && b[k].is_ascii_whitespace() {
            k += 1;
        }
        if k >= b.len() || b[k] != b':' {
            continue;
        }
        if key == "const" {
            members += 1;
        } else if key == "enum" {
            members += list_len(&b[k + 1..]);
        }
    }
    members
}

/// The number of elements of the JSON list at the start of `b` (after spaces), 0 when there is
/// none.
fn list_len(b: &[u8]) -> usize {
    let mut i = 0usize;
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    if b.get(i) != Some(&b'[') {
        return 0;
    }
    let (mut depth, mut n, mut any) = (0usize, 0usize, false);
    let (mut in_str, mut escaped) = (false, false);
    for &c in &b[i..] {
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
            b'"' => {
                in_str = true;
                any = true;
            }
            b'[' | b'{' => {
                depth += 1;
                if depth > 1 {
                    any = true;
                }
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return if any { n + 1 } else { 0 };
                }
            }
            b',' if depth == 1 => n += 1,
            c if !c.is_ascii_whitespace() => any = true,
            _ => {}
        }
    }
    if any { n + 1 } else { 0 }
}

/// Whether a schema is over the bounds of what is sent to a host.
pub(crate) fn over_bound(schema: &str) -> bool {
    schema.len() > MAX_SCHEMA_SENT || schema_members(schema) > MAX_ENUM_MEMBERS
}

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
    /// Ask for token log probabilities (a structured reply keeps them).
    pub logprobs: bool,
    /// Each answer carries the call's usage and resolved model.
    pub rated: bool,
}

impl Req {
    pub(crate) fn text(rendered: (Rendered, u64)) -> Req {
        Req {
            rendered: rendered.0,
            work: rendered.1,
            out: Out::Text,
            temperature: None,
            raw: false,
            logprobs: false,
            rated: false,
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
            logprobs: false,
            rated: false,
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
    /// A warning (a `log.warn` event at the call's site, at most once per site in an
    /// evaluation), then what comes next.
    Warn(String, Box<Next>),
}

/// What a task's calls used so far, from the answers of a [`Req::rated`] request: tokens in
/// and out, and cost in micro-units.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Totals {
    pub input: u64,
    pub output: u64,
    pub cost: u64,
}

/// A reply: its text, and the decoded value (the text for a text reply).
#[derive(Debug)]
pub(crate) struct Reply {
    pub text: Value,
    pub value: Value,
    pub tokens: Option<Value>,
    /// For a structured reply whose value is a top-level JSON string (or a bare word): the
    /// byte range of its raw contents in [`Reply::text`] (between the quotes).
    pub span: Option<(usize, usize)>,
    /// The usage of every call the task made so far, and the model of the last answer
    /// (a [`Req::rated`] request's).
    pub usage: Totals,
    pub model: Option<Value>,
    /// The mechanism the host said enforced the answer's schema.
    pub mechanism: Option<crate::host::Mechanism>,
    /// The model calls the task made so far.
    pub calls: u32,
    /// What the reply's quotes came to (`None` when the call has no `Quote` in its type).
    pub quotes: Option<QuoteStats>,
}

/// What a reply's quotes came to (`Rated.quotes`): the quotes in the final reply, how many were
/// not found, and the repair calls quotes caused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QuoteStats {
    pub checked: u64,
    pub missed: u64,
    pub repairs: u64,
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
    /// What the reply's quotes are checked against, when its type holds a `Quote`.
    fn quotes(&self) -> Option<Arc<Plan>> {
        None
    }
}

#[derive(Debug)]
enum St {
    Begin,
    /// The request's rendering is being charged.
    Charging(Req),
    /// The request is in flight.
    Asking(Req),
    /// A structured reply's parse is being charged (with its tokens, when asked for).
    Parsing(Req, Value, Option<Value>),
    /// A warning is being emitted.
    Warning(Box<Next>),
    /// A callback or construct runs.
    Calling,
    /// The job's own work is being charged before the result is given.
    Finishing(Value),
    /// A reply's quotes are being charged, before they are checked.
    Quoting(Box<Pending>),
    /// A reply's quotes are being checked (a pure built-in, on the pool when large).
    Checking(Box<Pending>),
    Over,
}

/// A structured reply whose quotes are being checked.
#[derive(Debug)]
struct Pending {
    req: Req,
    text: Value,
    tokens: Option<Value>,
    span: Option<(usize, usize)>,
    /// The reply's JSON, decoded again once the quotes are resolved.
    json: Value,
    /// The type it is decoded at.
    ty: u32,
    /// The quote strings, in the order they are met.
    strings: Vec<Value>,
}

/// What a task with quotes to check keeps (see [`quote`]).
#[derive(Debug)]
struct QuoteRun {
    plan: Arc<Plan>,
    /// Whether the evidence's normalisation was charged up front (the first check's).
    charged: bool,
    /// The checks charged so far: each one after the first normalises the evidence again, and
    /// is charged for it.
    checks: u32,
    stats: QuoteStats,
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
    /// Model calls this task made.
    made: u32,
    /// A cascade's `budget` node, which every call is admitted against.
    cap: Option<Arc<super::CapNode>>,
    /// The usage of every answer so far, and the last answer's model (rated requests).
    totals: Totals,
    model: Option<Value>,
    /// The last structured reply's text.
    last_text: Option<Value>,
    /// `opts.decoding`.
    decoding: Decoding,
    /// Whether the over-bound warning was made.
    warned: bool,
    /// What the request in flight sent: a schema, and `require_schema`.
    sent: (bool, bool),
    /// The mechanism of the last answer.
    mechanism: Option<crate::host::Mechanism>,
    /// The quotes of the reply, when the result type holds any.
    quotes: Option<QuoteRun>,
}

impl ModelTask {
    pub(crate) fn new(c: Ctx, job: Box<dyn Job>) -> ModelTask {
        let labels = util::args_labels(&c.args);
        let decoding = decoding_of(&c);
        let quotes = job.quotes().map(|plan| QuoteRun {
            plan,
            charged: false,
            checks: 0,
            stats: QuoteStats::default(),
        });
        ModelTask {
            c,
            job,
            labels,
            st: St::Begin,
            attempt: 0,
            repaired: 0,
            made: 0,
            cap: None,
            totals: Totals::default(),
            model: None,
            last_text: None,
            decoding,
            warned: false,
            sent: (false, false),
            mechanism: None,
            quotes,
        }
    }

    /// Numbers its first request `attempt` (a sample of several).
    pub(crate) fn set_attempt(&mut self, attempt: u32) {
        self.attempt = attempt;
    }

    /// The attempt number its next request would have.
    pub(crate) fn next_attempt(&self) -> u32 {
        self.attempt
    }

    /// Admits every call against a cascade's `budget` node.
    pub(crate) fn set_cap(&mut self, cap: Option<Arc<super::CapNode>>) {
        self.cap = cap;
    }

    /// What its calls used and the last answer's model.
    pub(crate) fn spent(&self) -> (Totals, Option<Value>) {
        (self.totals, self.model.clone())
    }

    /// The last structured reply's text.
    pub(crate) fn last_text(&self) -> Option<Value> {
        self.last_text.clone()
    }

    /// The labels of everything it has examined.
    pub(crate) fn labels(&self) -> Labels {
        self.labels
    }

    fn next(&mut self, n: Next) -> Result<TaskStep, RtError> {
        match n {
            Next::Ask(req) => {
                if let Out::Json { schema, .. } = &req.out
                    && self.decoding != Decoding::Prompted
                    && over_bound(schema)
                {
                    let why = format!(
                        "`{}`'s schema is over the bounds of what is sent to a host ({} bytes \
                         of JSON, {} enum members)",
                        self.c.builtin, MAX_SCHEMA_SENT, MAX_ENUM_MEMBERS
                    );
                    if self.decoding == Decoding::Constrained {
                        return Err(util::invalid(
                            &self.c,
                            &format!("{why}: `decoding: constrained` cannot enforce it"),
                            Labels::NONE,
                        ));
                    }
                    if !self.warned {
                        self.warned = true;
                        let msg = format!("{why}: it is sent as part of the prompt only");
                        return self.next(Next::Warn(msg, Box::new(Next::Ask(req))));
                    }
                }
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
            Next::Warn(message, then) => {
                self.st = St::Warning(then);
                let mut spec = ModelSpec::control(super::CallKind::Generate);
                spec.once = true;
                Ok(TaskStep::Model(Box::new(Effect {
                    builtin: Arc::from("log.warn"),
                    args: vec![Some(Value::text(&message)), None],
                    site: self.c.site,
                    spec: Arc::new(spec),
                })))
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
        let mut steps = steps_for(req.work);
        // The evidence is normalised for the first check, in both forms, before the first reply
        // is asked for; each repair's check normalises it again and is charged for that.
        if let Some(q) = self.quotes.as_mut()
            && !q.charged
        {
            q.charged = true;
            steps = steps.saturating_add(quote::normalise_steps(q.plan.bytes));
        }
        self.st = St::Charging(req);
        Ok(TaskStep::Charge(steps))
    }

    fn send(&mut self, cx: &mut Cx<'_>, req: Req) -> Result<TaskStep, RtError> {
        let charge = cx
            .heap
            .alloc(req.rendered.len() as u64)
            .map_err(|_| util::fault(&self.c, crate::value::Fault::Heap, self.labels))?;
        // What is sent of the schema: none under `prompted` or over the bounds; the
        // rendered request holds it in its `format` part either way.
        let schema = match &req.out {
            Out::Json { schema, .. }
                if self.decoding != Decoding::Prompted && !over_bound(schema) =>
            {
                Some(Arc::from(schema.as_str()))
            }
            _ => None,
        };
        let require_schema = schema.is_some() && self.decoding == Decoding::Constrained;
        self.sent = (schema.is_some(), require_schema);
        let spec = ModelSpec {
            rendered: Arc::new(req.rendered.clone()),
            schema,
            require_schema,
            attempt: self.attempt,
            temperature: req.temperature,
            logprobs: req.logprobs || matches!(req.out, Out::Tokens),
            raw: req.raw,
            kind: super::CallKind::Generate,
            cap: self.cap.clone(),
            rated: req.rated,
            once: false,
            charge: Some(charge),
        };
        self.attempt = self.attempt.saturating_add(1);
        self.made = self.made.saturating_add(1);
        self.st = St::Asking(req);
        Ok(TaskStep::Model(Box::new(Effect {
            builtin: Arc::clone(&self.c.builtin),
            args: self.c.args.clone(),
            site: self.c.site,
            spec: Arc::new(spec),
        })))
    }

    /// The mechanism the host claims, checked against what was sent: a claim for a request
    /// without a schema, or none for one that required it, breaks the host contract.
    fn claimed_mechanism(&self, answer: &Value) -> Result<Option<crate::host::Mechanism>, RtError> {
        let mechanism = crate::host::bridge::answer_mechanism(answer)
            .map_err(|m| util::invalid(&self.c, &m, self.labels))?;
        let unsupported =
            |m: &str| raise(&self.c.p, Kind::Unsupported, m, Labels::NONE, self.c.loc);
        match (mechanism, self.sent) {
            (Some(m), (false, _)) => Err(unsupported(&format!(
                "the host says `{}` enforced a schema `{}` did not send",
                m.name(),
                self.c.builtin
            ))),
            (None, (_, true)) => Err(unsupported(&format!(
                "the host answered `{}`'s `decoding: constrained` request without enforcing                  its schema",
                self.c.builtin
            ))),
            _ => Ok(mechanism),
        }
    }

    fn answered(&mut self, cx: &mut Cx<'_>, req: Req, answer: &Value) -> Result<TaskStep, RtError> {
        self.labels |= answer.quick();
        self.mechanism = self.claimed_mechanism(answer)?;
        if req.rated {
            self.add_usage(answer);
        }
        let text = match answer.as_text() {
            Some(_) => answer.clone(),
            None => answer.field("text").unwrap_or_default(),
        }
        .with_labels(self.labels);
        match &req.out {
            Out::Text => {
                // The reply's tokens, when asked for and given (`think.needs_lookup`): kept with
                // it for the job, which charges what it reads of them. None is no error here.
                let tokens = if req.logprobs {
                    answer
                        .field("tokens")
                        .filter(|t| !t.is_none())
                        .map(|t| t.with_labels(self.labels))
                } else {
                    None
                };
                let r = self.reply(text.clone(), text, tokens, None);
                let n = self.job.reply(cx, &self.c, r)?;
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
                let tokens = Some(tokens.with_labels(self.labels));
                let r = self.reply(text.clone(), text, tokens, None);
                let n = self.job.reply(cx, &self.c, r)?;
                self.next(n)
            }
            Out::Json { .. } => {
                let len = text.as_text().map_or(0, str::len) as u64;
                // The reply's tokens, when asked for: kept with it, and charged `⌈t / 64⌉`
                // steps for `t` tokens before the span is computed.
                let tokens = if req.logprobs {
                    answer.field("tokens").filter(|t| !t.is_none())
                } else {
                    None
                };
                let t = tokens
                    .as_ref()
                    .and_then(Value::elements)
                    .map_or(0, |l| l.len() as u64);
                let tokens = tokens.map(|t| t.with_labels(self.labels));
                self.st = St::Parsing(req, text, tokens);
                // The worst case, paid before it runs: the whole reply parsed (and, for a bare
                // reply, quoted and parsed again), then at each candidate position a balanced
                // scan to the end and a parse of what it found.
                Ok(TaskStep::Charge(
                    steps_for(len.saturating_mul(2 * CANDIDATES as u64 + 3))
                        .saturating_add(t.div_ceil(64)),
                ))
            }
        }
    }

    /// A reply to give the job, with what the task's calls used so far.
    fn reply(
        &self,
        text: Value,
        value: Value,
        tokens: Option<Value>,
        span: Option<(usize, usize)>,
    ) -> Reply {
        Reply {
            text,
            value,
            tokens,
            span,
            usage: self.totals,
            model: self.model.clone(),
            mechanism: self.mechanism,
            calls: self.made,
            quotes: self.quotes.as_ref().map(|q| q.stats),
        }
    }

    /// Adds an answer's usage (`{ input, output, cost }`) and takes its model.
    fn add_usage(&mut self, answer: &Value) {
        let n = |u: &Value, k: &str| {
            u.field(k)
                .and_then(|x| x.as_int())
                .and_then(|x| u64::try_from(x).ok())
                .unwrap_or(0)
        };
        if let Some(u) = answer.field("usage").filter(|u| !u.is_none()) {
            self.totals.input = self.totals.input.saturating_add(n(&u, "input"));
            self.totals.output = self.totals.output.saturating_add(n(&u, "output"));
            self.totals.cost = self.totals.cost.saturating_add(n(&u, "cost"));
        }
        if let Some(m) = answer.field("model").filter(|m| m.as_text().is_some()) {
            self.model = Some(m);
        }
    }

    /// Decodes the reply's first JSON span as the request asked: the value or its violations,
    /// the quoted strings met (for a type holding quotes: the reply's JSON, its type and the
    /// strings), and the span.
    fn decode_reply(
        &mut self,
        cx: &mut Cx<'_>,
        raw: &str,
        decode: Decode,
        bare: bool,
    ) -> Result<Decoded, RtError> {
        let mut span = None;
        let mut quoted: Option<Quoted> = None;
        let decoded = match first_json_span(cx, raw, bare, self.labels) {
            Ok((j, s)) => {
                span = s;
                match decode {
                    // The shape first: the quotes are checked only once the reply is valid
                    // without them, so a reply is never repaired for a quote a schema failure
                    // hides.
                    Decode::At(ty) if self.quotes.is_some() => {
                        match crate::json::decode_quoted(
                            cx.p,
                            cx.heap,
                            &j,
                            ty,
                            QuoteMode::Shape(Vec::new()),
                        ) {
                            Ok((Ok(v), mode)) => {
                                let strings = match mode {
                                    QuoteMode::Shape(list) => list,
                                    _ => Vec::new(),
                                };
                                quoted = Some((j, ty, strings));
                                Ok(v)
                            }
                            Ok((Err(v), _)) => Err(v),
                            Err(f) => return Err(util::fault(&self.c, f, self.labels)),
                        }
                    }
                    Decode::At(ty) => match crate::json::decode(cx.p, cx.heap, &j, ty) {
                        Ok(Ok(v)) => Ok(v),
                        Ok(Err(v)) => Err(v),
                        Err(f) => return Err(util::fault(&self.c, f, self.labels)),
                    },
                    Decode::Custom => self.job.decode(cx, &self.c, &j),
                }
            }
            Err(e) => Err(vec![e]),
        };
        Ok((decoded, quoted, span))
    }

    fn parsed(
        &mut self,
        cx: &mut Cx<'_>,
        req: Req,
        text: Value,
        tokens: Option<Value>,
    ) -> Result<TaskStep, RtError> {
        let Out::Json { decode, bare, .. } = &req.out else {
            return Err(util::invalid(
                &self.c,
                "not a structured request",
                self.labels,
            ));
        };
        let raw = text.as_text().unwrap_or_default();
        let (decoded, quoted, span) = self.decode_reply(cx, raw, *decode, *bare)?;
        self.last_text = Some(text.clone());
        let decoded = decoded.and_then(|v| {
            let problems = self.job.check(&self.c, &v);
            if problems.is_empty() {
                Ok(v)
            } else {
                Err(problems)
            }
        });
        let decoded = decoded.and_then(|v| match &quoted {
            Some((_, _, strings)) if strings.len() > quote::MAX_QUOTES => Err(vec![format!(
                "/: {} quotes, more than the {} a reply may hold",
                strings.len(),
                quote::MAX_QUOTES
            )]),
            _ => Ok(v),
        });
        match (decoded, quoted) {
            // Quotes to check: charged, then resolved by the pure built-in (on the pool when
            // large), then the value is decoded again with them.
            (Ok(_), Some((json, ty, strings))) if !strings.is_empty() => {
                let steps = self.quotes.as_mut().map_or(0, |q| {
                    let again = if q.checks == 0 {
                        0
                    } else {
                        quote::normalise_steps(q.plan.bytes)
                    };
                    q.checks = q.checks.saturating_add(1);
                    q.plan.attempt_steps(&strings).saturating_add(again)
                });
                self.st = St::Quoting(Box::new(Pending {
                    req,
                    text,
                    tokens,
                    span,
                    json,
                    ty,
                    strings,
                }));
                Ok(TaskStep::Charge(steps))
            }
            (Ok(v), _) => {
                if let Some(q) = self.quotes.as_mut() {
                    q.stats.checked = 0;
                    q.stats.missed = 0;
                }
                let r = self.reply(text, v.with_labels(self.labels), tokens, span);
                let n = self.job.reply(cx, &self.c, r)?;
                self.next(n)
            }
            (Err(violations), _) => self.repair(cx, req, &text, &violations, false),
        }
    }

    /// Asks again with the reply and its violations, when a repair remains; else
    /// `SchemaMismatch`. `quote`: the violations are quotes not found (counted, and not
    /// repaired when `quote.repair` is off).
    fn repair(
        &mut self,
        cx: &mut Cx<'_>,
        req: Req,
        text: &Value,
        violations: &[String],
        quote: bool,
    ) -> Result<TaskStep, RtError> {
        let wanted = !quote || self.quotes.as_ref().is_some_and(|q| q.plan.repair);
        if wanted && self.repaired < self.job.repairs() {
            self.repaired += 1;
            if quote && let Some(q) = self.quotes.as_mut() {
                q.stats.repairs += 1;
            }
            let rendered = util::repair(cx.p, &req.rendered, text, violations, quote)
                .map_err(|e| util::render_error(&self.c, e, self.labels))?;
            let mut again = req;
            again.work = rendered.1;
            again.rendered = rendered.0;
            return self.ask(again);
        }
        Err(mismatch(&self.c, violations, self.labels))
    }

    /// The reply's quotes are paid for: asks the built-in that checks them.
    fn check_quotes(&mut self, cx: &mut Cx<'_>, pending: Pending) -> Result<TaskStep, RtError> {
        let Some(plan) = self.quotes.as_ref().map(|q| Arc::clone(&q.plan)) else {
            return Err(util::invalid(
                &self.c,
                "quotes to check without a plan",
                self.labels,
            ));
        };
        let args = plan
            .call_args(cx.heap, &pending.strings)
            .map_err(|f| util::fault(&self.c, f, self.labels))?;
        self.st = St::Checking(Box::new(pending));
        Ok(TaskStep::Call(Value::builtin(plan.resolver), args))
    }

    /// The outcome of each quote of the reply is in: decodes the reply with them. A quote not
    /// found is a violation, repaired like any while repairs remain; after the last attempt it
    /// is replaced by the absence its position can hold, and a position that cannot hold one
    /// is `SchemaMismatch`.
    fn resolved(
        &mut self,
        cx: &mut Cx<'_>,
        pending: Pending,
        outcomes: &Value,
    ) -> Result<TaskStep, RtError> {
        self.labels |= outcomes.quick();
        let Some(plan) = self.quotes.as_ref().map(|q| Arc::clone(&q.plan)) else {
            return Err(util::invalid(&self.c, "quotes without a plan", self.labels));
        };
        let list = outcomes
            .elements()
            .filter(|l| l.len() == pending.strings.len())
            .ok_or_else(|| util::invalid(&self.c, "a malformed quote check", self.labels))?;
        let mode = |forgive| QuoteMode::Resolve {
            outcomes: list.clone(),
            strings: pending.strings.clone(),
            next: 0,
            opts: plan.opts,
            forgive,
            missed: 0,
        };
        let checked = pending.strings.len() as u64;
        let first =
            crate::json::decode_quoted(cx.p, cx.heap, &pending.json, pending.ty, mode(false))
                .map_err(|f| util::fault(&self.c, f, self.labels))?;
        let (done, missed) = match first {
            (Ok(v), _) => (Ok(v), 0),
            (Err(violations), _) if plan.repair && self.repaired < self.job.repairs() => {
                return self.repair(cx, pending.req, &pending.text, &violations, true);
            }
            // After the last attempt: absence by type, then the value as it stands.
            (Err(_), _) => {
                match crate::json::decode_quoted(
                    cx.p,
                    cx.heap,
                    &pending.json,
                    pending.ty,
                    mode(true),
                )
                .map_err(|f| util::fault(&self.c, f, self.labels))?
                {
                    (Ok(v), QuoteMode::Resolve { missed, .. }) => (Ok(v), missed),
                    (Ok(v), _) => (Ok(v), 0),
                    (Err(e), _) => (Err(e), 0),
                }
            }
        };
        match done {
            Ok(v) => {
                if let Some(q) = self.quotes.as_mut() {
                    q.stats.checked = checked;
                    q.stats.missed = missed;
                }
                let r = self.reply(
                    pending.text,
                    v.with_labels(self.labels),
                    pending.tokens,
                    pending.span,
                );
                let n = self.job.reply(cx, &self.c, r)?;
                self.next(n)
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
            (St::Parsing(req, text, tokens), Resume::Charged) => self.parsed(cx, req, text, tokens),
            (St::Quoting(pending), Resume::Charged) => self.check_quotes(cx, *pending),
            (St::Checking(pending), Resume::Value(v)) => self.resolved(cx, *pending, &v),
            (St::Warning(then), Resume::Value(_)) => self.next(*then),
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

/// A reply's JSON, its type and the quote strings met in it.
type Quoted = (Value, u32, Vec<Value>);

/// A decoded reply: the value or its violations, the quotes met and the JSON span.
type Decoded = (
    Result<Value, Vec<String>>,
    Option<Quoted>,
    Option<(usize, usize)>,
);

/// The first JSON value in a reply: the whole reply (inside a code fence, if it is fenced),
/// else the first bracketed span that parses; with `bare`, a reply that holds none is taken as
/// a JSON string. With it, the **span** of a top-level string: when the value is the whole
/// (trimmed, unfenced) reply and a JSON string, the byte range in `text` of its raw contents
/// between the quotes; when it is a bare word, the range of the word. Code fences and leading
/// text count in the offsets. A value found inside brackets is no string, and has no span.
pub(crate) fn first_json_span(
    cx: &mut Cx<'_>,
    text: &str,
    bare: bool,
    labels: Labels,
) -> Result<(Value, Option<(usize, usize)>), String> {
    let t = strip_fence(text.trim());
    // `t` is a part of `text`: its offset.
    let off = (t.as_ptr() as usize).wrapping_sub(text.as_ptr() as usize);
    let within = off
        .checked_add(t.len())
        .is_some_and(|end| end <= text.len());
    if let Ok(v) = crate::json::parse(cx.heap, t, labels) {
        let quoted = t.len() >= 2 && t.starts_with('"') && t.ends_with('"');
        let span = (within && quoted && is_json_string(&v)).then(|| (off + 1, off + t.len() - 1));
        return Ok((v, span));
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
            return Ok((v, None));
        }
    }
    if bare {
        let mut quoted = String::new();
        crate::json::quote(t, &mut quoted);
        if let Ok(v) = crate::json::parse(cx.heap, &quoted, labels) {
            return Ok((v, within.then_some((off, off + t.len()))));
        }
    }
    Err("the reply holds no JSON value".to_owned())
}

fn is_json_string(v: &Value) -> bool {
    matches!(&v.repr, crate::value::Repr::Json(d) if matches!(d.node, crate::value::Json::Str(_)))
}

/// The most tokens a reply's confidence is computed over; a tape holding more is refused.
pub(crate) const MAX_TOKENS: usize = 65_536;

/// The byte range and log probability of each token of `tokens` (a list of
/// `{ token, logprob, … }`), when they concatenate to `text`, are at most [`MAX_TOKENS`], and
/// every log probability is finite and at most 0; else `None`.
pub(crate) fn token_spans(tokens: &Value, text: &str) -> Option<Vec<(usize, usize, f64)>> {
    let items = tokens.elements()?;
    if items.len() > MAX_TOKENS {
        return None;
    }
    let mut out = Vec::with_capacity(items.len());
    let mut at = 0usize;
    for t in &items {
        let tok = t.field("token")?;
        let tok = tok.as_text()?;
        let lp = t.field("logprob")?.as_float()?;
        if !lp.is_finite() || lp > 0.0 || !text.get(at..)?.starts_with(tok) {
            return None;
        }
        out.push((at, at + tok.len(), lp));
        at += tok.len();
    }
    (at == text.len()).then_some(out)
}

/// The label confidence: `exp(Σ logprob)` over the tokens overlapping the label's raw span,
/// summed in index order with plain binary64 additions, and `exp` the deterministic one of
/// `math.exp` (the same bits on every machine); `None` when the raw text there is not exactly `label` (an escape, a
/// bare word that differs) or no token overlaps it.
pub(crate) fn label_confidence(
    spans: &[(usize, usize, f64)],
    text: &str,
    span: (usize, usize),
    label: &str,
) -> Option<f64> {
    if text.get(span.0..span.1)? != label {
        return None;
    }
    let mut sum = 0.0f64;
    let mut any = false;
    for &(a, b, lp) in spans {
        if a < span.1 && b > span.0 {
            sum += lp;
            any = true;
        }
    }
    any.then(|| crate::builtins::fmath::exp(sum))
}

/// The confidence of a whole reply: `exp(mean logprob)` over its tokens (`None` for none).
pub(crate) fn mean_confidence(spans: &[(usize, usize, f64)]) -> Option<f64> {
    if spans.is_empty() {
        return None;
    }
    let mut sum = 0.0f64;
    for &(_, _, lp) in spans {
        sum += lp;
    }
    #[allow(clippy::cast_precision_loss, reason = "at most 65,536 tokens")]
    let n = spans.len() as f64;
    Some(crate::builtins::fmath::exp(sum / n))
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

/// A built-in with a prompt argument that is not a model call of its own (`context.new`,
/// `context.append_user`, `context.fits`) or `model.count_tokens`, as a task (slice D): the
/// interpreter renders the prompt (its work charged first) and the effect carries it rendered,
/// so no host renders a `Prompt` value. A count's answer (`{ method, tokens }`) becomes a
/// `TokenCount` with what it counted's labels; another answer is given back as it is.
#[derive(Debug)]
pub(crate) struct PromptedCall {
    c: Ctx,
    st: PromptedSt,
    /// The labels of what a count counted.
    labels: Labels,
}

#[derive(Debug)]
enum PromptedSt {
    Begin(Option<(Rendered, u64)>),
    Charging(Option<Rendered>),
    Asking,
    Over,
}

impl PromptedCall {
    /// The task of `c`'s built-in, or `None` when it has no prompt argument to render (and is
    /// not a count).
    ///
    /// # Errors
    ///
    /// A prompt that does not render.
    pub(crate) fn of(c: &Ctx) -> Result<Option<PromptedCall>, RtError> {
        let b = &*c.builtin;
        let Some(param) = crate::host::bridge::prompt_param(b).filter(|_| b != "model.chat_as")
        else {
            return Ok(None);
        };
        let count = b == "model.count_tokens";
        let v = util::arg(c, param).filter(|v| !v.is_none());
        // A count's `model` must name a model (`"name"` or `ModelRef.Named { id }`): one that
        // does not is `Invalid`, never a silent fall back to the frame's model.
        if count
            && v.as_ref().is_some_and(|v| {
                v.as_text().is_some() || matches!(v.repr, crate::value::Repr::Prompt(_))
            })
            && let Some(m) = util::arg(c, "model").filter(|m| !m.is_none())
            && crate::host::bridge::model_name(&m).is_none()
        {
            return Err(util::invalid(
                c,
                "`model.count_tokens`'s `model` must name a model (a name or `ModelRef.Named`)",
                m.quick(),
            ));
        }
        let labels = v.as_ref().map_or(Labels::NONE, Value::quick);
        let rendered = match &v {
            // Rendered as a program's prompt is, framing and all; a system prompt alone
            // (`context.new`'s) needs no user content.
            Some(v) if matches!(v.repr, crate::value::Repr::Prompt(_)) => {
                let mut r = crate::prompt::render::Renderer::new(&c.p);
                r.prompt(v).map_err(|e| util::render_error(c, e, labels))?;
                Some((r.out, r.work))
            }
            // A conversation's count stays the engine operation it was.
            Some(v) if count && v.as_text().is_none() => return Ok(None),
            _ if count => None,
            _ => return Ok(None),
        };
        Ok(Some(PromptedCall {
            c: c.clone(),
            st: PromptedSt::Begin(rendered),
            labels,
        }))
    }

    fn effect(&self, spec: ModelSpec) -> TaskStep {
        TaskStep::Model(Box::new(Effect {
            builtin: Arc::clone(&self.c.builtin),
            args: self.c.args.clone(),
            site: self.c.site,
            spec: Arc::new(spec),
        }))
    }

    /// A count's answer as a `TokenCount`.
    fn token_count(&self, cx: &Cx<'_>, v: &Value) -> Result<Value, RtError> {
        let Some(c) = crate::host::bridge::value_count(v) else {
            return Err(util::invalid(
                &self.c,
                "the host's count is not `{ method, tokens }`",
                self.labels,
            ));
        };
        let fault = |f| util::fault(&self.c, f, self.labels);
        let method = util::unit(&self.c.p, "CountMethod", c.method.name()).map_err(fault)?;
        let tokens = Value::int(i64::try_from(c.tokens).unwrap_or(i64::MAX));
        util::rec(cx.heap, vec![("tokens", tokens), ("method", method)])
            .map(|r| r.with_labels(self.labels | v.quick()))
            .map_err(fault)
    }
}

impl Task for PromptedCall {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let st = std::mem::replace(&mut self.st, PromptedSt::Over);
        match (st, input) {
            (PromptedSt::Begin(Some((r, work))), Resume::Start) => {
                self.st = PromptedSt::Charging(Some(r));
                Ok(TaskStep::Charge(steps_for(work)))
            }
            (PromptedSt::Begin(None), Resume::Start) => {
                self.st = PromptedSt::Asking;
                Ok(self.effect(ModelSpec::control(super::CallKind::Generate)))
            }
            (PromptedSt::Charging(r), Resume::Charged) => {
                let mut spec = ModelSpec::control(super::CallKind::Generate);
                if let Some(r) = r {
                    let charge = cx.heap.alloc(r.len() as u64).map_err(|_| {
                        util::fault(&self.c, crate::value::Fault::Heap, self.labels)
                    })?;
                    spec.rendered = Arc::new(r);
                    spec.charge = Some(charge);
                }
                self.st = PromptedSt::Asking;
                Ok(self.effect(spec))
            }
            (PromptedSt::Asking, Resume::Value(v)) => {
                if &*self.c.builtin == "model.count_tokens" {
                    self.token_count(cx, &v).map(TaskStep::Done)
                } else {
                    Ok(TaskStep::Done(v))
                }
            }
            (_, Resume::Raised(e)) => Err(e),
            _ => Err(util::invalid(
                &self.c,
                "a prompted call resumed out of order",
                self.labels,
            )),
        }
    }
}
