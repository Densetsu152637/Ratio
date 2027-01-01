//! A model's tool calls and their results (`HOST_API_VERSION` 5).
//!
//! A model's reply carries the tool calls it requested ([`ModelResponse::tool_calls`](super::ModelResponse),
//! in the model's order), and the program dispatches them (`tools.dispatch`,
//! `tools.dispatch_all`) or refuses them (`tools.refuse`). A host answers those built-ins with
//! typed [`ToolResult`]s ([`ToolOutcome::result`], [`ToolOutcome::results`],
//! [`ToolResult::into_value`]): the interpreter pairs each result with its call by id, refuses a
//! result for a call it was not given (and a call left without a result, or answered twice), and
//! builds the program's `ToolResult` records in the calls' order. A host never builds a program
//! enum value itself.

use std::sync::Arc;

use super::{DeniedBy, HostError, Labelled, ToolInvocation, ToolOutcome};
use crate::value::Value;

/// The field a typed tool answer is carried in (live and on the tape): a record with this one
/// field cannot be a program `ToolResult`, whose fields are `call_id`, `name`, `outcome` and
/// `text`.
pub(crate) const RESULTS_FIELD: &str = "tool_results";

/// The most tool calls one reply may carry: a host that sends more fails the call
/// (`ModelFailed`), so a reply and its tape entry are bounded.
pub const MAX_TOOL_CALLS: usize = 1024;

/// Maximum running asynchronous tool effects for one host-owned session, shared by its parent
/// agent and every child agent. Queued and terminal calls do not consume this allowance.
pub const MAX_ACTIVE_TOOL_EFFECTS_PER_SESSION: usize = 256;

/// Maximum completions returned by one asynchronous tool page.
pub const MAX_TOOL_COMPLETION_PAGE: usize = 128;

/// A tool call a model requested: its id (what its result answers), the tool's name and the
/// arguments, a JSON object as the model wrote it, with their secrecy labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCall {
    /// The call's id, unique within its reply.
    pub id: Arc<str>,
    /// The tool's name, as the model wrote it (`read_file`, `mcp__server__tool`).
    pub name: Arc<str>,
    /// The arguments as JSON text (an object, by convention), labelled by the host's source
    /// rules (a reply on a labelled conversation is labelled). The interpreter parses it
    /// into the call's `arguments: Json`; text that is not JSON fails the call (`ModelFailed`).
    pub arguments: Labelled<String>,
}

/// An opaque handle to one host-owned asynchronous tool run.
///
/// Hosts bind a run to the creating turn, frame, conversation, effect identity and host-owned
/// agent owner. The text identifier is a lookup key only and grants no authority on its own.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolRun {
    /// Opaque, host-issued run identifier.
    pub id: Arc<str>,
}

impl ToolRun {
    /// Encodes the opaque run handle for a typed built-in result.
    #[must_use]
    pub fn into_value(self) -> Value {
        Value::record(vec![("id", Value::text(self.id.as_ref()))]).unwrap_or_default()
    }

    /// Reads an opaque run handle from a typed built-in argument.
    ///
    /// # Errors
    ///
    /// Returns `Invalid` when the value does not contain a text `id`.
    pub fn from_value(value: &Value) -> Result<Self, HostError> {
        value
            .field("id")
            .and_then(|value| value.as_text().map(|id| Self { id: Arc::from(id) }))
            .ok_or_else(|| HostError::Invalid {
                message: "a tool run has no text `id`".to_owned(),
            })
    }
}

/// Stable identity for one provider-requested call within a run.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ToolTicket {
    /// The run that owns this call.
    pub run: ToolRun,
    /// Run-global ordinal, assigned once and never reused.
    pub ordinal: u64,
    /// Position in the specific `start` or `start_more` input batch.
    pub input_index: u64,
    /// Original provider call id.
    pub call_id: Arc<str>,
    /// Original provider tool name.
    pub name: Arc<str>,
}

