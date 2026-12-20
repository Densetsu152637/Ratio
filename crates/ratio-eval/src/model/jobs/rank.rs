//! `model.compare` and `model.rank`: answers ordered by pairwise and listwise requests.

use super::reply_json::{json_int, json_num, json_str};
use super::request::{builtin_prompt, rerr};
use super::simple::{float, replace};
use crate::error::RtError;
use crate::heap::Heap;
use crate::labels::Labels;
use crate::machine::Cx;
use crate::model::ask::{Ctx, Decode, Job, Next, Reply, Req};
use crate::model::util::{self, Prompt, arg, invalid, rec, unit, variant_of};
use crate::value::Value;

/// `model.compare`: with `swap`, a second request with the answers reversed; disagreeing
/// winners make a tie.
#[derive(Debug)]
pub(super) struct Compare {
    pub(super) first: Option<Req>,
    pub(super) second: Option<Req>,
    pub(super) got: Option<Value>,
    pub(super) heap: Heap,
}

impl Job for Compare {
    fn start(&mut self, _: &mut Cx<'_>, c: &Ctx) -> Result<Next, RtError> {
        self.first
            .take()
            .map(Next::Ask)
            .ok_or_else(|| invalid(c, "started twice", Labels::NONE))
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        let Some(first) = self.got.take() else {
            if let Some(second) = self.second.take() {
                self.got = Some(r.value);
                return Ok(Next::Ask(second));
            }
            return Ok(Next::Done(r.value));
        };
        let winner = |v: &Value| {
            v.field("winner")
                .and_then(|w| variant_of(&c.p, &w))
                .map(|w| w.1)
                .unwrap_or_default()
        };
        let (a, b) = (winner(&first), winner(&r.value));
        // In the second request `a` was answer b.
        let b = match b.as_str() {
            "a" => "b".to_owned(),
            "b" => "a".to_owned(),
            x => x.to_owned(),
        };
        let labels = first.quick() | r.value.quick();
        let fault = |f| util::fault(c, f, labels);
        let margin = f64::midpoint(
            float(&first, "margin").unwrap_or(0.0),
            float(&r.value, "margin").unwrap_or(0.0),
        );
        let mut v = replace(&self.heap, &first, "margin", Value::float(margin)).map_err(fault)?;
        if a != b {
            v = replace(
                &self.heap,
                &v,
                "winner",
                unit(&c.p, "Winner", "tie").map_err(fault)?,
            )
            .map_err(fault)?;
        }
        Ok(Next::Done(v.with_labels(labels)))
    }
}

/// `model.rank`: the items are shown (callbacks) first; then `listwise` (one request for up to
/// 20 items, else pointwise), `pointwise` (one score per item) or `pairwise` (a binary
/// insertion sort by comparisons, about n log n requests).
#[derive(Debug)]
pub(super) struct Rank {
    items: Vec<Value>,
    shown: Vec<Value>,
    show: Value,
    method: String,
    criteria: Value,
    heap: Heap,
    /// Pointwise: the scores so far.
    scores: Vec<(f64, Value)>,
    /// Pairwise: the sorted indexes, the item being inserted and the search bounds.
    sorted: Vec<usize>,
    inserting: usize,
    lo: usize,
    hi: usize,
}

impl Rank {
    pub(super) fn new(c: &Ctx, items: Vec<Value>, method: &str, heap: Heap) -> Rank {
        let method = if method == "listwise" && items.len() > 20 {
            "pointwise".to_owned()
        } else {
            method.to_owned()
        };
        Rank {
            items,
            shown: Vec::new(),
            show: arg(c, "show").unwrap_or_default(),
            method,
            criteria: arg(c, "criteria").unwrap_or_default(),
            heap,
            scores: Vec::new(),
            sorted: Vec::new(),
            inserting: 0,
            lo: 0,
            hi: 0,
        }
    }

    fn crit_part(&self, c: &Ctx, pr: &mut Prompt<'_>) -> Result<(), RtError> {
        let t = self.criteria.as_text().unwrap_or_default();
        rerr(
            c,
            pr.part("criteria", &[("criteria", t)], self.criteria.quick()),
        )
    }

