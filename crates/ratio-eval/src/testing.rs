//! The test runner and the testing host (slice T): what `ratio test`,
//! `imperium harness test` and `harnesses.check` with `test: true` all run, through
//! [`run`].
//!
//! **The test build.** A program lowered with its tests ([`ratio_ir::lower_tests`]) holds each
//! `test "name" { … }` block as a nullary function of its module, marked
//! [`ratio_ir::Item::test`]: it sees the module's private items, and no package hash or site id
//! changes. [`run`] collects a package's tests in the canonical module order (modules by path),
//! then source order, names a test of a module other than the package's entry
//! `<module path>::<name>`, and runs each as the entry of a session at the path `test@<index>`:
//! chapter 07's default limits, no budget but what its `with` blocks set, unattended (so
//! `session.ask` and `think.clarify` raise `Question`), `sees` only `secrets`, and the seed
//! `sha256("ratio-test" ‖ build hash ‖ name)`.
//!
//! **The testing host** ([`TestingHost`]) answers every effect from the test's own script: a
//! [`ScriptedHost`] with strict branches, instant timers and its wall clock reset to
//! 2026-01-01T00:00:00Z, plus the script operations (`eval.script_model`,
//! `eval.script_tool`), the fixture reader and the golden store ([`files`]). Tools never run:
//! a tool call with no scripted result fails the test. No other host answers the script
//! operations, and the interpreter refuses them unless the evaluation carries the test flag,
//! which only [`run`] sets.
//!
//! **Outcome.** A test passes when it returns, the script answered every call, every
//! `eval.expect` passed, every `eval.golden` matched and, with `strict_script`, every scripted
//! reply was used; and when its replay agrees: each test runs in record mode into an
//! in-memory tape, then again from that tape under a permuted completion order, and the
//! outcome, the step total and every recorded decision must agree, else it fails as
//! `nondeterministic`.

pub mod files;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::frame::{Card, FrameCtx, Location, Scope, Sees, SeesItem, Session};
use crate::host::{
    ApprovalRequest, ChatRequest, ConvId, ConvSelector, Countable, DeniedBy, Digest, EffectCtx,
    EffectKey, Finish, FrameOutcome, Host, HostError, HostFuture, Labelled, ModelCard, ModelRef,
    ModelRequest, ModelResponse, ModelStream, Operation, RatioEvent, TokenLogprob, ToolClass,
    ToolInvocation, ToolOutcome, Usage,
};
use crate::labels::Labels;
use crate::machine::Outcome;
use crate::scripted::{Scripted, ScriptedHost};
use crate::tape::{RecordOptions, Tape, TapeHost};
use crate::value::{Repr, Value};
use crate::{CancelToken, Entry, Limits, Prepared};

pub use files::TestFiles;

/// The label a scripted reply with `secret: true` carries: the test label source.
pub const TEST_LABEL: Labels = Labels::source(0);

/// The most lines a golden mismatch's diff shows.
pub const DIFF_LINES: usize = 200;

/// The redaction key of the tapes the runner records (they never leave the run unless kept).
const TAPE_KEY: [u8; 32] = [0x7e; 32];

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn invalid(message: impl Into<String>) -> HostError {
    HostError::Invalid {
        message: message.into(),
    }
}

// ---- the testing host ----

mod checkpoint;
mod ledger;

use ledger::{Attempts, History, Kind};

/// A scripted tool result (`eval.script_tool`).
#[derive(Clone, Debug)]
struct ToolScript {
    /// `(argument, its JSON text)` pairs the call's arguments must contain.
    when: Option<Vec<(String, String)>>,
    result: Result<Value, HostError>,
    fingerprint: String,
}

type ToolQueues = Arc<HashMap<String, Vec<Arc<ToolScript>>>>;
type DeclaredTools = Arc<std::collections::HashSet<String>>;

#[derive(Default)]
struct Record {
    tools: ToolQueues,
    /// The tools a test has scripted (`eval.script_tool`, even with no results): what
    /// `tools.has` answers `true` for.
    declared: DeclaredTools,
    expectations: Vec<(String, bool)>,
    /// Golden mismatches: the name and the diff.
    mismatches: Vec<(String, String)>,
    /// Calls the script could not answer.
    failures: Vec<String>,
    /// `eval.score` and `eval.label` records, in order.
    scores: Vec<(String, f64)>,
    labels: Vec<(String, String)>,
}

/// A headless task a suite run answers from: `eval.task`, `eval.is_headless`, and
/// `eval.fixture` from the task's `ratio_fixtures`; `eval.golden` records and returns `true`.
#[derive(Clone, Debug)]
pub struct HeadlessTask {
    pub id: String,
    pub text: String,
    /// The task's line, as JSON text (`EvalTask.raw`).
    pub raw: String,
    /// `ratio_fixtures`: each fixture's name and JSON text.
    pub fixtures: Vec<(String, String)>,
}

/// What a run used, as the testing host counted it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counted {
    pub model_calls: u64,
    pub tool_calls: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Micro-units of money.
    pub cost: u64,
}

/// The host a test runs against (see the module documentation).
pub struct TestingHost {
    inner: Arc<ScriptedHost>,
    p: Arc<Prepared>,
    files: TestFiles,
    update_golden: bool,
    simulated_goldens: Option<Mutex<HashMap<String, String>>>,
    audit: Option<Arc<Attempts>>,
    prompt_history: Option<History>,
    replaying_prefix: AtomicBool,
    cache_reactivation: AtomicBool,
    missing_prompt: AtomicBool,
    rec: Mutex<Record>,
    model_calls: AtomicU64,
    tool_calls: AtomicU64,
    tokens: AtomicU64,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    cost: AtomicU64,
    headless: Option<HeadlessTask>,
    /// Fixture text read so far ([`MAX_FIXTURE_TOTAL`]).
    fixture_bytes: AtomicU64,
}

/// The most fixture text one test (or suite run) reads in all: four fixtures of the largest
/// size. A fixture's value is built before the machine's heap sees it, so this bounds the
/// memory fixtures take to a constant factor of it, however often a test reads them.
pub const MAX_FIXTURE_TOTAL: u64 = 64 * 1024 * 1024;

impl std::fmt::Debug for TestingHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TestingHost")
    }
}