impl ToolTicket {
    /// Encodes a stable ticket for a typed built-in result.
    #[must_use]
    pub fn into_value(self) -> Value {
        Value::record(vec![
            ("run", self.run.into_value()),
            (
                "ordinal",
                Value::int(i64::try_from(self.ordinal).unwrap_or(i64::MAX)),
            ),
            (
                "input_index",
                Value::int(i64::try_from(self.input_index).unwrap_or(i64::MAX)),
            ),
            ("call_id", Value::text(self.call_id.as_ref())),
            ("name", Value::text(self.name.as_ref())),
        ])
        .unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let run = value
            .field("run")
            .ok_or_else(|| HostError::Invalid {
                message: "a tool ticket has no `run`".to_owned(),
            })
            .and_then(|value| ToolRun::from_value(&value))?;
        let ordinal = value
            .field("ordinal")
            .and_then(|value| value.as_int())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| HostError::Invalid {
                message: "a tool ticket has no nonnegative `ordinal`".to_owned(),
            })?;
        let input_index = value
            .field("input_index")
            .and_then(|value| value.as_int())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| HostError::Invalid {
                message: "a tool ticket has no nonnegative `input_index`".to_owned(),
            })?;
        let text = |field: &str| {
            value
                .field(field)
                .and_then(|value| value.as_text().map(Arc::from))
                .ok_or_else(|| HostError::Invalid {
                    message: format!("a tool ticket has no text `{field}`"),
                })
        };
        Ok(Self {
            run,
            ordinal,
            input_index,
            call_id: text("call_id")?,
            name: text("name")?,
        })
    }
}

/// A per-call refusal to admit a requested asynchronous tool.
///
/// This is not a [`ToolResult`]: no call ran and it is not a terminal provider result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolAdmissionFailure {
    /// Position in the specific `start` or `start_more` input batch, or the delivery completion batch.
    pub input_index: u64,
    /// Original provider call id.
    pub call_id: Arc<str>,
    /// Original provider tool name.
    pub name: Arc<str>,
    /// Safe host explanation of why this call was not admitted.
    pub reason: Arc<str>,
}

impl ToolAdmissionFailure {
    fn into_value(self) -> Value {
        Value::record(vec![
            (
                "input_index",
                Value::int(i64::try_from(self.input_index).unwrap_or(i64::MAX)),
            ),
            ("call_id", Value::text(self.call_id.as_ref())),
            ("name", Value::text(self.name.as_ref())),
            ("reason", Value::text(self.reason.as_ref())),
        ])
        .unwrap_or_default()
    }

    fn from_value(value: &Value) -> Result<Self, HostError> {
        let text = |field: &str| {
            value
                .field(field)
                .and_then(|value| value.as_text().map(Arc::from))
                .ok_or_else(|| HostError::Invalid {
                    message: format!("an admission failure has no text `{field}`"),
                })
        };
        let input_index = value
            .field("input_index")
            .and_then(|value| value.as_int())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| HostError::Invalid {
                message: "an admission failure has no nonnegative `input_index`".to_owned(),
            })?;
        Ok(Self {
            input_index,
            call_id: text("call_id")?,
            name: text("name")?,
            reason: text("reason")?,
        })
    }
}

/// The result of admitting a batch of calls into a shared asynchronous run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolStartReceipt {
    /// The run that owns accepted calls.
    pub run: ToolRun,
    /// Calls accepted for execution, in stable run-global ordinal order.
    pub accepted: Vec<ToolTicket>,
    /// Calls refused individually by host policy. These are not terminal results.
    pub rejected: Vec<ToolAdmissionFailure>,
}