    fn listwise(&self, c: &Ctx) -> Result<Next, RtError> {
        let schema = "{\"type\":\"array\",\"items\":{\"type\":\"integer\"}}".to_owned();
        let mut pr = builtin_prompt(c)?;
        rerr(c, pr.part("instruct", &[], Labels::NONE))?;
        self.crit_part(c, &mut pr)?;
        for (i, s) in self.shown.iter().enumerate() {
            rerr(c, pr.data(&format!("item {}", i + 1), s))?;
        }
        rerr(c, pr.schema(&schema))?;
        Ok(Next::Ask(Req::json(
            rerr(c, pr.finish())?,
            schema,
            Decode::Custom,
        )))
    }

    fn point(&self, c: &Ctx, i: usize) -> Result<Next, RtError> {
        let schema = "{\"type\":\"object\",\"properties\":{\"score\":{\"type\":\"number\"},\"reasons\":{\"type\":\"string\"}},\"required\":[\"score\",\"reasons\"]}".to_owned();
        let mut pr = builtin_prompt(c)?;
        rerr(c, pr.part("point", &[], Labels::NONE))?;
        self.crit_part(c, &mut pr)?;
        rerr(c, pr.data("item", &self.shown[i]))?;
        rerr(c, pr.schema(&schema))?;
        Ok(Next::Ask(Req::json(
            rerr(c, pr.finish())?,
            schema,
            Decode::Custom,
        )))
    }

    fn pair(&self, c: &Ctx) -> Result<Next, RtError> {
        let mid = usize::midpoint(self.lo, self.hi);
        let other = self.sorted[mid];
        let schema = "{\"type\":\"object\",\"properties\":{\"winner\":{\"enum\":[\"a\",\"b\",\"tie\"]}},\"required\":[\"winner\"]}".to_owned();
        let mut pr = rerr(c, Prompt::new(&c.p, "model.compare"))?;
        rerr(c, pr.part("instruct", &[], Labels::NONE))?;
        let t = self.criteria.as_text().unwrap_or_default();
        rerr(
            c,
            pr.part("criteria", &[("criteria", t)], self.criteria.quick()),
        )?;
        rerr(c, pr.data("answer a", &self.shown[self.inserting]))?;
        rerr(c, pr.data("answer b", &self.shown[other]))?;
        rerr(c, pr.schema(&schema))?;
        Ok(Next::Ask(Req::json(
            rerr(c, pr.finish())?,
            schema,
            Decode::Custom,
        )))
    }

    fn done(&self, c: &Ctx, order: &[(usize, f64)]) -> Result<Next, RtError> {
        let mut out = Vec::with_capacity(order.len());
        for (i, s) in order {
            out.push(
                rec(
                    &self.heap,
                    vec![
                        ("value", self.items[*i].clone()),
                        ("score", Value::float(*s)),
                        ("reasons", Value::none()),
                    ],
                )
                .map_err(|f| util::fault(c, f, Labels::NONE))?,
            );
        }
        Ok(Next::Done(
            Value::list(out).map_err(|f| util::fault(c, f, Labels::NONE))?,
        ))
    }

    fn after_shown(&mut self, c: &Ctx) -> Result<Next, RtError> {
        match self.method.as_str() {
            "listwise" => self.listwise(c),
            "pairwise" => {
                self.sorted = vec![0];
                self.inserting = 1;
                if self.items.len() == 1 {
                    return self.done(c, &[(0, 1.0)]);
                }
                self.lo = 0;
                self.hi = 1;
                self.pair(c)
            }
            _ => self.point(c, 0),
        }
    }
}

impl Job for Rank {
    fn start(&mut self, _: &mut Cx<'_>, _: &Ctx) -> Result<Next, RtError> {
        Ok(Next::Call(self.show.clone(), vec![self.items[0].clone()]))
    }

