//! Typed subagent reports. The host owns the agent and presents its report tool. Ratio
//! checks each submitted value, asks the same agent for bounded repairs and never retries
//! the spawn. Each submission is an ordinary taped operation. Portable delegation can
//! collect a plain report and extract typed fields when the host lacks typed reports.

use std::sync::Arc;

use super::util::{self, args_labels, fault, invalid, mismatch};
use super::{Ctx, MAX_REPAIRS};
use crate::builtins::{HostStep, Resume, Task, TaskStep};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::value::Value;

/// Whether a call requires typed reports in the program's host preflight.
pub(crate) fn uses_reports(builtin: &str) -> bool {
    matches!(
        builtin,
        "agents.spawn_as" | "agents.join_as" | "agents.delegate_as"
    )
}

/// The number of agents a spawn operation starts, if it can be determined before issuing it.
#[derive(Debug)]
pub(crate) enum SpawnCount {
    Known(u64),
    Unknown,
}

/// Returns the agent count for a spawn operation, or `None` for other operations.
pub(crate) fn spawn_count(operation: &crate::host::Operation) -> Option<SpawnCount> {
    Some(match &*operation.builtin {
        "agents.spawn" | "agents.spawn_as" | "agents.delegate" => SpawnCount::Known(1),
        "agents.map" => {
            let count = operation
                .args
                .iter()
                .find(|(name, _)| &**name == "briefs")
                .and_then(|(_, briefs)| briefs.elements())
                .map(|list| list.len() as u64);
            count.map_or(SpawnCount::Unknown, SpawnCount::Known)
        }
        "agents.delegate_chunks" => SpawnCount::Unknown,
        _ => return None,
    })
}

pub(crate) fn injected(builtin: &str, index: usize) -> Option<&'static str> {
    match (builtin, index) {
        ("agents.spawn_as", 4) | ("agents.join_as", 2) => Some("report_schema"),
        ("agents.join_as", 3) => Some("attempt"),
        ("agents.join_as", 4) => Some("violations"),
        _ => None,
    }
}

pub(super) fn start(
    c: Ctx,
    heap: &Heap,
    frame_model: Option<&Value>,
) -> Result<Box<dyn Task>, RtError> {
    let portable = &*c.builtin == "agents.delegate_report";
    let labels = args_labels(&c.args);
    if portable && !labels.is_empty() {
        return Err(crate::error::raise(
            &c.p,
            crate::error::Kind::Denied("secrecy"),
            "a secret cannot be sent with an agent delegation",
            labels,
            c.loc,
        ));
    }
    let ty = c
        .type_args
        .first()
        .copied()
        .ok_or_else(|| invalid(&c, "a concrete report type is required", labels))?;
    if super::quote::holds_quote(&c.p, ty) {
        return Err(invalid(
            &c,
            "a subagent report type cannot hold a Quote",
            labels,
        ));
    }
    let (schema, work) = crate::schema::schema_text(&c.p, ty);
    let schema = schema.map_err(|e| fault(&c, e, labels))?;
    let schema =
        crate::json::parse(heap, &schema, Labels::NONE).map_err(|e| fault(&c, e, labels))?;
    let repairs = util::int_in(&c, "repairs", 2, 0, MAX_REPAIRS)?;
    let extraction_model = frame_model.filter(|_| portable).and_then(|model| {
        // The tape's request codec can encode a name, but has no program to encode a variant.
        crate::host::bridge::model_name(model)
            .map(|name| Value::text(&name).with_labels(model.quick()))
    });
    Ok(Box::new(ReportTask {
        c,
        ty,
        schema,
        work,
        labels,
        repairs,
        extraction_model,
        attempt: 0,
        task: None,
        state: State::Start,
    }))
}

#[derive(Debug)]
enum State {
    Start,
    SchemaCharged,
    Capability,
    Degraded,
    PlainReport,
    Extracted,
    Spawn,
    Submission,
    Decode(Value),
}

#[derive(Debug)]
struct ReportTask {
    c: Ctx,
    ty: u32,
    schema: Value,
    work: u64,
    labels: Labels,
    repairs: i64,
    extraction_model: Option<Value>,
    attempt: i64,
    task: Option<Value>,
    state: State,
}

impl ReportTask {
    fn request(&self, builtin: &str, args: Vec<Option<Value>>) -> TaskStep {
        TaskStep::Host(Box::new(HostStep {
            builtin: Arc::from(builtin),
            args,
            site: self.c.site,
        }))
    }

    fn dispatch(&mut self) -> Result<TaskStep, RtError> {
        if &*self.c.builtin == "agents.delegate_report" {
            self.state = State::Capability;
            return Ok(self.request("agents.reports_available", vec![]));
        }
        self.issue()
    }