impl TestingHost {
    /// A testing host for a session rooted at `root` with `scope`, for program `p`, with the
    /// turn's seed `seed`, the package's fixtures and goldens, and whether goldens are written.
    #[must_use]
    pub fn new(
        p: &Arc<Prepared>,
        root: &str,
        scope: Scope,
        seed: [u8; 32],
        files: TestFiles,
        update_golden: bool,
    ) -> TestingHost {
        let inner = ScriptedHost::new(root, scope).with_seed(seed);
        // Answers come in program order when recorded (no jitter); the replay permutes them.
        inner.strict_branches().instant_timer().reset_clock();
        inner.load(p);
        TestingHost {
            inner: Arc::new(inner),
            p: Arc::clone(p),
            files,
            update_golden,
            simulated_goldens: None,
            audit: None,
            prompt_history: None,
            replaying_prefix: AtomicBool::new(false),
            cache_reactivation: AtomicBool::new(false),
            missing_prompt: AtomicBool::new(false),
            rec: Mutex::new(Record::default()),
            model_calls: AtomicU64::new(0),
            tool_calls: AtomicU64::new(0),
            tokens: AtomicU64::new(0),
            input_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            cost: AtomicU64::new(0),
            headless: None,
            fixture_bytes: AtomicU64::new(0),
        }
    }

    /// The host answering a headless suite run of `task` instead of a test.
    #[must_use]
    pub fn headless(mut self, task: HeadlessTask) -> TestingHost {
        self.headless = Some(task);
        self
    }

    /// What the run used so far.
    #[must_use]
    pub fn counted(&self) -> Counted {
        Counted {
            model_calls: self.model_calls.load(Ordering::SeqCst),
            tool_calls: self.tool_calls.load(Ordering::SeqCst),
            input_tokens: self.input_tokens.load(Ordering::SeqCst),
            output_tokens: self.output_tokens.load(Ordering::SeqCst),
            cost: self.cost.load(Ordering::SeqCst),
        }
    }

    /// The run's `eval.score`s, `eval.label`s and `eval.expect`s, in order, and the calls its
    /// script could not answer.
    #[must_use]
    pub fn recorded(&self) -> RunNotes {
        let r = self.report();
        RunNotes {
            scores: r.scores,
            labels: r.labels,
            expectations: r.expectations,
            failures: r.failures,
        }
    }

    fn count(&self, usage: Usage) {
        self.tokens.fetch_add(
            usage.input_tokens.saturating_add(usage.output_tokens),
            Ordering::SeqCst,
        );
        self.input_tokens
            .fetch_add(usage.input_tokens, Ordering::SeqCst);
        self.output_tokens
            .fetch_add(usage.output_tokens, Ordering::SeqCst);
        self.cost.fetch_add(usage.cost, Ordering::SeqCst);
    }

    /// The session the test runs in.
    #[must_use]
    pub fn session(&self) -> Session {
        self.inner.session()
    }

    /// The scripted host underneath.
    #[must_use]
    pub fn scripted(&self) -> &ScriptedHost {
        &self.inner
    }

    fn json_text(&self, v: &Value) -> String {
        let mut out = String::new();
        crate::json::write(&self.p, v, &mut out);
        out
    }

    /// The name of a variant value.
    fn variant(&self, v: &Value) -> Option<(String, Option<Value>)> {
        let (e, i, payload) = match &v.repr {
            Repr::Variant(e, i, _) => (*e, *i, None),
            Repr::VariantP(d) => (d.enum_, d.index, Some(d.payload.clone())),
            // A reply scripted in JSON (a suite task's `ratio_fixtures.model`) names it.
            Repr::Str(s) => return Some((s.as_str().to_owned(), None)),
            _ => return None,
        };
        let name = self
            .p
            .enums
            .get(e as usize)?
            .variants
            .get(i as usize)?
            .name
            .to_string();
        Some((name, payload))
    }

    fn present(v: &Value, name: &str) -> Option<Value> {
        v.field(name).filter(|f| !f.is_none())
    }

    /// A non-negative `Int` field as a `u32`.
    fn index(v: &Value, name: &str) -> Result<Option<u32>, HostError> {
        match Self::present(v, name) {
            None => Ok(None),
            Some(f) => f
                .as_int()
                .and_then(|i| u32::try_from(i).ok())
                .map(Some)
                .ok_or_else(|| invalid(format!("a scripted reply's `{name}` must be 0 or more"))),
        }
    }

    /// The error a scripted reply's `error` fails the call with.
    fn scripted_error(&self, v: &Value) -> Result<HostError, HostError> {
        let (kind, payload) = self
            .variant(v)
            .ok_or_else(|| invalid("a scripted reply's `error` must be an ErrorKind"))?;
        let message = format!("scripted `{kind}`");
        Ok(match kind.as_str() {
            "ModelFailed" | "SchemaMismatch" => HostError::ModelFailed {
                message: Labelled::plain(message),
            },
            "ToolFailed" => HostError::ToolFailed {
                message: Labelled::plain(message),
                data: Value::unit(),
            },
            "RateLimited" => HostError::RateLimited { message },
            "Timeout" => HostError::Timeout { message },
            "NotFound" => HostError::NotFound { message },
            "Invalid" => HostError::Invalid { message },
            "Unsupported" => HostError::Unsupported { message },
            "Denied" => {
                let by = payload
                    .and_then(|p| p.field("by"))
                    .and_then(|b| self.variant(&b))
                    .and_then(|(n, _)| denied_by(&n))
                    .unwrap_or(DeniedBy::Rule);
                HostError::Denied { by, message }
            }
            other => {
                return Err(invalid(format!(
                    "a scripted reply cannot fail with `{other}` (a host never raises it)"
                )));
            }
        })
    }