    fn called(&mut self, _: &mut Cx<'_>, c: &Ctx, v: Value) -> Result<Next, RtError> {
        self.shown.push(v);
        if self.shown.len() < self.items.len() {
            return Ok(Next::Call(
                self.show.clone(),
                vec![self.items[self.shown.len()].clone()],
            ));
        }
        self.after_shown(c)
    }

    fn decode(&self, _: &mut Cx<'_>, _: &Ctx, j: &Value) -> Result<Value, Vec<String>> {
        // Validated in `reply`, from the JSON itself.
        Ok(j.clone())
    }

    fn reply(&mut self, _: &mut Cx<'_>, c: &Ctx, r: Reply) -> Result<Next, RtError> {
        match self.method.as_str() {
            "listwise" => self.listwise_reply(c, &r),
            "pairwise" => self.pairwise_reply(c, &r),
            _ => self.pointwise_reply(c, &r),
        }
    }
}

impl Rank {
    /// A listwise reply: the item numbers, best first, each exactly once.
    fn listwise_reply(&mut self, c: &Ctx, r: &Reply) -> Result<Next, RtError> {
        let n = self.items.len();
        let j = &r.value;
        let order: Vec<usize> = (0..n)
            .filter_map(|k| crate::json::get(j, &format!("/{k}")).ok())
            .filter_map(|x| json_int(&x))
            .filter_map(|i| usize::try_from(i).ok())
            .collect();
        let mut seen = vec![false; n];
        let ok = order.len() == n
            && order
                .iter()
                .all(|i| *i >= 1 && *i <= n && !std::mem::replace(&mut seen[*i - 1], true));
        if !ok {
            return Err(util::mismatch(
                c,
                &["/: every item number from 1 exactly once".to_owned()],
                r.value.quick(),
            ));
        }
        #[allow(clippy::cast_precision_loss, reason = "positions of at most 20")]
        let scored: Vec<(usize, f64)> = order
            .iter()
            .enumerate()
            .map(|(pos, i)| (*i - 1, (n - pos) as f64 / n as f64))
            .collect();
        self.done(c, &scored)
    }

    /// A pairwise reply: which of the inserted item and the one at the middle wins.
    fn pairwise_reply(&mut self, c: &Ctx, r: &Reply) -> Result<Next, RtError> {
        let n = self.items.len();
        let winner = crate::json::get(&r.value, "/winner")
            .ok()
            .and_then(|w| json_str(&w))
            .unwrap_or_default();
        let mid = usize::midpoint(self.lo, self.hi);
        // `a` is the item being inserted: better goes before.
        if winner == "a" {
            self.hi = mid;
        } else {
            self.lo = mid + 1;
        }
        if self.lo >= self.hi {
            self.sorted.insert(self.lo, self.inserting);
            self.inserting += 1;
            if self.inserting == n {
                #[allow(clippy::cast_precision_loss, reason = "positions")]
                let scored: Vec<(usize, f64)> = self
                    .sorted
                    .iter()
                    .enumerate()
                    .map(|(pos, i)| (*i, (n - pos) as f64 / n as f64))
                    .collect();
                return self.done(c, &scored);
            }
            self.lo = 0;
            self.hi = self.sorted.len();
        }
        self.pair(c)
    }

    /// A pointwise reply: the next item's score from 0 to 1.
    fn pointwise_reply(&mut self, c: &Ctx, r: &Reply) -> Result<Next, RtError> {
        let n = self.items.len();
        let s = crate::json::get(&r.value, "/score")
            .ok()
            .and_then(|x| json_num(&x))
            .filter(|x| (0.0..=1.0).contains(x));
        let Some(s) = s else {
            return Err(util::mismatch(
                c,
                &["/score: must be from 0 to 1".to_owned()],
                r.value.quick(),
            ));
        };
        let i = self.scores.len();
        self.scores.push((s, Value::unit()));
        if i + 1 < n {
            return self.point(c, i + 1);
        }
        let mut order: Vec<(usize, f64)> = self
            .scores
            .iter()
            .enumerate()
            .map(|(i, (s, _))| (i, *s))
            .collect();
        // Best first; ties keep item order.
        order.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        self.done(c, &order)
    }
}
