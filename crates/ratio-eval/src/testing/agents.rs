//! Scripted typed subagents (`eval.script_agent`) and the record of the calls made
//! (`eval.agent_calls`). The testing host answers `agents.spawn_as` and `agents.join_as`, the
//! two operations `agents.delegate_as` is made of, and records what each call asked from the
//! operation it receives, never from anything the program under test says about itself.

use std::sync::Arc;

use super::{Record, TestingHost, arg, denied_by, invalid, lock};
use crate::host::{DeniedBy, EffectKey, HostError, Operation};
use crate::value::Value;

/// The longest brief `eval.agent_calls` returns when the test names no other limit, in bytes.
const DEFAULT_BRIEF_BYTES: i64 = 4096;

/// How one scripted agent ends.
#[derive(Debug)]
enum Answer {
    /// The reports it submits, one per attempt; the last one is submitted again.
    Reports(Vec<Value>),
    /// The host refuses to start it.
    Refused(DeniedBy),
    /// Collecting its report fails.
    Failed(HostError),
}

/// One entry of `eval.script_agent`.
#[derive(Debug)]
struct AgentReply {
    label: Option<String>,
    answer: Answer,
    fingerprint: String,
}

/// One `agents.spawn_as` call, as the host received it.
#[derive(Clone, Debug)]
struct Call {
    reply: Option<Arc<AgentReply>>,
    group: Option<Value>,
    label: Option<Value>,
    brief: String,
    package: Option<Value>,
    agent: Option<Value>,
    model: Option<Value>,
    tier: Option<Value>,
    access: Option<Value>,
    tags: Vec<Value>,
    schema: Value,
    repairs: i64,
    attempts: usize,
    feedback: Vec<Value>,
}

/// A test's agent script and the calls made so far.
#[derive(Clone, Debug, Default)]
pub(super) struct Agents {
    queue: Vec<Arc<AgentReply>>,
    calls: Vec<Call>,
}

impl Agents {
    /// Scripted reports and endings the test never used.
    pub(super) fn unconsumed(&self) -> usize {
        let used = |c: &Call| match c.reply.as_deref().map(|r| &r.answer) {
            Some(Answer::Reports(reports)) => reports.len().saturating_sub(c.attempts),
            Some(Answer::Failed(_)) => usize::from(c.attempts == 0),
            Some(Answer::Refused(_)) | None => 0,
        };
        self.queue.len() + self.calls.iter().map(used).sum::<usize>()
    }
}

fn present(v: &Value, name: &str) -> Option<Value> {
    v.field(name).filter(|f| !f.is_none())
}

fn text_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_text)
}

fn list(items: Vec<Value>) -> Result<Value, HostError> {
    Value::list(items).map_err(|_| invalid("the agent calls are too large"))
}

fn record(fields: Vec<(&str, Value)>) -> Result<Value, HostError> {
    Value::record(fields).map_err(|_| invalid("the agent calls are too large"))
}

fn digest(text: &str) -> String {
    format!(
        "sha256:{}",
        crate::tape::hex(&ratio_check::sha256(text.as_bytes()))
    )
}

fn task_id(index: usize) -> String {
    format!("test-agent-{index}")
}

impl TestingHost {
    /// One `ScriptedAgentReply` record.
    fn agent_reply(&self, v: &Value) -> Result<AgentReply, HostError> {
        let one = present(v, "json");
        let many = present(v, "reports").and_then(|r| r.elements());
        let refused = present(v, "refused");
        let error = present(v, "error");
        let unfinished = present(v, "unfinished").and_then(|u| u.as_bool()) == Some(true);
        let given = [
            one.is_some(),
            many.is_some(),
            refused.is_some(),
            error.is_some(),
            unfinished,
        ];
        if given.iter().filter(|&&g| g).count() != 1 {
            return Err(invalid(
                "a scripted agent reply gives exactly one of `json`, `reports`, `refused`, `error` and `unfinished: true`",
            ));
        }
        let answer = if let Some(report) = one {
            Answer::Reports(vec![report])
        } else if let Some(reports) = many {
            if reports.is_empty() {
                return Err(invalid("a scripted agent reply's `reports` is empty"));
            }
            Answer::Reports(reports)
        } else if let Some(by) = refused {
            let by = self
                .variant(&by)
                .and_then(|(name, _)| denied_by(&name))
                .ok_or_else(|| invalid("a scripted agent reply's `refused` must be a DeniedBy"))?;
            Answer::Refused(by)
        } else if let Some(error) = error {
            Answer::Failed(self.scripted_error(&error)?)
        } else {
            Answer::Failed(HostError::Timeout {
                message: "scripted: the agent stopped at its step limit without submitting a report (unfinished)".to_owned(),
            })
        };
        let fingerprint = match &answer {
            Answer::Reports(reports) => reports
                .iter()
                .map(|r| self.json_text(r))
                .collect::<Vec<_>>()
                .join("\n"),
            Answer::Refused(by) => format!("refused {}", by.name()),
            Answer::Failed(e) => format!("failed {e:?}"),
        };
        Ok(AgentReply {
            label: present(v, "label").and_then(|l| l.as_text().map(str::to_owned)),
            answer,
            fingerprint,
        })
    }