    /// One `ScriptedReply` record as the scripted host's reply.
    #[allow(
        clippy::too_many_lines,
        reason = "a match with one arm per scripted reply kind"
    )]
    fn scripted_reply(&self, v: &Value) -> Result<Scripted, HostError> {
        let when = Self::present(v, "when").map(|w| w.as_text().unwrap_or_default().to_owned());
        if Self::present(v, "tool_calls")
            .and_then(|t| t.elements())
            .is_some_and(|t| !t.is_empty())
        {
            return Err(invalid(
                "a scripted reply's `tool_calls` cannot be answered yet: the testing host does not script tool calls (`HOST_API_VERSION` 5 carries them; `ScriptedHost` scripts them with `Scripted::with_tool_calls`)",
            ));
        }
        let text = Self::present(v, "text").map(|t| t.as_text().unwrap_or_default().to_owned());
        let json = Self::present(v, "json").map(|j| self.json_text(&j));
        let secret = Self::present(v, "secret").and_then(|s| s.as_bool()) == Some(true);
        let labels = if secret { TEST_LABEL } else { Labels::NONE };
        let error = Self::present(v, "error");
        let answer = match (text, json, error) {
            (_, _, Some(e)) => Err(self.scripted_error(&e)?),
            (Some(_), Some(_), None) => {
                return Err(invalid("a scripted reply gives `text` or `json`, not both"));
            }
            (Some(t), None, None) | (None, Some(t), None) => Ok(Labelled::new(t, labels)),
            (None, None, None) => Ok(Labelled::new(String::new(), labels)),
        };
        let usage = match Self::present(v, "usage") {
            None => None,
            Some(u) => {
                let n = |name: &str| {
                    u.field(name)
                        .and_then(|x| x.as_int())
                        .and_then(|x| u64::try_from(x).ok())
                        .ok_or_else(|| {
                            invalid(format!("a scripted usage's `{name}` must be 0 or more"))
                        })
                };
                let cost = match u.field("cost").filter(|c| !c.is_none()).map(|c| c.repr) {
                    None => 0,
                    // Micro-units, in JSON.
                    Some(Repr::Money(m) | Repr::Int(m)) => u64::try_from(m)
                        .map_err(|_| invalid("a scripted usage's `cost` must be 0 or more"))?,
                    Some(_) => return Err(invalid("a scripted usage's `cost` must be Money")),
                };
                Some(Usage {
                    input_tokens: n("input")?,
                    output_tokens: n("output")?,
                    cost,
                })
            }
        };
        let tokens = match Self::present(v, "tokens").and_then(|t| t.elements()) {
            None => None,
            Some(items) => {
                let mut out = Vec::with_capacity(items.len());
                for t in items {
                    let pair = |x: &Value| {
                        (
                            x.field("token")
                                .and_then(|s| s.as_text().map(str::to_owned))
                                .unwrap_or_default(),
                            x.field("logprob").and_then(|l| l.as_float()).unwrap_or(0.0),
                        )
                    };
                    let (token, logprob) = pair(&t);
                    let top = t
                        .field("top")
                        .and_then(|l| l.elements())
                        .unwrap_or_default()
                        .iter()
                        .map(pair)
                        .collect();
                    out.push(TokenLogprob {
                        token,
                        logprob,
                        top,
                    });
                }
                let joined: String = out.iter().map(|t| t.token.as_str()).collect();
                if let Ok(text) = &answer
                    && joined != text.value
                {
                    return Err(invalid(
                        "a scripted reply's `tokens` must concatenate to its text",
                    ));
                }
                Some(out)
            }
        };
        let finish = match Self::present(v, "finish").and_then(|f| self.variant(&f)) {
            None => Finish::Done,
            Some((name, _)) => match name.as_str() {
                "stop" => Finish::Done,
                "length" => Finish::MaxTokens,
                "cancelled" => Finish::Cancelled,
                other => {
                    return Err(invalid(format!(
                        "a scripted reply cannot finish as `{other}` (the testing host scripts no tool calls)"
                    )));
                }
            },
        };
        Ok(Scripted {
            when,
            attempt: Self::index(v, "attempt")?,
            sample: Self::index(v, "sample")?,
            answer,
            usage,
            count_input: true,
            tokens,
            finish,
            tool_calls: Vec::new(),
        })
    }

    /// Scripts the model from JSON: a list of `ScriptedReply` objects (a suite task's
    /// `ratio_fixtures.model`; `error` and `finish` by name, `usage.cost` in micro-units).
    ///
    /// # Errors
    ///
    /// `Invalid` for text that is not such a list.
    pub fn script_json(&self, replies: &str) -> Result<(), HostError> {
        let v = crate::json::parse(&crate::Heap::unmetered(), replies, Labels::NONE)
            .map_err(|_| invalid("scripted replies must be a JSON list"))?;
        let items = v
            .elements()
            .ok_or_else(|| invalid("scripted replies must be a JSON list"))?;
        let mut parsed = Vec::with_capacity(items.len());
        for item in &items {
            parsed.push(self.scripted_reply(&json_record(item)?)?);
        }
        for r in parsed {
            self.inner.script(r);
        }
        Ok(())
    }

    /// `eval.script_model(replies)`.
    fn script_model(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let replies = arg(args, "replies")
            .and_then(Value::elements)
            .ok_or_else(|| invalid("`eval.script_model` takes a list of replies"))?;
        let parsed = replies
            .iter()
            .map(|r| self.scripted_reply(r))
            .collect::<Result<Vec<_>, _>>()?;
        for r in parsed {
            self.inner.script(r);
        }
        Ok(Value::unit())
    }

    /// `eval.script_tool(name, replies)`.
    fn script_tool(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let tool = arg(args, "name")
            .and_then(Value::as_text)
            .ok_or_else(|| invalid("`eval.script_tool` takes a tool name"))?
            .to_owned();
        let replies = arg(args, "replies")
            .and_then(Value::elements)
            .ok_or_else(|| invalid("`eval.script_tool` takes a list of results"))?;
        let mut parsed = Vec::with_capacity(replies.len());
        for r in &replies {
            let when = match Self::present(r, "when") {
                None => None,
                Some(w) => match &w.repr {
                    Repr::Json(j) => match &j.node {
                        crate::value::Json::Object(entries) => Some(
                            entries
                                .iter()
                                .map(|(k, v)| {
                                    (
                                        k.as_text().unwrap_or_default().to_owned(),
                                        self.json_text(v),
                                    )
                                })
                                .collect(),
                        ),
                        _ => {
                            return Err(invalid(
                                "a scripted tool result's `when` must be an object",
                            ));
                        }
                    },
                    _ => return Err(invalid("a scripted tool result's `when` must be an object")),
                },
            };
            let ok = r.field("ok").and_then(|o| o.as_bool()).unwrap_or(false);
            let text = r
                .field("text")
                .and_then(|t| t.as_text().map(str::to_owned))
                .unwrap_or_default();
            let result = if ok {
                Ok(Value::text(&text))
            } else {
                match Self::present(r, "denied").and_then(|d| self.variant(&d)) {
                    Some((by, _)) => Err(HostError::Denied {
                        by: denied_by(&by).unwrap_or(DeniedBy::Rule),
                        message: text.clone(),
                    }),
                    None => Err(HostError::ToolFailed {
                        message: Labelled::plain(text.clone()),
                        data: Value::unit(),
                    }),
                }
            };
            parsed.push(Arc::new(ToolScript {
                fingerprint: format!("{ok}|{text}|{:?}", result.as_ref().err()),
                when,
                result,
            }));
        }
        let mut rec = lock(&self.rec);
        Arc::make_mut(&mut rec.declared).insert(tool.clone());
        Arc::make_mut(&mut rec.tools)
            .entry(tool)
            .or_default()
            .extend(parsed);
        Ok(Value::unit())
    }

    /// The scripted result of a tool call (the `eval.script_tool` row).
    fn take_tool(&self, call: &ToolInvocation, key: &EffectKey) -> Result<Value, HostError> {
        let args: Vec<(String, String)> = call
            .args
            .iter()
            .map(|(n, v)| (n.to_string(), self.json_text(v)))
            .collect();
        let fits = |s: &ToolScript| {
            s.when.as_ref().is_none_or(|w| {
                w.iter()
                    .all(|(k, v)| args.iter().any(|(n, a)| n == k && a == v))
            })
        };
        let branch = crate::host::guard_in_branch(key);
        let mut rec = lock(&self.rec);
        let queue = Arc::make_mut(&mut rec.tools)
            .entry(call.tool.to_string())
            .or_default();
        let chosen = if branch {
            let named: Vec<usize> = (0..queue.len())
                .filter(|&i| queue[i].when.is_some() && fits(&queue[i]))
                .collect();
            match named.as_slice() {
                [] => None,
                [first, rest @ ..] => {
                    if rest
                        .iter()
                        .any(|&i| queue[i].fingerprint != queue[*first].fingerprint)
                    {
                        let why = format!(
                            "several different scripted results match a call of `{}` in the concurrent branch `{}`: script this call with `when`",
                            call.tool, key.branch
                        );
                        rec.failures.push(why.clone());
                        return Err(invalid(why));
                    }
                    Some(*first)
                }
            }
        } else {
            (0..queue.len()).find(|&i| fits(&queue[i]))
        };
        if let Some(i) = chosen {
            let script = queue.remove(i);
            return Arc::unwrap_or_clone(script).result;
        }
        let why = if branch {
            format!(
                "no scripted result for `{}` in the concurrent branch `{}`: script this call with `when`",
                call.tool, key.branch
            )
        } else {
            format!("no scripted result for `{}`", call.tool)
        };
        rec.failures.push(why.clone());
        Err(invalid(why))
    }

    /// `eval.fixture(name)` in a test.
    fn fixture(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let name = arg(args, "name")
            .and_then(Value::as_text)
            .unwrap_or_default();
        let text = files::fixture(&self.files, name)?;
        let total = self
            .fixture_bytes
            .fetch_add(text.len() as u64, Ordering::SeqCst)
            .saturating_add(text.len() as u64);
        if total > MAX_FIXTURE_TOTAL {
            return Err(invalid(format!(
                "a test may read at most {MAX_FIXTURE_TOTAL} bytes of fixtures in all"
            )));
        }
        crate::json::parse(&crate::Heap::unmetered(), &text, Labels::NONE).map_err(|f| {
            invalid(format!(
                "fixture `{name}` is not JSON within the limits: {}",
                match f {
                    crate::value::Fault::Invalid(m) => m,
                    crate::value::Fault::Depth => "nested too deeply".to_owned(),
                    crate::value::Fault::TooLarge(what) => format!("too large ({what})"),
                    crate::value::Fault::Heap => "too large".to_owned(),
                }
            ))
        })
    }

    /// `eval.golden(name, value)` in a test.
    fn golden(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let name = arg(args, "name")
            .and_then(Value::as_text)
            .unwrap_or_default();
        let value = files::normalise(
            arg(args, "value")
                .and_then(Value::as_text)
                .unwrap_or_default(),
        );
        if let Some(goldens) = &self.simulated_goldens {
            if !files::valid_name(name) || !matches!(&self.files, TestFiles::Disk { .. }) {
                return Err(invalid("cannot simulate this golden update"));
            }
            lock(goldens).insert(name.to_owned(), value);
            return Ok(Value::bool(true));
        }
        if self.update_golden {
            files::write_golden(&self.files, name, &value)?;
            return Ok(Value::bool(true));
        }
        let matched = match files::golden(&self.files, name)? {
            Some(expected) if expected == value => true,
            Some(expected) => {
                let diff = files::line_diff(&expected, &value, DIFF_LINES);
                lock(&self.rec).mismatches.push((name.to_owned(), diff));
                false
            }
            None => {
                lock(&self.rec).mismatches.push((
                    name.to_owned(),
                    format!("no golden file `{name}` (run with --update-golden to write it)"),
                ));
                false
            }
        };
        Ok(Value::bool(matched))
    }

    /// The headless task's answers; `None` for what a test answers.
    fn headless_operation(&self, op: &Operation) -> Option<Result<Value, HostError>> {
        let task = self.headless.as_ref()?;
        let args = &op.args;
        let json = |text: &str| {
            crate::json::parse(&crate::Heap::unmetered(), text, Labels::NONE)
                .map_err(|_| invalid("a task's JSON could not be read"))
        };
        Some(match &*op.builtin {
            "eval.is_headless" => Ok(Value::bool(true)),
            "eval.task" => json(&task.raw).and_then(|raw| {
                Value::record(vec![
                    ("id", Value::text(&task.id)),
                    ("raw", raw),
                    ("text", Value::text(&task.text)),
                ])
                .map_err(|_| invalid("the task could not be built"))
            }),
            "eval.fixture" => {
                let name = arg(args, "name")
                    .and_then(Value::as_text)
                    .unwrap_or_default();
                match task.fixtures.iter().find(|(n, _)| n == name) {
                    Some((_, text)) => json(text),
                    None => Err(HostError::NotFound {
                        message: format!("no fixture `{name}` in the task"),
                    }),
                }
            }
            "eval.golden" => Ok(Value::bool(true)),
            "eval.script_model" | "eval.script_tool" => Err(invalid(format!(
                "`{}` is available only in `test` blocks",
                op.builtin
            ))),
            _ => return None,
        })
    }

    /// The engine operations a test answers itself; `None` for the rest.
    fn own_operation(&self, op: &Operation) -> Option<Result<Value, HostError>> {
        if let Some(r) = self.headless_operation(op) {
            return Some(r);
        }
        let args = &op.args;
        Some(match &*op.builtin {
            "eval.script_model" => self.script_model(args),
            "eval.script_tool" => self.script_tool(args),
            "eval.fixture" => self.fixture(args),
            "eval.golden" => self.golden(args),
            // The testing host's tool set is the tools the test has scripted: a tool is there
            // once `eval.script_tool` names it (an empty list of results suffices), and no
            // other is. Deterministic, and set by the test alone.
            "tools.has" if self.headless.is_none() => {
                let name = arg(args, "name")
                    .and_then(Value::as_text)
                    .unwrap_or_default();
                Ok(Value::bool(lock(&self.rec).declared.contains(name)))
            }
            "eval.expect" => {
                let cond = arg(args, "cond").and_then(Value::as_bool).unwrap_or(false);
                let name = arg(args, "name")
                    .and_then(Value::as_text)
                    .unwrap_or_default()
                    .to_owned();
                lock(&self.rec).expectations.push((name, cond));
                Ok(Value::bool(cond))
            }
            "eval.metric" => match arg(args, "value").and_then(Value::as_float) {
                Some(v) if v.is_nan() => Err(invalid("`eval.metric` of NaN")),
                _ => Ok(Value::unit()),
            },
            "eval.score" => match arg(args, "value").and_then(Value::as_float) {
                Some(v) if (0.0..=1.0).contains(&v) => {
                    let name = arg(args, "name")
                        .and_then(Value::as_text)
                        .unwrap_or_default()
                        .to_owned();
                    lock(&self.rec).scores.push((name, v));
                    Ok(Value::unit())
                }
                _ => Err(invalid("`eval.score` takes a value in 0..1")),
            },
            "eval.label" => {
                let text = |n: &str| {
                    arg(args, n)
                        .and_then(Value::as_text)
                        .unwrap_or_default()
                        .to_owned()
                };
                lock(&self.rec).labels.push((text("key"), text("value")));
                Ok(Value::unit())
            }
            // The audited conversions: a test's own trust sites, recorded on its tape as any
            // engine records them, and answered with the value itself (its labels kept).
            "trust" | "as_task" => Ok(arg(args, "x").cloned().unwrap_or_else(Value::unit)),
            "eval.task" | "eval.tape" => Ok(Value::none()),
            "eval.is_headless" => Ok(Value::bool(false)),
            _ => return None,
        })
    }

    fn report(&self) -> Record {
        let rec = lock(&self.rec);
        let mut failures = self.inner.script_failures();
        failures.extend(rec.failures.iter().cloned());
        Record {
            tools: rec.tools.clone(),
            declared: rec.declared.clone(),
            expectations: rec.expectations.clone(),
            mismatches: rec.mismatches.clone(),
            failures,
            scores: rec.scores.clone(),
            labels: rec.labels.clone(),
        }
    }

    fn unconsumed(&self) -> usize {
        self.inner.unconsumed_replies()
            + lock(&self.rec).tools.values().map(Vec::len).sum::<usize>()
    }
}

