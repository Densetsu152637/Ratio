//! The task every model-asking built-in runs as: requests, structured replies and repairs.
//!
//! A [`Job`] says what to ask and what to make of the replies; [`ModelTask`] does the rest the
//! same way for every built-in:
//!
//! 1. **Secrecy.** The labels of every argument and every reply accumulate; a request that
//!    holds any in a frame whose `sees` lacks `secrets` is refused (`Denied { by: sees }`)
//!    before it is made. Refined results preserve field-specific reply labels.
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
//! 7. **Refinement.** A verified begin supplies the snapshot for a required constrained
//!    request. The job reads the entire locked reply and keeps its labels on the fields it
//!    controls. A commit result reaches the job after host verification.

use std::sync::Arc;

use ratio_ir::Loc;

mod task;

pub(crate) use task::ModelTask;

use super::quote::Plan;
use super::util;
use super::{Effect, Fork, ModelSpec};
use crate::builtins::{HostStep, Resume, Task, TaskStep};
use crate::commitments::refinement::VerifiedBegin;
use crate::error::RtError;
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
    /// A snapshot-bound constrained reply, read whole by the job.
    Locked { schema: String, digest: [u8; 32] },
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
    /// The most output tokens to ask for, in place of what the call's options say.
    pub max_tokens: Option<u64>,
    /// `lower: two_call`: the free call made before this request, whose reply it then
    /// receives as data.
    pub draft: Option<Box<Draft>>,
    /// The loop watch of `model.generate_watched`.
    pub watch: Option<crate::host::LoopWatch>,
}

/// The free call of a `two_call` lowering: the prompt without its schema.
#[derive(Clone, Debug)]
pub(crate) struct Draft {
    pub rendered: Rendered,
    pub work: u64,
    pub tokens: u64,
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
            max_tokens: None,
            draft: None,
            watch: None,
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
            max_tokens: None,
            draft: None,
            watch: None,
        }
    }
}

/// What a job asks for next.
#[derive(Debug)]
pub(crate) enum Next {
    Ask(Req),
    /// Issue an internal refinement operation at the model task's site.
    Host(HostStep),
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
    /// The loop a watched request's reasoning was found in. A reply to a request that was
    /// stopped for it has no text and no value.
    pub signal: Option<crate::host::LoopSignal>,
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
    /// An authenticated refinement snapshot from the host.
    fn began(
        &mut self,
        _cx: &mut Cx<'_>,
        c: &Ctx,
        _started: VerifiedBegin,
    ) -> Result<Next, RtError> {
        Err(util::invalid(
            c,
            "an unexpected refinement begin",
            Labels::NONE,
        ))
    }
    /// A callback, construct, or verified refinement commit result.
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
    /// A custom decoder that can fail with a runtime error outside schema validation.
    fn decode_checked(
        &self,
        cx: &mut Cx<'_>,
        c: &Ctx,
        j: &Value,
    ) -> Result<Result<Value, Vec<String>>, RtError> {
        Ok(self.decode(cx, c, j))
    }
    /// Checks a decoded reply: its violations (repaired like a schema's).
    fn check(&self, _c: &Ctx, _v: &Value) -> Vec<String> {
        Vec::new()
    }
    /// How many repairs a structured request may make.
    fn repairs(&self) -> u32 {
        0
    }
    /// Whether every request it asks draws on the one allowance of `repairs`, rather than each
    /// question having its own.
    fn shares_repairs(&self) -> bool {
        false
    }
    /// Steps for work the job did itself (comparisons), charged before its result is given.
    fn extra_steps(&self) -> u64 {
        0
    }
    /// For a custom decoding whose reply holds quotes: the part of the reply that does, and
    /// its type. The job keeps the rest for [`Job::reply`], which receives that part decoded.
    fn quoted_part(
        &mut self,
        _cx: &mut Cx<'_>,
        _j: &Value,
    ) -> Option<Result<(Value, u32), Vec<String>>> {
        None
    }
    /// What the reply's quotes are checked against, when its type holds a `Quote`.
    fn quotes(&self) -> Option<Arc<Plan>> {
        None
    }
}

/// The most candidate positions the reply is searched at for its first JSON value.
const CANDIDATES: usize = 32;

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
