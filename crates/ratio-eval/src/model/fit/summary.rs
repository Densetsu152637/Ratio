//! Optional summarization of the transcript turns trimmed during fitting.

use std::sync::Arc;

use super::{Ctx, Ev, Fit, ModelTask, Out, St, Want, rec};
use crate::builtins::{Resume, Task, TaskStep};
use crate::error::{Kind, RtError, raise};
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::util;
use crate::prompt::framing;
use crate::value::{Repr, Value};

impl Fit {
    /// The summary of the dropped turns, when `summarize` is given and any were dropped.
    pub(super) fn summarise(&mut self, cx: &mut Cx<'_>) -> Result<Out, RtError> {
        let dropped = self.plan.dropped_turns();
        let Some(sum) = &self.sum else {
            return Ok(self.paying(0, St::DoWhole));
        };
        if dropped.is_empty() {
            return Ok(self.paying(0, St::DoWhole));
        }
        if dropped
            .iter()
            .any(|&i| self.plan.units[i].with_images.is_some())
        {
            return Err(raise(
                &self.c.p,
                Kind::Unsupported,
                "`model.fit` cannot summarize a dropped transcript turn with images",
                self.labels,
                self.c.loc,
            ));
        }
        let (max_words, model) = (sum.max_words, sum.model.clone().or(self.model.clone()));
        let mut turns: Vec<(String, Value)> = Vec::new();
        let mut labels = Labels::NONE;
        for (n, u) in dropped.iter().enumerate() {
            let (text, l) = self.turn_text(*u);
            labels |= l;
            let v = Value::new_text(cx.heap, text)
                .map_err(|f| self.fault(f))?
                .with_labels(l);
            turns.push((format!("turn {}", n + 1), v));
        }
        let opts = match model {
            Some(m) => Some(rec(cx.heap, vec![("model", m)]).map_err(|f| self.fault(f))?),
            None => None,
        };
        let c = Ctx {
            builtin: Arc::from("model.summarize"),
            args: vec![
                Some(Value::unit().with_labels(labels)),
                Some(Value::int(max_words)),
                None,
                opts,
            ],
            type_args: Vec::new(),
            ..self.c.clone()
        };
        let job = crate::model::jobs::fit_summary_job(&c, &turns, max_words)
            .map_err(|e| self.raise(e))?;
        self.labels |= labels;
        self.inner = Some(ModelTask::new(c, job));
        self.st = St::Summarising;
        self.summarising(cx, Ev::Start)
    }

    /// The text of the messages of dropped turn `u` (`role: text`, a line each), and its labels.
    fn turn_text(&self, u: usize) -> (String, Labels) {
        let unit = &self.plan.units[u];
        let crate::prompt::fit::Body::Turn { first, end } = &unit.body else {
            return (String::new(), Labels::NONE);
        };
        let Repr::Prompt(pd) = &self.p.repr else {
            return (String::new(), Labels::NONE);
        };
        let items = pd.sections[unit.section]
            .values
            .first()
            .and_then(Value::elements)
            .unwrap_or_default();
        let mut out = String::new();
        let mut labels = unit.labels;
        for m in &items[*first..*end] {
            let role = m
                .field("role")
                .and_then(|r| crate::prompt::render::variant_name(&self.c.p, &r))
                .unwrap_or_else(|| "user".to_owned());
            let text = m
                .field("text")
                .and_then(|t| t.as_text().map(str::to_owned))
                .unwrap_or_default();
            labels |= m.quick();
            out.push_str(&role);
            out.push_str(": ");
            out.push_str(&text);
            out.push('\n');
        }
        (out, labels)
    }

    /// Drives the summary call.
    pub(super) fn summarising(&mut self, cx: &mut Cx<'_>, ev: Ev) -> Result<Out, RtError> {
        let input = match ev {
            Ev::Start => Resume::Start,
            Ev::Charged => Resume::Charged,
            Ev::Value(v) => Resume::Value(v),
            _ => return Err(self.invalid("`model.fit` resumed out of order")),
        };
        let Some(inner) = self.inner.as_mut() else {
            return Err(self.invalid("a summary without its call"));
        };
        let r = inner.resume(cx, input);
        self.labels |= inner.labels();
        match r {
            Err(e) => Err(self.raise(e)),
            Ok(TaskStep::Done(text)) => {
                self.inner = None;
                self.summarised(cx, &text)
            }
            Ok(step) => {
                self.st = St::Summarising;
                Ok(Out::Step(step))
            }
        }
    }

    /// The summary arrived: a prior user turn holding it framed as data, counted.
    fn summarised(&mut self, cx: &mut Cx<'_>, text: &Value) -> Result<Out, RtError> {
        let label = ratio_ir::prompts::of("model.fit").map_or("", |b| b.text("label"));
        let framed = framing::frame_data(label, text.as_text().unwrap_or_default());
        let labels = text.quick();
        self.labels |= labels;
        let role = util::unit(&self.c.p, "Role", "user").map_err(|f| self.fault(f))?;
        let empty = Value::list(Vec::new()).map_err(|f| self.fault(f))?;
        let body = Value::new_text(cx.heap, framed.clone())
            .map_err(|f| self.fault(f))?
            .with_labels(labels);
        let msg = rec(
            cx.heap,
            vec![
                ("role", role),
                ("text", body),
                ("images", empty.clone()),
                ("tool_calls", empty),
                ("tool_call_id", Value::none()),
            ],
        )
        .map_err(|f| self.fault(f))?;
        self.want(cx, Want::Text(framed, labels), St::AwaitSummary(msg))
    }
}