/// A JSON object as a record of the same fields, its values converted alike, except `json`,
/// which stays JSON (what a `ScriptedReply` holds there).
fn json_record(v: &Value) -> Result<Value, HostError> {
    let bad = || invalid("a scripted reply in JSON could not be read");
    let Repr::Json(j) = &v.repr else {
        return Ok(v.clone());
    };
    Ok(match &j.node {
        crate::value::Json::Object(entries) => {
            let mut fields = Vec::with_capacity(entries.len());
            let keys: Vec<String> = entries
                .iter()
                .map(|(k, _)| k.as_text().unwrap_or_default().to_owned())
                .collect();
            for ((_, value), key) in entries.iter().zip(&keys) {
                let converted = if key == "json" {
                    value.clone()
                } else {
                    json_record(value)?
                };
                fields.push((key.as_str(), converted));
            }
            Value::record(fields).map_err(|_| bad())?
        }
        crate::value::Json::Array(_) => {
            let items = v.elements().unwrap_or_default();
            let converted = items
                .iter()
                .map(json_record)
                .collect::<Result<Vec<_>, _>>()?;
            Value::list(converted).map_err(|_| bad())?
        }
        crate::value::Json::Null => Value::none(),
        crate::value::Json::Bool(b) => Value::bool(*b),
        crate::value::Json::Int(i) => Value::int(*i),
        crate::value::Json::Float(f) => Value::float(*f),
        crate::value::Json::Str(s) => Value::text(s.as_str()),
    })
}