    fn issue(&mut self) -> Result<TaskStep, RtError> {
        if &*self.c.builtin == "agents.join_as" {
            let task = util::arg(&self.c, "task").unwrap_or_default();
            self.repairs = task
                .field("repairs")
                .and_then(|n| n.as_int())
                .filter(|n| (0..=MAX_REPAIRS).contains(n))
                .ok_or_else(|| {
                    invalid(&self.c, "the task has no report repair limit", self.labels)
                })?;
            self.task = task.field("id");
            return self.collect(None);
        }
        let mut args = std::mem::take(&mut self.c.args);
        args.resize(4, None);
        if args[2].is_none() {
            args[2] = Some(Value::record(vec![]).map_err(|e| fault(&self.c, e, self.labels))?);
        }
        // Preserve `opts` as one typed Value. `opts.context` may contain
        // `SpawnContext::Fresh` or an exact Excerpt(Transcript); neither the enum nor the
        // transcript's per-message labels may be reconstructed from a lossy projection.
        args[3] = Some(Value::int(self.repairs));
        args.push(Some(self.schema.clone()));
        self.state = State::Spawn;
        Ok(self.request("agents.spawn_as", args))
    }

    fn collect(&mut self, feedback: Option<Value>) -> Result<TaskStep, RtError> {
        let id = self
            .task
            .as_ref()
            .and_then(Value::as_text)
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                invalid(
                    &self.c,
                    "the host returned no subagent task id",
                    self.labels,
                )
            })?;
        let args = vec![
            Some(Value::text(id).with_labels(self.labels)),
            util::arg(&self.c, "timeout"),
            Some(self.schema.clone()),
            Some(Value::int(self.attempt)),
            feedback,
        ];
        self.state = State::Submission;
        Ok(self.request("agents.join_as", args))
    }

    fn spawned(&mut self, heap: &Heap, id: Value) -> Result<TaskStep, RtError> {
        if id.as_text().is_none_or(str::is_empty) {
            return Err(invalid(
                &self.c,
                "the host returned no subagent task id",
                id.quick(),
            ));
        }
        self.labels |= id.quick();
        if &*self.c.builtin != "agents.spawn_as" {
            self.task = Some(id);
            return self.collect(None);
        }
        util::rec(
            heap,
            vec![("id", id), ("repairs", Value::int(self.repairs))],
        )
        .map(TaskStep::Done)
        .map_err(|e| fault(&self.c, e, self.labels))
    }

    fn degraded(&mut self, heap: &Heap) -> Result<TaskStep, RtError> {
        let opts = util::arg(&self.c, "opts").unwrap_or_default();
        let tags = opts
            .field("tags")
            .and_then(|tags| tags.elements())
            .unwrap_or_default();
        let tag = |prefix| {
            tags.iter()
                .filter_map(Value::as_text)
                .find_map(|tag| tag.strip_prefix(prefix))
                .map(Value::text)
        };
        let mut fields = vec![
            ("schema", Value::text("workflow.event/1")),
            ("kind", Value::text("log")),
            ("status", Value::text("degraded")),
            (
                "text",
                Value::text("Collecting a plain agent report and extracting its fields"),
            ),
        ];
        fields.extend(
            [
                ("run", tag("wf:")),
                ("phase", tag("phase:")),
                ("label", tag("label:")),
            ]
            .into_iter()
            .filter_map(|(key, value)| value.map(|value| (key, value))),
        );
        let value = util::rec(heap, fields).map_err(|e| fault(&self.c, e, self.labels))?;
        let mut json = String::new();
        crate::json::write(&self.c.p, &value, &mut json);
        let data = crate::json::parse(heap, &json, value.quick())
            .map_err(|e| fault(&self.c, e, self.labels))?;
        self.state = State::Degraded;
        Ok(self.request(
            "session.emit",
            vec![Some(Value::text("workflow")), Some(data)],
        ))
    }

    fn extract(&mut self, heap: &Heap, response: &Value) -> Result<TaskStep, RtError> {
        use crate::error::{Kind, raise};

        self.labels |= response.quick();
        if response.field("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Err(raise(
                &self.c.p,
                Kind::ToolFailed,
                "the delegated task did not complete",
                self.labels,
                self.c.loc,
            ));
        }
        let report = response
            .field("report")
            .filter(|v| v.as_text().is_some())
            .ok_or_else(|| invalid(&self.c, "the task returned no plain report", self.labels))?;
        let mut options = vec![("repairs", Value::int(self.repairs))];
        // Request digests include explicit options, so bind the inherited model here.
        if let Some(model) = self.extraction_model.take() {
            options.push(("model", model));
        }
        let opts = util::rec(heap, options).map_err(|e| fault(&self.c, e, self.labels))?;
        let task = super::effect_task(
            &self.c.p,
            heap,
            &Arc::from("model.extract"),
            &[Some(report.with_labels(self.labels)), None, Some(opts)],
            &[self.ty],
            false,
            self.c.node,
            self.c.site,
            self.c.secrets,
            None,
            None,
            self.c.loc,
        )?
        .ok_or_else(|| invalid(&self.c, "the extraction task is unavailable", self.labels))?;
        self.state = State::Extracted;
        Ok(TaskStep::Subtask(task))
    }

    fn decode(&mut self, cx: &Cx<'_>, report: &Value) -> Result<TaskStep, RtError> {
        let result = crate::json::decode(cx.p, cx.heap, report, self.ty)
            .map_err(|e| fault(&self.c, e, self.labels))?;
        let errors = match result {
            Ok(value) => return Ok(TaskStep::Done(value.with_labels(self.labels))),
            Err(errors) => errors,
        };
        if self.attempt >= self.repairs || !self.labels.is_empty() {
            return Err(mismatch(&self.c, &errors, self.labels));
        }
        let feedback = Value::list(errors.iter().take(20).map(|s| Value::text(s)).collect())
            .map_err(|e| fault(&self.c, e, self.labels))?;
        self.attempt += 1;
        self.collect(Some(feedback))
    }
}