    /// `eval.script_agent(replies)`.
    pub(super) fn script_agent(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let replies = arg(args, "replies")
            .and_then(Value::elements)
            .ok_or_else(|| invalid("`eval.script_agent` takes a list of replies"))?;
        let parsed = replies
            .iter()
            .map(|r| self.agent_reply(r).map(Arc::new))
            .collect::<Result<Vec<_>, _>>()?;
        Arc::make_mut(&mut lock(&self.rec).agents)
            .queue
            .extend(parsed);
        Ok(Value::unit())
    }

    /// A call the script cannot answer: it fails the test even if the program catches the error.
    fn unanswered(rec: &mut Record, why: String) -> HostError {
        rec.failures.push(why.clone());
        invalid(why)
    }

    /// The reply for a spawn: the first with the call's label, else the first without one.
    fn choose(
        queue: &[Arc<AgentReply>],
        label: Option<&str>,
        branch: bool,
    ) -> Result<Option<usize>, &'static str> {
        let labelled: Vec<usize> = (0..queue.len())
            .filter(|&i| label.is_some() && queue[i].label.as_deref() == label)
            .collect();
        match labelled.as_slice() {
            [first, rest @ ..] => {
                if branch
                    && rest
                        .iter()
                        .any(|&i| queue[i].fingerprint != queue[*first].fingerprint)
                {
                    return Err("several different scripted agent replies have its label");
                }
                Ok(Some(*first))
            }
            [] => match queue.iter().position(|r| r.label.is_none()) {
                Some(_) if branch => Err(
                    "it is made in a concurrent branch, where only a reply with the call's `label` answers",
                ),
                found => Ok(found),
            },
        }
    }

    /// `agents.spawn_as`: binds the call to a scripted reply and returns its task id.
    pub(super) fn agent_spawn(&self, key: &EffectKey, op: &Operation) -> Result<Value, HostError> {
        let args = &op.args;
        let opts = arg(args, "opts").cloned().unwrap_or_else(Value::unit);
        let tags = present(&opts, "tags")
            .and_then(|t| t.elements())
            .unwrap_or_default();
        let group = tags
            .iter()
            .find_map(|t| t.as_text().and_then(|t| t.strip_prefix("phase:")))
            .map(Value::text);
        let label = present(&opts, "title");
        let brief = text_of(arg(args, "brief")).unwrap_or_default().to_owned();
        let branch = crate::host::guard_in_branch(key);
        let mut rec = lock(&self.rec);
        let agents = Arc::make_mut(&mut rec.agents);
        let index = agents.calls.len();
        let chosen = Self::choose(&agents.queue, text_of(label.as_ref()), branch);
        let reply = match chosen {
            Ok(Some(i)) => Some(agents.queue.remove(i)),
            _ => None,
        };
        let why = match &chosen {
            Err(why) => Some((*why).to_owned()),
            Ok(None) => Some("the script holds no reply for it".to_owned()),
            Ok(Some(_)) => None,
        };
        let refused = match reply.as_deref().map(|r| &r.answer) {
            Some(Answer::Refused(by)) => Some(*by),
            _ => None,
        };
        agents.calls.push(Call {
            reply,
            group,
            label: label.clone(),
            brief: brief.clone(),
            package: arg(args, "package").filter(|p| !p.is_none()).cloned(),
            agent: present(&opts, "agent"),
            model: present(&opts, "model"),
            tier: present(&opts, "tier"),
            access: present(&opts, "access"),
            tags,
            schema: arg(args, "report_schema")
                .cloned()
                .unwrap_or_else(Value::none),
            repairs: arg(args, "repairs").and_then(Value::as_int).unwrap_or(2),
            attempts: 0,
            feedback: Vec::new(),
        });
        if let Some(why) = why {
            let call = format!(
                "agent call {index} (`agents.spawn_as` or `agents.delegate_as`, label {}, brief {})",
                text_of(label.as_ref()).map_or_else(|| "none".to_owned(), |l| format!("`{l}`")),
                digest(&brief),
            );
            return Err(Self::unanswered(
                &mut rec,
                format!("no scripted agent reply for {call}: {why}"),
            ));
        }
        if let Some(by) = refused {
            return Err(HostError::Denied {
                by,
                message: "scripted: the agent is refused".to_owned(),
            });
        }
        Ok(Value::text(&task_id(index)))
    }

    /// `agents.join_as`: the report the scripted agent submits for this attempt.
    pub(super) fn agent_join(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let task = text_of(arg(args, "task")).unwrap_or_default().to_owned();
        let attempt = arg(args, "attempt")
            .and_then(Value::as_int)
            .and_then(|a| usize::try_from(a).ok())
            .unwrap_or(0);
        let feedback = arg(args, "violations")
            .and_then(Value::elements)
            .unwrap_or_default();
        let mut rec = lock(&self.rec);
        let agents = Arc::make_mut(&mut rec.agents);
        let index = (0..agents.calls.len()).find(|&i| task_id(i) == task);
        let answer = index.and_then(|i| {
            let call = &mut agents.calls[i];
            let answer = match &call.reply.as_deref()?.answer {
                Answer::Reports(reports) => Ok(reports[attempt.min(reports.len() - 1)].clone()),
                Answer::Failed(e) => Err(e.clone()),
                Answer::Refused(_) => return None,
            };
            call.attempts = call.attempts.max(attempt + 1);
            call.feedback.extend(feedback.iter().cloned());
            Some(answer)
        });
        answer.unwrap_or_else(|| {
            Err(Self::unanswered(
                &mut rec,
                format!(
                    "no scripted report for `agents.join_as` of the task `{task}`: no scripted `agents.spawn_as` started it"
                ),
            ))
        })
    }

    /// `eval.agent_calls(max_brief)`: every spawn so far, in the order the host received them.
    pub(super) fn agent_calls(&self, args: &[(Arc<str>, Value)]) -> Result<Value, HostError> {
        let limit = arg(args, "max_brief")
            .and_then(Value::as_int)
            .unwrap_or(DEFAULT_BRIEF_BYTES);
        let limit = usize::try_from(limit)
            .map_err(|_| invalid("`eval.agent_calls` takes a `max_brief` of 0 or more"))?;
        let agents = Arc::clone(&lock(&self.rec).agents);
        let some = |v: &Option<Value>| v.clone().unwrap_or_else(Value::none);
        let calls = agents
            .calls
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let brief = if c.brief.len() <= limit {
                    Value::text(&c.brief)
                } else {
                    Value::none()
                };
                record(vec![
                    ("order", Value::int(i64::try_from(i).unwrap_or(i64::MAX))),
                    ("group", some(&c.group)),
                    ("label", some(&c.label)),
                    ("brief", brief),
                    ("brief_digest", Value::text(&digest(&c.brief))),
                    ("package", some(&c.package)),
                    ("agent", some(&c.agent)),
                    ("model", some(&c.model)),
                    ("tier", some(&c.tier)),
                    ("access", some(&c.access)),
                    ("tags", list(c.tags.clone())?),
                    ("schema", c.schema.clone()),
                    ("repairs", Value::int(c.repairs)),
                    (
                        "attempts",
                        Value::int(i64::try_from(c.attempts).unwrap_or(i64::MAX)),
                    ),
                    ("feedback", list(c.feedback.clone())?),
                ])
            })
            .collect::<Result<Vec<_>, _>>()?;
        list(calls)
    }
}