/// What a run recorded through the `eval` built-ins ([`TestingHost::recorded`]).
#[derive(Clone, Debug, Default)]
pub struct RunNotes {
    pub scores: Vec<(String, f64)>,
    pub labels: Vec<(String, String)>,
    pub expectations: Vec<(String, bool)>,
    pub failures: Vec<String>,
}

fn arg<'a>(args: &'a [(Arc<str>, Value)], name: &str) -> Option<&'a Value> {
    args.iter().find(|(n, _)| &**n == name).map(|(_, v)| v)
}

fn denied_by(name: &str) -> Option<DeniedBy> {
    [
        DeniedBy::Rule,
        DeniedBy::Mode,
        DeniedBy::Floor,
        DeniedBy::User,
        DeniedBy::Hook,
        DeniedBy::Profile,
        DeniedBy::Attenuation,
        DeniedBy::Unattended,
        DeniedBy::Secrecy,
        DeniedBy::Sees,
    ]
    .into_iter()
    .find(|d| d.name() == name)
}

impl Host for TestingHost {
    fn generate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.start(&cx.key, Kind::Model);
        let key = self.audit.as_ref().map(|_| cx.key.clone());
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        let fut = Arc::clone(&self.inner).generate(frame, cx, req);
        Box::pin(async move {
            let r = fut.await;
            if let Some((audit, key)) = self.audit.as_ref().zip(key) {
                audit.model(&key, &r);
            }
            if let Ok(resp) = &r {
                self.count(resp.usage);
            }
            r
        })
    }

    fn stream(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        req: ModelRequest,
    ) -> Box<dyn ModelStream> {
        self.start(&cx.key, Kind::Stream);
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        Arc::clone(&self.inner).stream(frame, cx, req)
    }

    fn embed(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        texts: Vec<Labelled<String>>,
        model: Option<ModelRef>,
    ) -> HostFuture<Result<Vec<Vec<f32>>, HostError>> {
        self.start(&cx.key, Kind::Embed);
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        Arc::clone(&self.inner).embed(frame, cx, texts, model)
    }

    fn count_tokens(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: Option<EffectCtx>,
        model: ModelRef,
        what: Countable,
    ) -> HostFuture<Result<crate::host::TokenCount, HostError>> {
        if let Some(cx) = &cx {
            self.start(&cx.key, Kind::Count);
        }
        Arc::clone(&self.inner).count_tokens(frame, cx, model, what)
    }

    /// The test's models: a card the script set; else a model named `local` or `local:<name>`
    /// is a local scripted model (a secret may reach it), and any other a hosted one (a secret
    /// never reaches it); all priced at zero (so a cost budget admits them; a scripted
    /// `usage.cost` is what a call is charged).
    fn resolve_model(&self, frame: &FrameCtx, model: &ModelRef) -> Result<ModelCard, HostError> {
        self.inner.resolve_model(frame, model).or_else(|_| {
            let local = &*model.0 == "local" || model.0.starts_with("local:");
            let card = ModelCard {
                name: Arc::clone(&model.0),
                location: if local {
                    Location::Local
                } else {
                    Location::Cloud
                },
                card: Card {
                    max_output: None,
                    window: None,
                    prices: Some(crate::frame::Prices {
                        input: 0,
                        output: 0,
                    }),
                    local,
                    ..Card::default()
                },
            };
            // The scripted host underneath answers the call and enforces the engine's sink
            // from its own cards: it is given the card it would not otherwise know.
            self.inner.card(card.clone());
            Ok(card)
        })
    }

    fn call_tool(
        self: Arc<Self>,
        _: FrameCtx,
        cx: EffectCtx,
        call: ToolInvocation,
    ) -> HostFuture<Result<ToolOutcome, HostError>> {
        self.start(&cx.key, Kind::Tool);
        self.tool_calls.fetch_add(1, Ordering::SeqCst);
        let answer = self
            .take_tool(&call, &cx.key)
            .map(|value| ToolOutcome { value });
        if let Some(audit) = &self.audit {
            audit.tool(&cx.key, &answer);
        }
        Box::pin(std::future::ready(answer))
    }

    fn offers_ratio_tools(&self) -> bool {
        self.inner.offers_ratio_tools()
    }

    /// Every tool is `abort`: none runs, so none has work to drain.
    fn tool_class(&self, _: &FrameCtx, _: &str) -> ToolClass {
        ToolClass::abort(false)
    }

    fn is_secret_path(&self, frame: &FrameCtx, path: &str) -> bool {
        self.inner.is_secret_path(frame, path)
    }

    fn source_labels(&self, frame: &FrameCtx, builtin: &str, args: &[(Arc<str>, Value)]) -> Labels {
        self.inner.source_labels(frame, builtin, args)
    }

    fn conversation(&self, frame: &FrameCtx, which: ConvSelector) -> Result<ConvId, HostError> {
        self.inner.conversation(frame, which)
    }

    fn conversation_digest(&self, frame: &FrameCtx, conv: ConvId) -> Result<Digest, HostError> {
        self.inner.conversation_digest(frame, conv)
    }

    fn conversation_labels(&self, frame: &FrameCtx, conv: ConvId) -> Result<Labels, HostError> {
        self.inner.conversation_labels(frame, conv)
    }

    fn chat(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        conv: ConvId,
        req: ChatRequest,
    ) -> HostFuture<Result<ModelResponse, HostError>> {
        self.start(&cx.key, Kind::Chat);
        self.model_calls.fetch_add(1, Ordering::SeqCst);
        let Some(audit) = self.audit.clone() else {
            return Arc::clone(&self.inner).chat(frame, cx, conv, req);
        };
        let key = cx.key.clone();
        let future = Arc::clone(&self.inner).chat(frame, cx, conv, req);
        Box::pin(async move {
            let answer = future.await;
            audit.chat(&key, &answer);
            answer
        })
    }

    fn open_frame(&self, parent: &FrameCtx, child: &FrameCtx) -> Result<(), HostError> {
        self.inner.open_frame(parent, child)
    }

    fn close_frame(&self, frame: &FrameCtx, outcome: FrameOutcome) {
        self.inner.close_frame(frame, outcome);
    }

    fn operate(
        self: Arc<Self>,
        frame: FrameCtx,
        cx: EffectCtx,
        op: Operation,
    ) -> HostFuture<Result<Value, HostError>> {
        let question = crate::host::bridge::from_user(&op.builtin);
        if question
            && let Some(history) = self.prefix_prompts()
        {
            let answer = history
                .prompt_question(&cx.key)
                .unwrap_or_else(|| self.unchecked_prompt());
            return Box::pin(std::future::ready(answer));
        }
        let kind = if question {
            Kind::Question
        } else {
            Kind::Operation
        };
        self.start(&cx.key, kind);
        let answer = self
            .own_operation(&op)
            .unwrap_or_else(|| self.inner.operation_answer(&frame, &op));
        if let Some(audit) = &self.audit {
            if question {
                audit.question(&cx.key, &answer);
            } else {
                audit.operation(&cx.key, &answer);
            }
        }
        Box::pin(std::future::ready(answer))
    }

    fn approve(
        self: Arc<Self>,
        _: FrameCtx,
        cx: EffectCtx,
        req: ApprovalRequest,
    ) -> HostFuture<Result<bool, HostError>> {
        if let Some(history) = self.prefix_prompts() {
            let answer = history
                .prompt_approval(&cx.key)
                .unwrap_or_else(|| self.unchecked_prompt());
            return Box::pin(std::future::ready(answer));
        }
        self.start(&cx.key, Kind::Approval);
        let answer = self.inner.approval_answer(req);
        if let Some(audit) = &self.audit {
            audit.approval(&cx.key, &answer);
        }
        Box::pin(std::future::ready(answer))
    }

    fn now(&self) -> std::time::Instant {
        self.inner.now()
    }

    fn wall_clock(&self) -> crate::host::WallClock {
        // The scheduler reads the wall once to rebase restored cache expirations before
        // releasing the suffix. That housekeeping read leaves the next fixture reading intact.
        if self.cache_reactivation.swap(false, Ordering::AcqRel) {
            self.inner.peek_wall_clock()
        } else {
            self.inner.wall_clock()
        }
    }

    fn seed(&self) -> [u8; 32] {
        self.inner.seed()
    }

    fn timer(&self, at: std::time::Instant) -> HostFuture<()> {
        self.inner.timer(at)
    }

    fn emit(&self, frame: &FrameCtx, event: RatioEvent) -> Result<(), HostError> {
        self.inner.emit(frame, event)
    }
}

