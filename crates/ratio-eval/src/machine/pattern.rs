//! Pattern matching against values.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::types::fault;
use crate::error::RtError;
use crate::labels::Labels;
use crate::ops;
use crate::prepare::{PPat, PatId, Prepared};
use crate::value::{Repr, Value};

impl Machine {
    // ---- patterns ----

    /// Matches `v` against pattern `pat`, binding into the current frame. Charges one step
    /// per pattern node it tests.
    pub(super) fn matches(
        &mut self,
        p: &Prepared,
        pat: PatId,
        v: &Value,
        loc: Loc,
    ) -> Result<bool, RtError> {
        let mut seen = Labels::NONE;
        self.test(p, pat, v, loc, &mut seen)
    }

    /// [`Machine::matches`], adding to `seen` the own labels of every value node the pattern
    /// examined (chapter 03, "What the guarantee covers"): each node matched against a
    /// pattern other than `_`, a binding or an alternation (whose alternatives examine it),
    /// as far as the match went. Nodes a failed pattern never reached add nothing.
    pub(super) fn test(
        &mut self,
        p: &Prepared,
        pat: PatId,
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        self.charge(1, loc)?;
        let own = v.labels;
        if !matches!(
            p.pats[pat as usize],
            PPat::Wild | PPat::Bind(..) | PPat::Or(_)
        ) {
            *seen |= own;
        }
        Ok(match &p.pats[pat as usize] {
            PPat::Wild => true,
            PPat::Bind(slot, sub) => {
                if let Some(sub) = sub
                    && !self.test(p, *sub, v, loc, seen)?
                {
                    return Ok(false);
                }
                self.set(*slot, v.clone());
                true
            }
            PPat::Lit(l) => ops::eq(v, l),
            PPat::Variant(..) => self.test_variant(p, pat, v, loc, seen)?,
            PPat::Tuple(ps) => match &v.repr {
                Repr::Tuple(a) if a.items.len() == ps.len() => {
                    for (q, x) in ps.iter().zip(a.items.iter()) {
                        if !self.test(p, *q, &x.clone().with_labels(own), loc, seen)? {
                            return Ok(false);
                        }
                    }
                    true
                }
                _ => false,
            },
            PPat::List { .. } => self.test_list(p, pat, v, loc, seen)?,
            PPat::Record(rp) => self.record_fields(p, &rp.fields, v, loc, seen)?,
            PPat::Or(ps) => {
                for q in ps {
                    if self.test(p, *q, v, loc, seen)? {
                        return Ok(true);
                    }
                }
                false
            }
        })
    }

    /// A variant pattern against `v`: the same variant, and the payload matched as a record.
    fn test_variant(
        &mut self,
        p: &Prepared,
        pat: PatId,
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        let PPat::Variant(e, i, fields) = &p.pats[pat as usize] else {
            return Ok(false);
        };
        let own = v.labels;
        Ok(match &v.repr {
            Repr::Variant(e2, i2, _) => (e, i) == (e2, i2) && fields.is_none(),
            Repr::VariantP(vd) => {
                if (vd.enum_, vd.index) != (*e, *i) {
                    return Ok(false);
                }
                match fields {
                    Some(rp) => {
                        // The payload is examined as a record pattern would be.
                        let payload = vd.payload.clone().with_labels(own);
                        *seen |= payload.labels;
                        self.record_fields(p, &rp.fields, &payload, loc, seen)?
                    }
                    None => true,
                }
            }
            _ => false,
        })
    }

    /// A list pattern against `v`: the elements before the rest, the rest and the elements
    /// after it.
    fn test_list(
        &mut self,
        p: &Prepared,
        pat: PatId,
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        let PPat::List {
            before,
            rest,
            after,
        } = &p.pats[pat as usize]
        else {
            return Ok(false);
        };
        let own = v.labels;

        let Repr::List(l) = &v.repr else {
            return Ok(false);
        };
        let (b, a) = (before.len() as u64, after.len() as u64);
        let n = l.len();
        let fits = if rest.is_some() {
            n >= b + a
        } else {
            n == b + a
        };
        if !fits {
            return Ok(false);
        }
        for (i, q) in before.iter().enumerate() {
            let x = l
                .get(i as u64)
                .cloned()
                .unwrap_or_default()
                .with_labels(own);
            if !self.test(p, *q, &x, loc, seen)? {
                return Ok(false);
            }
        }
        for (i, q) in after.iter().enumerate() {
            let x = l
                .get(n - a + i as u64)
                .cloned()
                .unwrap_or_default()
                .with_labels(own);
            if !self.test(p, *q, &x, loc, seen)? {
                return Ok(false);
            }
        }
        if let Some(Some(slot)) = rest {
            let middle = l
                .slice(&self.heap, b, n - a)
                .map_err(|f| fault(p, f, own, loc))?;
            self.set(*slot, Value::new_list(middle).with_labels(own));
        }
        Ok(true)
    }

    pub(super) fn record_fields(
        &mut self,
        p: &Prepared,
        fields: &[(Arc<str>, PatId)],
        v: &Value,
        loc: Loc,
        seen: &mut Labels,
    ) -> Result<bool, RtError> {
        if !matches!(v.repr, Repr::Record(_) | Repr::Quote(_)) {
            return Ok(false);
        }
        for (name, q) in fields {
            let x = v
                .field(name)
                .unwrap_or_else(|| Value::none().with_labels(v.labels));
            if !self.test(p, *q, &x, loc, seen)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