impl ToolStartReceipt {
    /// Encodes the admission receipt. Rejections remain separate from terminal `ToolResult`s.
    #[must_use]
    pub fn into_value(self) -> Value {
        let accepted = Value::list(
            self.accepted
                .into_iter()
                .map(ToolTicket::into_value)
                .collect(),
        )
        .unwrap_or_default();
        let rejected = Value::list(
            self.rejected
                .into_iter()
                .map(ToolAdmissionFailure::into_value)
                .collect(),
        )
        .unwrap_or_default();
        Value::record(vec![
            ("run", self.run.into_value()),
            ("accepted", accepted),
            ("rejected", rejected),
        ])
        .unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let run = value
            .field("run")
            .ok_or_else(|| HostError::Invalid {
                message: "a start receipt has no `run`".to_owned(),
            })
            .and_then(|v| ToolRun::from_value(&v))?;
        let read_list = |field: &str| {
            value
                .field(field)
                .and_then(|v| v.elements())
                .ok_or_else(|| HostError::Invalid {
                    message: format!("a start receipt has no list `{field}`"),
                })
        };
        let accepted = read_list("accepted")?
            .iter()
            .map(ToolTicket::from_value)
            .collect::<Result<Vec<_>, _>>()?;
        let rejected = read_list("rejected")?
            .iter()
            .map(ToolAdmissionFailure::from_value)
            .collect::<Result<Vec<_>, _>>()?;
        if accepted.iter().any(|ticket| ticket.run != run) {
            return Err(HostError::Invalid {
                message: "a start receipt contains a ticket for another run".to_owned(),
            });
        }
        Ok(Self {
            run,
            accepted,
            rejected,
        })
    }
}

/// One confirmed terminal tool result, bound to its original ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolCompletion {
    /// Stable owner and provider identity for the completed call.
    pub ticket: ToolTicket,
    /// The actual terminal result reported by the tool.
    pub result: ToolResult,
}

impl ToolCompletion {
    /// Encodes a confirmed terminal result bound to its ticket.
    #[must_use]
    pub fn into_value(self) -> Value {
        Value::record(vec![
            ("ticket", self.ticket.into_value()),
            ("result", self.result.value()),
        ])
        .unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let ticket = value
            .field("ticket")
            .ok_or_else(|| HostError::Invalid {
                message: "a completion has no `ticket`".to_owned(),
            })
            .and_then(|v| ToolTicket::from_value(&v))?;
        let result = value
            .field("result")
            .ok_or_else(|| HostError::Invalid {
                message: "a completion has no `result`".to_owned(),
            })
            .and_then(|v| ToolResult::read(&v).map_err(|message| HostError::Invalid { message }))?;
        if result.call_id != ticket.call_id || result.name != ticket.name {
            return Err(HostError::Invalid {
                message: "a completion result does not match its ticket".to_owned(),
            });
        }
        Ok(Self { ticket, result })
    }
}

/// A page of terminal completions after a run cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolTake {
    /// Confirmed completions after the requested cursor.
    pub completions: Vec<ToolCompletion>,
    /// Monotonic cursor for the last completion in this page, or the input cursor when empty.
    pub cursor: u64,
    /// True only after the run is closed and all accepted calls have confirmed terminal states.
    pub closed: bool,
}

impl ToolTake {
    /// Encodes a completion page and its monotonic cursor.
    #[must_use]
    pub fn into_value(self) -> Value {
        let completions = Value::list(
            self.completions
                .into_iter()
                .map(ToolCompletion::into_value)
                .collect(),
        )
        .unwrap_or_default();
        Value::record(vec![
            ("completions", completions),
            (
                "cursor",
                Value::int(i64::try_from(self.cursor).unwrap_or(i64::MAX)),
            ),
            ("closed", Value::bool(self.closed)),
        ])
        .unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let completions = value
            .field("completions")
            .and_then(|v| v.elements())
            .ok_or_else(|| HostError::Invalid {
                message: "a take has no completion list".to_owned(),
            })?
            .iter()
            .map(ToolCompletion::from_value)
            .collect::<Result<Vec<_>, _>>()?;
        let cursor = value
            .field("cursor")
            .and_then(|value| value.as_int())
            .and_then(|n| u64::try_from(n).ok())
            .ok_or_else(|| HostError::Invalid {
                message: "a take has no nonnegative cursor".to_owned(),
            })?;
        let closed = value
            .field("closed")
            .and_then(|value| value.as_bool())
            .ok_or_else(|| HostError::Invalid {
                message: "a take has no closed flag".to_owned(),
            })?;
        Ok(Self {
            completions,
            cursor,
            closed,
        })
    }
}