// ---- the runner ----

/// How [`run`] runs a package's tests.
#[derive(Clone, Debug)]
pub struct TestOptions {
    /// Only the tests whose reported name contains this text.
    pub filter: Option<String>,
    /// `eval.golden` writes its file and returns `true`.
    pub update_golden: bool,
    /// A test also fails when a scripted reply or tool result was not used.
    pub strict_script: bool,
    /// Where the package's fixtures and goldens are.
    pub files: TestFiles,
    /// Each test's limits (chapter 07's defaults).
    pub limits: Limits,
    /// Keep each test's recorded tape in its result.
    pub keep_tapes: bool,
    /// How many tests run at once (at least 1); the report is the same for any number.
    pub jobs: usize,
}

impl Default for TestOptions {
    fn default() -> Self {
        TestOptions {
            filter: None,
            update_golden: false,
            strict_script: false,
            files: TestFiles::None,
            limits: Limits::default(),
            keep_tapes: false,
            jobs: 1,
        }
    }
}

/// How a test ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TestOutcome {
    Passed,
    /// An expectation, a golden, the script or the replay failed it.
    Failed,
    /// It raised an error it did not catch.
    Error,
}

impl TestOutcome {
    /// The outcome as reports write it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            TestOutcome::Passed => "passed",
            TestOutcome::Failed => "failed",
            TestOutcome::Error => "error",
        }
    }
}

