//! Model request, charging, and reply state machine.

use std::sync::Arc;

use super::super::quote::{self, Plan};
use super::super::util::{self, mismatch};
use super::super::{CallKind, CapNode, Effect, ModelSpec};
use super::{
    CANDIDATES, Ctx, Decode, Decoding, Job, MAX_ENUM_MEMBERS, MAX_SCHEMA_SENT, Next, Out,
    QuoteStats, Reply, Req, Totals, decoding_of, first_json_span, over_bound,
};
use crate::builtins::{HostStep, Resume, Task, TaskStep};
use crate::commitments::refinement::{BEGIN, COMMIT};
use crate::error::{Kind, RtError, raise};
use crate::host::LoopAction;
use crate::json::QuoteMode;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::ops::steps_for;
use crate::prompt::render::Renderer;
use crate::value::Value;

/// A reply's JSON, its type and the quote strings met in it.
type Quoted = (Value, u32, Vec<Value>);

/// A decoded reply: the value or its violations, the quotes met and the JSON span.
type Decoded = (
    Result<Value, Vec<String>>,
    Option<Quoted>,
    Option<(usize, usize)>,
);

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
    /// A private begin is awaiting a verified snapshot.
    BeginningRefinement,
    /// A locked reply is being charged for whole-response decoding.
    ReadingLocked(Value),
    /// A private commit is awaiting its verified receipt.
    CommittingRefinement,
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
    cap: Option<Arc<CapNode>>,
    /// The usage of every answer so far, and the last answer's model (rated requests).
    totals: Totals,
    model: Option<Value>,
    /// The last structured reply's text.
    last_text: Option<Value>,
    /// `lower: two_call`: the typed request, while its draft is being written.
    typed: Option<Req>,
    /// `opts.decoding`.
    decoding: Decoding,
    /// Whether the over-bound warning was made.
    warned: bool,
    /// What the request in flight sent: a schema, and `require_schema`.
    sent: (bool, bool),
    /// The mechanism of the last answer.
    mechanism: Option<crate::host::Mechanism>,
    /// The first loop signal of any answer (watched requests).
    signal: Option<crate::host::LoopSignal>,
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
            typed: None,
            decoding,
            warned: false,
            sent: (false, false),
            mechanism: None,
            signal: None,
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
    pub(crate) fn set_cap(&mut self, cap: Option<Arc<CapNode>>) {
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

    fn is_refinement(&self) -> bool {
        &*self.c.builtin == "model.generate_refined"
    }

    fn done(&self, v: Value) -> TaskStep {
        // A refined job keeps reply labels on the fields they control.
        let labels = if self.is_refinement() {
            util::args_labels(&self.c.args)
        } else {
            self.labels
        };
        TaskStep::Done(v.with_labels(labels))
    }

    fn refinement_host(&mut self, step: HostStep) -> Result<TaskStep, RtError> {
        self.st = match (
            &*step.builtin,
            self.is_refinement() && step.site == self.c.site,
        ) {
            (BEGIN, true) => St::BeginningRefinement,
            (COMMIT, true) => St::CommittingRefinement,
            _ => {
                return Err(util::invalid(
                    &self.c,
                    "an unexpected model host step",
                    self.labels,
                ));
            }
        };
        Ok(TaskStep::Host(Box::new(step)))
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
                if !self.job.shares_repairs() {
                    self.repaired = 0;
                }
                self.ask(req)
            }
            Next::Host(step) => self.refinement_host(step),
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
                let mut spec = ModelSpec::control(CallKind::Generate);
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
                Ok(self.done(v))
            }
        }
    }

    fn ask(&mut self, mut req: Req) -> Result<TaskStep, RtError> {
        // `two_call`: the free call goes first, and `req` waits for its draft.
        if let Some(d) = req.draft.take() {
            let mut free = Req::text((d.rendered, d.work));
            free.max_tokens = Some(d.tokens);
            free.temperature = req.temperature;
            self.typed = Some(req);
            req = free;
        }
        if let Out::Locked { schema, .. } = &req.out
            && (schema.is_empty() || over_bound(schema) || !self.is_refinement())
        {
            return Err(util::invalid(
                &self.c,
                "invalid locked refinement schema",
                self.labels,
            ));
        }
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

    /// `lower: two_call`: the draft is in, and the typed request is asked with it as a
    /// `data` section, never as instruction text.
    fn constrain(&mut self, mut req: Req, draft: &Value) -> Result<TaskStep, RtError> {
        if draft.as_text().is_none() {
            return Err(util::invalid(
                &self.c,
                "the draft reply has no text",
                self.labels,
            ));
        }
        let mut r = Renderer::from_rendered(&self.c.p, req.rendered);
        r.data_value("draft", draft)
            .map_err(|e| util::render_error(&self.c, e, self.labels))?;
        let (rendered, work) = r
            .finish()
            .map_err(|e| util::render_error(&self.c, e, self.labels))?;
        req.rendered = rendered;
        req.work = req.work.saturating_add(work);
        self.ask(req)
    }

    fn send(&mut self, cx: &mut Cx<'_>, req: Req) -> Result<TaskStep, RtError> {
        let charge = cx
            .heap
            .alloc(req.rendered.len() as u64)
            .map_err(|_| util::fault(&self.c, crate::value::Fault::Heap, self.labels))?;
        // What is sent of the schema: none under `prompted` or over the bounds; the
        // rendered request holds it in its `format` part either way.
        let refinement_digest = match &req.out {
            Out::Locked { digest, .. } => Some(*digest),
            _ => None,
        };
        let schema = match &req.out {
            Out::Locked { schema, .. } => Some(Arc::from(schema.as_str())),
            Out::Json { schema, .. }
                if self.decoding != Decoding::Prompted && !over_bound(schema) =>
            {
                Some(Arc::from(schema.as_str()))
            }
            _ => None,
        };
        let require_schema = refinement_digest.is_some()
            || (schema.is_some() && self.decoding == Decoding::Constrained);
        self.sent = (schema.is_some(), require_schema);
        let spec = ModelSpec {
            rendered: Arc::new(req.rendered.clone()),
            schema,
            require_schema,
            refinement_digest,
            attempt: self.attempt,
            temperature: req.temperature,
            loop_watch: req.watch,
            max_tokens: req.max_tokens,
            logprobs: refinement_digest.is_none()
                && (req.logprobs || matches!(req.out, Out::Tokens)),
            raw: req.raw,
            kind: CallKind::Generate,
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
                "the host answered `{}`'s `decoding: constrained` request without enforcing its schema",
                self.c.builtin
            ))),
            _ => Ok(mechanism),
        }
    }

    fn answered(&mut self, cx: &mut Cx<'_>, req: Req, answer: &Value) -> Result<TaskStep, RtError> {
        self.labels |= answer.quick();
        let signal = req
            .watch
            .and_then(|_| crate::host::bridge::answer_signal(answer));
        // The first loop found stays: a repair or a retry does not lose it.
        self.signal = self.signal.or(signal);
        // A request stopped for a loop has no reply to decode, and enforced no schema.
        let stopped = req.watch.is_some_and(|w| w.action == LoopAction::Stop);
        if stopped && signal.is_some() {
            if req.rated {
                self.add_usage(answer);
            }
            let reply = self.reply(Value::unit(), Value::unit(), None, None);
            let next = self.job.reply(cx, &self.c, reply)?;
            return self.next(next);
        }
        self.mechanism = self.claimed_mechanism(answer)?;
        if req.rated {
            self.add_usage(answer);
        }
        let text = || {
            match answer.as_text() {
                Some(_) => answer.clone(),
                None => answer.field("text").unwrap_or_default(),
            }
            .with_labels(self.labels)
        };
        if let Some(typed) = self.typed.take() {
            let draft = text();
            return self.constrain(typed, &draft);
        }
        match &req.out {
            Out::Locked { .. } => {
                let text = answer
                    .field("text")
                    .filter(|text| text.as_text().is_some())
                    .ok_or_else(|| {
                        util::invalid(&self.c, "invalid locked refinement reply", self.labels)
                    })?
                    .with_labels(req.rendered.labels());
                self.labels |= text.quick();
                let work = text.as_text().map_or(0, str::len) as u64;
                self.st = St::ReadingLocked(text);
                Ok(TaskStep::Charge(steps_for(work)))
            }
            Out::Text => {
                let text = text();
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
                let text = text();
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
                let text = text();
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
            signal: self.signal,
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
                        self.shape(cx, j, ty, &mut quoted)?
                    }
                    Decode::At(ty) => match crate::json::decode(cx.p, cx.heap, &j, ty) {
                        Ok(Ok(v)) => Ok(v),
                        Ok(Err(v)) => Err(v),
                        Err(f) => return Err(util::fault(&self.c, f, self.labels)),
                    },
                    Decode::Custom => {
                        let part = if self.quotes.is_some() {
                            self.job.quoted_part(cx, &j)
                        } else {
                            None
                        };
                        match part {
                            Some(Ok((part, ty))) => self.shape(cx, part, ty, &mut quoted)?,
                            Some(Err(v)) => Err(v),
                            None => self.job.decode_checked(cx, &self.c, &j)?,
                        }
                    }
                }
            }
            Err(e) => Err(vec![e]),
        };
        Ok((decoded, quoted, span))
    }

    /// Decodes `j` at `ty` with its quotes not yet checked, keeping them in `quoted`.
    fn shape(
        &self,
        cx: &mut Cx<'_>,
        j: Value,
        ty: u32,
        quoted: &mut Option<Quoted>,
    ) -> Result<Result<Value, Vec<String>>, RtError> {
        match crate::json::decode_quoted(cx.p, cx.heap, &j, ty, QuoteMode::Shape(Vec::new())) {
            Ok((Ok(v), mode)) => {
                let strings = match mode {
                    QuoteMode::Shape(list) => list,
                    _ => Vec::new(),
                };
                *quoted = Some((j, ty, strings));
                Ok(Ok(v))
            }
            Ok((Err(v), _)) => Ok(Err(v)),
            Err(f) => Err(util::fault(&self.c, f, self.labels)),
        }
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

impl ModelTask {
    fn advance(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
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
            (St::Finishing(v), Resume::Charged) => Ok(self.done(v)),
            (St::BeginningRefinement, Resume::RefinementBegan(started)) => {
                let n = self.job.began(cx, &self.c, *started)?;
                self.next(n)
            }
            (St::ReadingLocked(text), Resume::Charged) => {
                let r = self.reply(text.clone(), text, None, None);
                let n = self.job.reply(cx, &self.c, r)?;
                self.next(n)
            }
            (St::Calling | St::CommittingRefinement, Resume::Value(v)) => {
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
}

impl Task for ModelTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        let result = self.advance(cx, input);
        if self.is_refinement() {
            result.map_err(|mut error| {
                error.value = error.value.with_labels(self.labels);
                error
            })
        } else {
            result
        }
    }

    fn catches(&self) -> bool {
        true
    }
}