/// The result of idempotently delivering terminal completions to a conversation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDeliveryReceipt {
    /// Number of new completion notices written.
    pub delivered: u64,
    /// Number of already delivered notices that were safely recognized as duplicates.
    pub duplicate: u64,
    /// Completion deliveries refused by the host, with their original identity.
    pub rejected: Vec<ToolAdmissionFailure>,
}

impl ToolDeliveryReceipt {
    /// Encodes the idempotent delivery counts and per-completion refusals.
    #[must_use]
    pub fn into_value(self) -> Value {
        let rejected = Value::list(
            self.rejected
                .into_iter()
                .map(ToolAdmissionFailure::into_value)
                .collect(),
        )
        .unwrap_or_default();
        Value::record(vec![
            (
                "delivered",
                Value::int(i64::try_from(self.delivered).unwrap_or(i64::MAX)),
            ),
            (
                "duplicate",
                Value::int(i64::try_from(self.duplicate).unwrap_or(i64::MAX)),
            ),
            ("rejected", rejected),
        ])
        .unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let count = |field: &str| {
            value
                .field(field)
                .and_then(|value| value.as_int())
                .and_then(|n| u64::try_from(n).ok())
                .ok_or_else(|| HostError::Invalid {
                    message: format!("a delivery receipt has no nonnegative `{field}`"),
                })
        };
        let rejected = value
            .field("rejected")
            .and_then(|v| v.elements())
            .ok_or_else(|| HostError::Invalid {
                message: "a delivery receipt has no rejected list".to_owned(),
            })?
            .iter()
            .map(ToolAdmissionFailure::from_value)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            delivered: count("delivered")?,
            duplicate: count("duplicate")?,
            rejected,
        })
    }
}

impl ToolCall {
    /// A call to the tool `name` with `arguments`, identified by `id`.
    #[must_use]
    pub fn new(id: &str, name: &str, arguments: Labelled<String>) -> ToolCall {
        ToolCall {
            id: Arc::from(id),
            name: Arc::from(name),
            arguments,
        }
    }

    /// Encodes the provider call for an existing typed operation tape entry.
    #[must_use]
    pub fn into_value(self) -> Value {
        Value::record(vec![
            ("id", Value::text(self.id.as_ref())),
            ("name", Value::text(self.name.as_ref())),
            (
                "arguments",
                Value::text(&self.arguments.value).with_labels(self.arguments.labels),
            ),
        ])
        .unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let get_text = |field: &str| {
            value
                .field(field)
                .and_then(|value| value.as_text().map(Arc::from))
                .ok_or_else(|| HostError::Invalid {
                    message: format!("a tool call has no text `{field}`"),
                })
        };
        let arguments = value.field("arguments").ok_or_else(|| HostError::Invalid {
            message: "a tool call has no `arguments`".to_owned(),
        })?;
        let json = arguments.as_text().ok_or_else(|| HostError::Invalid {
            message: "tool call arguments are not JSON text".to_owned(),
        })?;
        Ok(Self {
            id: get_text("id")?,
            name: get_text("name")?,
            arguments: Labelled::new(json.to_owned(), arguments.quick()),
        })
    }
}

/// The original start batch plus the indices allowed by Ratio's Guard.
///
/// The host fingerprints all calls and this eligibility list, but starts only eligible calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolStartRequest {
    /// Calls in original input order, including preflight refusals.
    pub calls: Vec<ToolCall>,
    /// Original input positions that passed Guard preflight.
    pub eligible_indices: Vec<u64>,
}

impl ToolStartRequest {
    /// Encodes the full request fingerprint and the eligible subset.
    #[must_use]
    pub fn into_value(self) -> Value {
        let calls = Value::list(self.calls.into_iter().map(ToolCall::into_value).collect())
            .unwrap_or_default();
        let eligible = Value::list(
            self.eligible_indices
                .into_iter()
                .map(|index| Value::int(i64::try_from(index).unwrap_or(i64::MAX)))
                .collect(),
        )
        .unwrap_or_default();
        Value::record(vec![("calls", calls), ("eligible_indices", eligible)]).unwrap_or_default()
    }