/// One test's result.
#[derive(Clone, Debug)]
pub struct TestResult {
    /// `name`, or `<module path>::<name>` for a test of a module other than the entry.
    pub name: String,
    pub outcome: TestOutcome,
    /// Why it did not pass: an `ErrorKind` name for an error, else `expectation`, `golden`,
    /// `script` or `nondeterministic`.
    pub kind: Option<String>,
    pub steps: u64,
    pub model_calls: u64,
    pub tool_calls: u64,
    pub tokens: u64,
    pub message: Option<String>,
    /// `file:line:column` of an uncaught error.
    pub site: Option<String>,
    /// The recorded tape, when kept.
    pub tape: Option<String>,
}

/// What [`run`] reports.
#[derive(Clone, Debug)]
pub struct TestReport {
    pub package: String,
    /// The test build's hash: `sha256` over the package's IR hash and its overlay's digest, in
    /// hexadecimal.
    pub build_hash: String,
    /// In module order (modules by path), then source order.
    pub tests: Vec<TestResult>,
    pub passed: usize,
    /// Tests that failed or raised.
    pub failed: usize,
}

/// Why [`run`] ran nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TestError {
    /// The program holds no package of that name.
    NoPackage(String),
    /// The program could not be prepared.
    Prepare(String),
}

impl std::fmt::Display for TestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TestError::NoPackage(p) => write!(f, "the program holds no package `{p}`"),
            TestError::Prepare(m) => write!(f, "the program could not be prepared: {m}"),
        }
    }
}

impl std::error::Error for TestError {}

fn quote(s: &str) -> String {
    let mut out = String::new();
    crate::json::quote(s, &mut out);
    out
}

impl TestReport {
    /// The report as JSON: `{ package, build_hash, tests: [{ name, outcome, kind?, steps,
    /// model_calls, tool_calls, tokens, message?, site? }], passed, failed }`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = format!(
            "{{\"package\":{},\"build_hash\":{},\"tests\":[",
            quote(&self.package),
            quote(&self.build_hash)
        );
        for (i, t) in self.tests.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            let _ = write!(
                out,
                "{{\"name\":{},\"outcome\":{}",
                quote(&t.name),
                quote(t.outcome.name())
            );
            if let Some(k) = &t.kind {
                let _ = write!(out, ",\"kind\":{}", quote(k));
            }
            let _ = write!(
                out,
                ",\"steps\":{},\"model_calls\":{},\"tool_calls\":{},\"tokens\":{}",
                t.steps, t.model_calls, t.tool_calls, t.tokens
            );
            if let Some(m) = &t.message {
                let _ = write!(out, ",\"message\":{}", quote(m));
            }
            if let Some(s) = &t.site {
                let _ = write!(out, ",\"site\":{}", quote(s));
            }
            out.push('}');
        }
        let _ = write!(
            out,
            "],\"passed\":{},\"failed\":{}}}",
            self.passed, self.failed
        );
        out
    }
}

/// One test to run.
struct Case {
    name: String,
    entry: Entry,
}

/// Runs the tests of package `package` of `program` (lowered with [`ratio_ir::lower_tests`]).
///
/// # Errors
///
/// When the program holds no such package, or cannot be prepared.
pub fn run(
    program: &ratio_ir::Program,
    package: &str,
    opts: &TestOptions,
) -> Result<TestReport, TestError> {
    let pk = program
        .packages
        .iter()
        .find(|p| p.name == package)
        .ok_or_else(|| TestError::NoPackage(package.to_owned()))?;
    let mut build = Vec::with_capacity(64);
    build.extend_from_slice(&pk.hash);
    // The closure hash folds in every package the entry imports, so editing one (a `--with`
    // package, say) changes the build hash and with it every test's seed.
    build.extend_from_slice(&pk.closure_hash);
    build.extend_from_slice(&pk.overlay_hash);
    let build_hash = ratio_check::sha256(&build);
    let p = crate::prepare(program).map_err(|e| TestError::Prepare(e.to_string()))?;
    let entry_module = pk.modules.first().copied();
    let mut modules = pk.modules.clone();
    modules.sort_by(|a, b| {
        program.modules[*a as usize]
            .path
            .cmp(&program.modules[*b as usize].path)
    });
    let mut cases = Vec::new();
    for m in modules {
        let module = &program.modules[m as usize];
        for item in module.items.iter().flatten() {
            let Some(test) = &item.test else {
                continue;
            };
            let name = if Some(m) == entry_module {
                test.clone()
            } else {
                format!("{}::{test}", module.path)
            };
            if opts.filter.as_deref().is_some_and(|f| !name.contains(f)) {
                continue;
            }
            if let Some(entry) = p.find_in(&module.package, &module.path, &item.name) {
                cases.push(Case { name, entry });
            }
        }
    }
    let results: Vec<Mutex<Option<TestResult>>> = cases.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let jobs = opts.jobs.clamp(1, cases.len().max(1));
    std::thread::scope(|s| {
        for _ in 0..jobs {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::SeqCst);
                    let Some(case) = cases.get(i) else {
                        break;
                    };
                    let r = run_one(&p, i, case, &build_hash, opts);
                    *lock(&results[i]) = Some(r);
                }
            });
        }
    });
    let tests: Vec<TestResult> = results
        .into_iter()
        .filter_map(|r| r.into_inner().unwrap_or_else(PoisonError::into_inner))
        .collect();
    let passed = tests
        .iter()
        .filter(|t| t.outcome == TestOutcome::Passed)
        .count();
    Ok(TestReport {
        package: package.to_owned(),
        build_hash: ratio_check::hex(&build_hash),
        failed: tests.len() - passed,
        tests,
        passed,
    })
}

/// The test's session scope: unattended, no budget, and `sees` only `secrets`, so a test can
/// hold a labelled value (a reply scripted `secret: true`) and check where it may go. A test
/// has no authority (every effect is the script's), so nothing is widened by it.
fn test_scope() -> Scope {
    let mut scope = Scope::session();
    scope.attended = false;
    scope.sees = Sees::NONE.with(SeesItem::Secrets);
    scope
}

/// What one evaluation of a test gave.
struct Ran {
    shown: String,
    raised: Option<(String, Option<String>, Option<String>)>,
    steps: u64,
}

