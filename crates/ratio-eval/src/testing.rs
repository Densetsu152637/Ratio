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
//! `eval.script_tool`), scripted typed subagents (`eval.script_agent`) and the record of the
//! calls they received (`eval.agent_calls`), the fixture reader and the golden store ([`files`]). Tools never run:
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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use crate::Prepared;
use crate::frame::{Scope, Session};
use crate::host::{
    DeniedBy, EffectKey, Finish, Host, HostError, Labelled, TokenLogprob, ToolInvocation, Usage,
};
use crate::labels::Labels;
use crate::scripted::{Scripted, ScriptedHost};
use crate::value::{Repr, Value};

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

mod agents;
mod checkpoint;
#[cfg(test)]
mod clock_tests;
mod golden_updates;
mod intrinsics;
mod ledger;

use golden_updates::GoldenUpdates;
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
    /// The agent script and the typed subagent calls made (`eval.script_agent`).
    agents: Arc<agents::Agents>,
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
    golden_updates: Option<Mutex<GoldenUpdates>>,
    audit: Option<Arc<Attempts>>,
    prompt_history: Option<History>,
    replaying_prefix: AtomicBool,
    cache_reactivation: AtomicBool,
    wall_reads: AtomicU64,
    after_cache_done: AtomicU64,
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
            golden_updates: None,
            audit: None,
            prompt_history: None,
            replaying_prefix: AtomicBool::new(false),
            cache_reactivation: AtomicBool::new(false),
            wall_reads: AtomicU64::new(0),
            after_cache_done: AtomicU64::new(0),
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

    fn report(&self) -> Record {
        let rec = lock(&self.rec);
        let mut failures = self.inner.script_failures();
        failures.extend(rec.failures.iter().cloned());
        Record {
            tools: rec.tools.clone(),
            declared: rec.declared.clone(),
            agents: rec.agents.clone(),
            expectations: rec.expectations.clone(),
            mismatches: rec.mismatches.clone(),
            failures,
            scores: rec.scores.clone(),
            labels: rec.labels.clone(),
        }
    }

    fn unconsumed(&self) -> usize {
        let rec = lock(&self.rec);
        self.inner.unconsumed_replies()
            + rec.tools.values().map(Vec::len).sum::<usize>()
            + rec.agents.unconsumed()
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

// ---- the runner ----

mod budget_refusal;
mod cuts;
mod journal;
mod runner;

use runner::{Case, Ran, evaluate, ran, test_scope};
pub use runner::{TestError, TestOptions, TestOutcome, TestReport, TestResult, run};