    pub(crate) fn from_value(value: &Value) -> Result<Self, HostError> {
        let calls = value
            .field("calls")
            .and_then(|value| value.elements())
            .ok_or_else(|| HostError::Invalid {
                message: "an asynchronous start request has no calls".to_owned(),
            })?
            .iter()
            .map(ToolCall::from_value)
            .collect::<Result<Vec<_>, _>>()?;
        let eligible_indices = value
            .field("eligible_indices")
            .and_then(|value| value.elements())
            .ok_or_else(|| HostError::Invalid {
                message: "an asynchronous start request has no eligible indices".to_owned(),
            })?
            .iter()
            .map(|value| {
                value
                    .as_int()
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or_else(|| HostError::Invalid {
                        message: "an asynchronous eligible index is negative or not an integer"
                            .to_owned(),
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut seen = vec![false; calls.len()];
        for index in &eligible_indices {
            let position = usize::try_from(*index).map_err(|_| HostError::Invalid {
                message: "an asynchronous eligible index is out of range".to_owned(),
            })?;
            let slot = seen.get_mut(position).ok_or_else(|| HostError::Invalid {
                message: "an asynchronous eligible index is out of range".to_owned(),
            })?;
            if *slot {
                return Err(HostError::Invalid {
                    message: "an asynchronous eligible index is duplicated".to_owned(),
                });
            }
            *slot = true;
        }
        Ok(Self {
            calls,
            eligible_indices,
        })
    }
}

/// How a dispatched tool call ended (the language's `Outcome`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CallOutcome {
    /// The tool ran and succeeded.
    Ok,
    /// The tool ran and reported failure.
    Failed,
    /// The call was refused by a rule, the mode, the floor, the user, …
    Denied { by: DeniedBy },
    /// A hook blocked the call before it ran.
    Blocked { hook: Arc<str> },
    /// The program refused the call (`tools.refuse`), giving the model this reason.
    Refused { reason: Arc<str> },
}

impl CallOutcome {
    /// The outcome's name on the tape (`ok`, `failed`, `denied`, `blocked`, `refused`).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            CallOutcome::Ok => "ok",
            CallOutcome::Failed => "failed",
            CallOutcome::Denied { .. } => "denied",
            CallOutcome::Blocked { .. } => "blocked",
            CallOutcome::Refused { .. } => "refused",
        }
    }
}

/// A tool call's result, as a host gives it: the id of the call it answers, the tool's name,
/// how the call ended and the text the model is shown, with its labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolResult {
    pub call_id: Arc<str>,
    pub name: Arc<str>,
    pub outcome: CallOutcome,
    pub text: Labelled<String>,
}

impl ToolResult {
    fn of(call: &ToolCall, outcome: CallOutcome, text: Labelled<String>) -> ToolResult {
        ToolResult {
            call_id: Arc::clone(&call.id),
            name: Arc::clone(&call.name),
            outcome,
            text,
        }
    }

    /// The call ran and succeeded.
    #[must_use]
    pub fn ok(call: &ToolCall, text: Labelled<String>) -> ToolResult {
        ToolResult::of(call, CallOutcome::Ok, text)
    }

    /// The call ran and failed.
    #[must_use]
    pub fn failed(call: &ToolCall, text: Labelled<String>) -> ToolResult {
        ToolResult::of(call, CallOutcome::Failed, text)
    }

    /// The call was refused (`Denied { by }`).
    #[must_use]
    pub fn denied(call: &ToolCall, by: DeniedBy, text: Labelled<String>) -> ToolResult {
        ToolResult::of(call, CallOutcome::Denied { by }, text)
    }

    /// A hook blocked the call (`Blocked { hook }`).
    #[must_use]
    pub fn blocked(call: &ToolCall, hook: &str, text: Labelled<String>) -> ToolResult {
        ToolResult::of(
            call,
            CallOutcome::Blocked {
                hook: Arc::from(hook),
            },
            text,
        )
    }