fn ran(p: &Prepared, f: &crate::Finished) -> Ran {
    match &f.outcome {
        Outcome::Returned(v) => Ran {
            shown: format!("returned {}", crate::to_json_text(p, v)),
            raised: None,
            steps: f.steps,
        },
        Outcome::Raised(e) => {
            let site = e.value().field("site").map(|s| {
                format!(
                    "{}:{}:{}",
                    s.field("file")
                        .and_then(|f| f.as_text().map(str::to_owned))
                        .unwrap_or_default(),
                    s.field("line").and_then(|l| l.as_int()).unwrap_or(0),
                    s.field("column").and_then(|c| c.as_int()).unwrap_or(0)
                )
            });
            let kind = e.kind(p);
            Ran {
                shown: format!("raised {kind} {}", e.message().unwrap_or_default()),
                raised: Some((kind, e.message(), site)),
                steps: f.steps,
            }
        }
    }
}

fn evaluate(
    p: &Arc<Prepared>,
    entry: Entry,
    limits: Limits,
    host: &Arc<TestingHost>,
    tape: &Arc<TapeHost>,
) -> Result<crate::Finished, String> {
    let session = host.session();
    let eval = crate::evaluate_with(
        Arc::clone(p),
        entry,
        Vec::new(),
        limits,
        CancelToken::new(),
        &session,
        Arc::clone(tape) as Arc<dyn Host>,
    )
    .map_err(|e| format!("the test could not start: {e:?}"))?
    .with_tape(Arc::clone(tape) as Arc<dyn Tape>)
    .for_tests();
    Ok(crate::block_on(eval))
}

#[allow(
    clippy::too_many_lines,
    reason = "runs one test case through its set-up, run and check steps in order"
)]
fn run_one(
    p: &Arc<Prepared>,
    index: usize,
    case: &Case,
    build_hash: &[u8; 32],
    opts: &TestOptions,
) -> TestResult {
    let mut seed_input = b"ratio-test".to_vec();
    seed_input.extend_from_slice(build_hash);
    seed_input.extend_from_slice(case.name.as_bytes());
    let seed = ratio_check::sha256(&seed_input);
    let root = format!("test@{index}");
    let mut result = TestResult {
        name: case.name.clone(),
        outcome: TestOutcome::Passed,
        kind: None,
        steps: 0,
        model_calls: 0,
        tool_calls: 0,
        tokens: 0,
        message: None,
        site: None,
        tape: None,
    };
    let fail = |r: &mut TestResult, outcome: TestOutcome, kind: &str, message: String| {
        r.outcome = outcome;
        r.kind = Some(kind.to_owned());
        r.message = Some(message);
    };
    // Record.
    let host = Arc::new(TestingHost::new(
        p,
        &root,
        test_scope(),
        seed,
        opts.files.clone(),
        opts.update_golden,
    ));
    let Ok(record_opts) = RecordOptions::new(TAPE_KEY) else {
        fail(
            &mut result,
            TestOutcome::Error,
            "Invalid",
            "no tape key".to_owned(),
        );
        return result;
    };
    let tape = Arc::new(TapeHost::record(
        Arc::clone(&host) as Arc<dyn Host>,
        record_opts,
    ));
    let finished = match evaluate(p, case.entry, opts.limits, &host, &tape) {
        Ok(f) => f,
        Err(m) => {
            fail(&mut result, TestOutcome::Error, "Invalid", m);
            return result;
        }
    };
    let recorded = ran(p, &finished);
    let text = tape.tape();
    result.steps = recorded.steps;
    result.model_calls = host.model_calls.load(Ordering::SeqCst);
    result.tool_calls = host.tool_calls.load(Ordering::SeqCst);
    result.tokens = host.tokens.load(Ordering::SeqCst);
    if opts.keep_tapes {
        result.tape = Some(text.clone());
    }
    let report = host.report();
    let unconsumed = host.unconsumed();
    // Replay, under a permuted completion order, against a fresh testing host.
    let permute = u64::from_le_bytes(seed[8..16].try_into().unwrap_or([3; 8])) | 1;
    let replayed = {
        let fresh = Arc::new(TestingHost::new(
            p,
            &root,
            test_scope(),
            seed,
            opts.files.clone(),
            false,
        ));
        TapeHost::replay(
            Arc::clone(&fresh) as Arc<dyn Host>,
            &text,
            ReplayOptions {
                permute: Some(permute),
                ..ReplayOptions::default()
            },
        )
        .map_err(|e| e.to_string())
        .and_then(|t| evaluate(p, case.entry, opts.limits, &fresh, &Arc::new(t)))
        .map(|f| ran(p, &f))
    };
    // The outcome: the script first (it explains the errors it causes), then an uncaught error,
    // the goldens, the expectations, the unused script, and the replay.
    if let Some(why) = report.failures.first() {
        fail(&mut result, TestOutcome::Failed, "script", why.clone());
    } else if let Some((kind, message, site)) = &recorded.raised {
        result.outcome = TestOutcome::Error;
        result.kind = Some(kind.clone());
        result.message.clone_from(message);
        result.site.clone_from(site);
    } else if let Some((name, diff)) = report.mismatches.first() {
        fail(
            &mut result,
            TestOutcome::Failed,
            "golden",
            format!("golden `{name}` differs:\n{diff}"),
        );
    } else if let Some((name, _)) = report.expectations.iter().find(|(_, ok)| !ok) {
        fail(
            &mut result,
            TestOutcome::Failed,
            "expectation",
            format!("expectation `{name}` failed"),
        );
    } else if opts.strict_script && unconsumed > 0 {
        fail(
            &mut result,
            TestOutcome::Failed,
            "script",
            format!("{unconsumed} scripted replies or tool results were not used"),
        );
    }
    let divergence = match &replayed {
        Err(e) => Some(format!("its replay did not run: {e}")),
        Ok(r)
            if r.raised.as_ref().is_some_and(|(k, _, _)| k == "Replay")
                && recorded
                    .raised
                    .as_ref()
                    .is_none_or(|(k, _, _)| k != "Replay") =>
        {
            Some(format!("its replay diverged: {}", r.shown))
        }
        Ok(r) if r.shown != recorded.shown => Some(format!(
            "its replay ended differently: recorded `{}`, replayed `{}`",
            recorded.shown, r.shown
        )),
        Ok(r) if r.steps != recorded.steps => Some(format!(
            "its replay took {} steps, the recording {}",
            r.steps, recorded.steps
        )),
        Ok(_) => None,
    };
    if let (TestOutcome::Passed, Some(why)) = (result.outcome, divergence) {
        fail(&mut result, TestOutcome::Failed, "nondeterministic", why);
    }
    result
}
