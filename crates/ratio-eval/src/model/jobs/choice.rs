//! `model.classify` and `model.choose`: a label chosen from log probabilities.

use super::rated::{label_conf, with_confidence};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Job, Next, Reply, Req};
use crate::model::util::{invalid, rec, variant_of};
use crate::value::Value;

/// `model.classify`: the reply is one of the enum's variant names.
#[derive(Debug)]
pub(super) struct Classify {
    pub(super) req: Option<Req>,
    pub(super) ty: u32,
    /// `opts.sampling.logprobs` asked for log probabilities.
    pub(super) logprobs: bool,
}

impl Job for Classify {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn decode(&self, cx: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let label = match crate::json::decode(cx.p, cx.heap, j, self.ty) {
            Ok(Ok(v)) => v,
            Ok(Err(v)) => return Err(v),
            Err(_) => return Err(vec!["the reply could not be decoded".to_owned()]),
        };
        let none = Value::none();
        rec(cx.heap, vec![("label", label), ("confidence", none)])
            .map_err(|_| vec!["the result could not be built".to_owned()])
    }

    fn reply(&mut self, cx: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let name = r
            .value
            .field("label")
            .and_then(|l| variant_of(&c.p, &l))
            .map(|x| x.1)
            .unwrap_or_default();
        let (conf, warn) = label_conf(c, &r, &name, self.logprobs);
        with_confidence(cx.heap, c, r.value, conf, warn)
    }
}

/// `model.choose`: the reply is one of the options; the result names its index.
#[derive(Debug)]
pub(super) struct Choose {
    pub(super) req: Option<Req>,
    pub(super) options: Vec<String>,
    pub(super) heap: Heap,
    /// `opts.sampling.logprobs` asked for log probabilities.
    pub(super) logprobs: bool,
}

impl Job for Choose {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.req
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        let s = match &j.repr {
            crate::value::Repr::Json(d) => match &d.node {
                crate::value::Json::Str(s) => s.as_str().to_owned(),
                _ => {
                    return Err(vec![
                        "/: must be one of the options, as a string".to_owned(),
                    ]);
                }
            },
            _ => {
                return Err(vec![
                    "/: must be one of the options, as a string".to_owned(),
                ]);
            }
        };
        let Some(i) = self.options.iter().position(|o| *o == s) else {
            return Err(vec!["/: must be exactly one of the options".to_owned()]);
        };
        let labels = j.quick();
        rec(
            &self.heap,
            vec![
                (
                    "index",
                    Value::int(i64::try_from(i).unwrap_or(0)).with_labels(labels),
                ),
                ("label", Value::text(&s).with_labels(labels)),
                ("confidence", Value::none()),
            ],
        )
        .map_err(|_| vec!["the result could not be built".to_owned()])
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let label = r
            .value
            .field("label")
            .and_then(|l| l.as_text().map(str::to_owned))
            .unwrap_or_default();
        let (conf, warn) = label_conf(c, &r, &label, self.logprobs);
        with_confidence(&self.heap, c, r.value, conf, warn)
    }
}