    /// The program refused the call (`tools.refuse`'s answer).
    #[must_use]
    pub fn refused(call: &ToolCall, reason: &str, text: Labelled<String>) -> ToolResult {
        ToolResult::of(
            call,
            CallOutcome::Refused {
                reason: Arc::from(reason),
            },
            text,
        )
    }

    /// The value a host answers `tools.refuse` with ([`super::Host::operate`]); `tools.dispatch`
    /// and `tools.dispatch_all` are answered with [`ToolOutcome::result`] and
    /// [`ToolOutcome::results`].
    #[must_use]
    pub fn into_value(self) -> Value {
        results_value(std::slice::from_ref(&self))
    }

    /// The tape's form of one result: `{ call_id, name, outcome, by?, hook?, reason?, text }`,
    /// the outcome by name.
    pub(crate) fn value(&self) -> Value {
        let mut fields = vec![
            ("call_id", Value::text(&self.call_id)),
            ("name", Value::text(&self.name)),
            ("outcome", Value::text(self.outcome.name())),
            (
                "text",
                Value::text(&self.text.value).with_labels(self.text.labels),
            ),
        ];
        match &self.outcome {
            CallOutcome::Denied { by } => fields.push(("by", Value::text(by.name()))),
            CallOutcome::Blocked { hook } => fields.push(("hook", Value::text(hook))),
            CallOutcome::Refused { reason } => fields.push(("reason", Value::text(reason))),
            CallOutcome::Ok | CallOutcome::Failed => {}
        }
        Value::record(fields).unwrap_or_default()
    }

    /// A result read back from [`ToolResult::value`]'s form.
    pub(crate) fn read(v: &Value) -> Result<ToolResult, String> {
        let text_field = |name: &str| {
            v.field(name)
                .and_then(|x| x.as_text().map(str::to_owned))
                .ok_or_else(|| format!("a tool result has no `{name}`"))
        };
        let outcome = match text_field("outcome")?.as_str() {
            "ok" => CallOutcome::Ok,
            "failed" => CallOutcome::Failed,
            "denied" => {
                let by = text_field("by")?;
                CallOutcome::Denied {
                    by: DeniedBy::named(&by)
                        .ok_or_else(|| format!("a tool result is denied by `{by}`"))?,
                }
            }
            "blocked" => CallOutcome::Blocked {
                hook: Arc::from(text_field("hook")?),
            },
            "refused" => CallOutcome::Refused {
                reason: Arc::from(text_field("reason")?),
            },
            other => return Err(format!("a tool result has the outcome `{other}`")),
        };
        let text = v.field("text").unwrap_or_default();
        Ok(ToolResult {
            call_id: Arc::from(text_field("call_id")?),
            name: Arc::from(text_field("name")?),
            outcome,
            text: Labelled::new(text.as_text().unwrap_or_default().to_owned(), text.quick()),
        })
    }
}

/// The typed answer: `{ tool_results: [result, …] }`.
fn results_value(results: &[ToolResult]) -> Value {
    let items = results.iter().map(ToolResult::value).collect();
    Value::list(items)
        .and_then(|l| Value::record(vec![(RESULTS_FIELD, l)]))
        .unwrap_or_default()
}

/// The typed results an answer carries: `None` when it is not a typed answer (a host's own
/// value, passed on as it is), else the results or why they cannot be read.
pub(crate) fn read_results(v: &Value) -> Option<Result<Vec<ToolResult>, String>> {
    let crate::value::Repr::Record(r) = &v.repr else {
        return None;
    };
    if !matches!(&*r.layout.names, [only] if &**only == RESULTS_FIELD) {
        return None;
    }
    let items = v.field(RESULTS_FIELD).and_then(|l| l.elements());
    Some(match items {
        None => Err("a typed tool answer's results are not a list".to_owned()),
        Some(items) => items.iter().map(ToolResult::read).collect(),
    })
}