impl Task for ReportTask {
    fn resume(&mut self, cx: &mut Cx<'_>, input: Resume) -> Result<TaskStep, RtError> {
        match (std::mem::replace(&mut self.state, State::Start), input) {
            (State::Start, Resume::Start) => {
                self.state = State::SchemaCharged;
                Ok(TaskStep::Charge(self.work))
            }
            (State::SchemaCharged, Resume::Charged) => self.dispatch(),
            (State::Capability, Resume::Value(capability)) => match capability.as_bool() {
                Some(true) => self.issue(),
                Some(false) => self.degraded(cx.heap),
                None => Err(invalid(
                    &self.c,
                    "invalid typed report capability",
                    self.labels,
                )),
            },
            (State::Degraded, Resume::Value(_)) => {
                self.state = State::PlainReport;
                Ok(self.request(
                    "agents.delegate",
                    self.c.args.iter().take(3).cloned().collect(),
                ))
            }
            (State::PlainReport, Resume::Value(report)) => self.extract(cx.heap, &report),
            (State::Extracted, Resume::Value(value)) => {
                Ok(TaskStep::Done(value.with_labels(self.labels)))
            }
            (State::Spawn, Resume::Value(id)) => self.spawned(cx.heap, id),
            (State::Submission, Resume::Value(report)) => {
                self.labels |= report.quick();
                let work = report.weight();
                self.state = State::Decode(report);
                Ok(TaskStep::Charge(crate::ops::steps_for(work)))
            }
            (State::Decode(report), Resume::Charged) => self.decode(cx, &report),
            _ => Err(invalid(
                &self.c,
                "typed report resumed out of order",
                self.labels,
            )),
        }
    }
}

/// Delegation needs permission to collect the report before starting its agent.
pub(crate) fn check_delegate(
    p: &crate::prepare::Prepared,
    frame: &crate::frame::FrameCtx,
    builtin: &str,
    loc: ratio_ir::Loc,
) -> Result<(), RtError> {
    if matches!(builtin, "agents.delegate_as" | "agents.delegate_report")
        && !frame.scope.tools.allows("await_tasks")
    {
        return Err(crate::error::raise(
            p,
            crate::error::Kind::Denied("attenuation"),
            "this frame lacks `await_tasks`",
            Labels::NONE,
            loc,
        ));
    }
    Ok(())
}

/// The host must apply the complete decision over the supplied frame. Check the tool set,
/// execution location and plan-mode write floor before issuing an operation (also on replay).
pub(crate) fn check_authority(
    p: &crate::prepare::Prepared,
    frame: &crate::frame::FrameCtx,
    step: &HostStep,
    loc: ratio_ir::Loc,
) -> Result<(), RtError> {
    use crate::error::{Kind, raise};
    use crate::frame::{Location, Mode};

    let tool = match &*step.builtin {
        "agents.spawn_as" | "agents.delegate" => "spawn_agent",
        "agents.join_as" => "await_tasks",
        _ => return Ok(()),
    };
    let denied = |by, msg: &str| raise(p, Kind::Denied(by), msg, Labels::NONE, loc);
    if !frame.scope.tools.allows(tool) {
        return Err(denied("attenuation", &format!("this frame lacks `{tool}`")));
    }
    if tool == "spawn_agent" {
        let opts = step.args.get(2).and_then(Option::as_ref);
        let variant = |field| {
            opts.and_then(|o| o.field(field))
                .and_then(|v| util::variant_of(p, &v))
                .map(|(_, name, _)| name)
        };
        if variant("access").as_deref() == Some("write") && frame.scope.mode == Mode::Plan {
            return Err(denied("mode", "plan mode does not allow a writer subagent"));
        }
        if let Some(location) = variant("location").and_then(|name| Location::named(&name))
            && !location.within(frame.scope.location)
        {
            return Err(denied(
                "attenuation",
                "the subagent location exceeds the frame",
            ));
        }
    }
    Ok(())
}
