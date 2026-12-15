//! The jobs that make several answers: `model.generate_n` and `think.steps`.

use std::sync::Arc;

use crate::error::RtError;
use crate::fork::ForkKind;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Job, Next, Reply, Req};
use crate::model::util::{self, invalid, rec};
use crate::model::{Fork, NativeKind};
use crate::value::Value;

/// `model.generate_n`: `n` samples, in parallel within the frame's width.
#[derive(Debug)]
pub(super) struct GenerateN {
    pub(super) n: usize,
    pub(super) req: Option<Req>,
    pub(super) heap: Heap,
}

impl Job for GenerateN {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        let req = self
            .req
            .take()
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))?;
        let template = Arc::new(crate::model::native::AskTemplate {
            ctx: c.clone(),
            req,
        });
        let mut thunks = Vec::with_capacity(self.n);
        for i in 0..self.n {
            let v = Value::new_native(
                &self.heap,
                NativeKind::Ask(Arc::clone(&template), u32::try_from(i).unwrap_or(0)),
                Vec::new(),
            )
            .map_err(|f| util::fault(c, f, Labels::NONE))?;
            thunks.push(v);
        }
        Ok(Next::Fork(Fork {
            node: c.node,
            kind: ForkKind::All,
            thunks,
            limit: None,
            own: Labels::NONE,
            fold: None,
        }))
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, _: Reply) -> Result<Next, RtError> {
        Err(invalid(
            c,
            "generate_n asks through its branches",
            Labels::NONE,
        ))
    }

    fn called(&mut self, _: &mut Cx<'_>, _: &Ctx, v: Value) -> Result<Next, RtError> {
        Ok(Next::Done(v))
    }
}

/// `think.steps`: one note per step and the answer, in one structured reply.
#[derive(Debug)]
pub(super) struct Steps {
    pub(super) req: Option<Req>,
    pub(super) names: Vec<String>,
    pub(super) answer: u32,
    pub(super) heap: Heap,
    pub(super) repairs: u32,
}

impl Job for Steps {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn repairs(&self) -> u32 {
        self.repairs
    }

    fn decode(&self, cx: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let bad = |m: String| vec![m];
        let mut trace = Vec::with_capacity(self.names.len());
        for (i, s) in self.names.iter().enumerate() {
            let key = format!("step_{}", i + 1);
            let note = crate::json::get(j, &format!("/{key}"))
                .ok()
                .filter(|n| !n.is_none())
                .ok_or_else(|| bad(format!("/{key}: missing")))?;
            let text = match &note.repr {
                crate::value::Repr::Json(d) => match &d.node {
                    crate::value::Json::Str(t) => t.as_str().to_owned(),
                    _ => return Err(bad(format!("/{key}: must be a string"))),
                },
                _ => return Err(bad(format!("/{key}: must be a string"))),
            };
            let labels = note.quick();
            let n = rec(
                cx.heap,
                vec![
                    ("step", Value::text(s)),
                    ("note", Value::text(&text).with_labels(labels)),
                ],
            )
            .map_err(|_| bad("the trace could not be built".to_owned()))?;
            trace.push(n);
        }
        let a = crate::json::get(j, "/answer").map_err(|_| bad("/answer: missing".to_owned()))?;
        let answer = match crate::json::decode(cx.p, cx.heap, &a, self.answer) {
            Ok(Ok(v)) => v,
            Ok(Err(v)) => return Err(v.into_iter().map(|x| format!("/answer{x}")).collect()),
            Err(_) => return Err(bad("/answer: could not be decoded".to_owned())),
        };
        let trace = Value::list(trace).map_err(|_| bad("too many steps".to_owned()))?;
        rec(&self.heap, vec![("answer", answer), ("trace", trace)])
            .map_err(|_| bad("the result could not be built".to_owned()))
    }

    fn reply(&mut self, _: &mut Cx<'_>, _: &Ctx, r: Reply) -> Result<Next, RtError> {
        Ok(Next::Done(r.value))
    }
}