impl ToolOutcome {
    /// `tools.dispatch`'s answer: the result of the one call it was given.
    #[must_use]
    pub fn result(r: &ToolResult) -> ToolOutcome {
        ToolOutcome {
            value: results_value(std::slice::from_ref(r)),
        }
    }

    /// `tools.dispatch_all`'s answer: a result for each call it was given, in any order (the
    /// interpreter pairs them by id and gives them to the program in the calls' order).
    #[must_use]
    pub fn results(rs: &[ToolResult]) -> ToolOutcome {
        ToolOutcome {
            value: results_value(rs),
        }
    }
}

/// A program `ToolCall` record (`{ id, name, arguments }`) as a [`ToolCall`]: its arguments
/// written back to JSON text, with every label of the record.
fn call_of(v: &Value) -> Result<ToolCall, HostError> {
    let bad = || HostError::Invalid {
        message: "a tool call is not a `ToolCall` record".to_owned(),
    };
    let id = v.field("id").ok_or_else(bad)?;
    let name = v.field("name").ok_or_else(bad)?;
    let arguments = v.field("arguments").unwrap_or_default();
    let mut text = String::new();
    crate::json::write_data(&arguments, &mut text);
    Ok(ToolCall {
        id: Arc::from(id.as_text().ok_or_else(bad)?),
        name: Arc::from(name.as_text().ok_or_else(bad)?),
        arguments: Labelled::new(text, v.quick()),
    })
}

impl ToolInvocation {
    /// The tool calls a `tools.dispatch` (its `call`), `tools.dispatch_all` (its `calls`, in
    /// order) or a `tools.refuse` operation's arguments carry; empty for any other call.
    ///
    /// # Errors
    ///
    /// `Invalid` for an argument that is not a `ToolCall` record.
    pub fn tool_calls(&self) -> Result<Vec<ToolCall>, HostError> {
        tool_calls_in(&self.args)
    }

    /// The results the interpreter already has for some of a dispatch's calls, those routed to
    /// Ratio tools (`HOST_API_VERSION` 7, R-HL/S1): the host runs none of these calls, appends
    /// each result to the conversation for its call as it is given (data, like every tool
    /// result), and answers with it unchanged among the others. Empty when the dispatch
    /// carries none.
    ///
    /// # Errors
    ///
    /// `Invalid` for an `answered` argument that is not a typed tool answer.
    pub fn answered(&self) -> Result<Vec<ToolResult>, HostError> {
        answered_in(&self.args)
    }
}

/// The `answered` results in a dispatch's arguments (see [`ToolInvocation::answered`]).
///
/// # Errors
///
/// `Invalid` for an `answered` argument that is not a typed tool answer.
pub fn answered_in(args: &[(Arc<str>, Value)]) -> Result<Vec<ToolResult>, HostError> {
    let Some(v) = args
        .iter()
        .find(|(n, _)| &**n == "answered")
        .map(|(_, v)| v)
    else {
        return Ok(Vec::new());
    };
    match read_results(v) {
        Some(Ok(rs)) => Ok(rs),
        Some(Err(message)) => Err(HostError::Invalid { message }),
        None => Err(HostError::Invalid {
            message: "`answered` is not a typed tool answer".to_owned(),
        }),
    }
}

/// The tool calls in a `call` or `calls` argument (see [`ToolInvocation::tool_calls`]); a host
/// reads `tools.refuse`'s call from its operation's arguments the same way.
///
/// # Errors
///
/// `Invalid` for an argument that is not a `ToolCall` record.
pub fn tool_calls_in(args: &[(Arc<str>, Value)]) -> Result<Vec<ToolCall>, HostError> {
    let find = |name: &str| args.iter().find(|(n, _)| &**n == name).map(|(_, v)| v);
    if let Some(c) = find("call") {
        return Ok(vec![call_of(c)?]);
    }
    match find("calls").map(Value::elements) {
        None => Ok(Vec::new()),
        Some(None) => Err(HostError::Invalid {
            message: "`calls` is not a list".to_owned(),
        }),
        Some(Some(items)) => items.iter().map(call_of).collect(),
    }
}
