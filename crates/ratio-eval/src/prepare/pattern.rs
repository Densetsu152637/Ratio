//! Preparing patterns and prompt bodies.

use std::sync::Arc;

use ratio_ir as ir;

use super::nodes::{PPat, PPrompt, PRecPat, PatId};
use super::preparer::{Preparer, lit_value};

impl Preparer<'_> {
    pub(super) fn prompt(&mut self, parts: &[ir::PromptPart]) -> u32 {
        if !self.enter() {
            self.depth -= 1;
            self.out.prompts.push(Box::default());
            return u32::try_from(self.out.prompts.len() - 1).unwrap_or(u32::MAX);
        }
        let id = self.prompt_inner(parts);
        self.depth -= 1;
        id
    }

    fn prompt_inner(&mut self, parts: &[ir::PromptPart]) -> u32 {
        let list: Box<[PPrompt]> = parts
            .iter()
            .map(|p| match p {
                ir::PromptPart::Section(kind, xs) => PPrompt::Section(*kind, self.exprs(xs)),
                ir::PromptPart::Format(t, ty) => PPrompt::Format(Arc::from(t.as_str()), *ty),
                ir::PromptPart::If { cond, then, else_ } => {
                    let c = self.expr(cond);
                    let t = self.prompt(then);
                    PPrompt::If(c, t, self.prompt(else_))
                }
                ir::PromptPart::For {
                    pattern,
                    iter,
                    body,
                } => {
                    let pat = self.pat(pattern);
                    let iter = self.expr(iter);
                    PPrompt::For(pat, iter, self.prompt(body))
                }
            })
            .collect();
        let id = u32::try_from(self.out.prompts.len()).unwrap_or(u32::MAX);
        self.out.prompts.push(list);
        id
    }

    pub(super) fn pat(&mut self, p: &ir::Pattern) -> PatId {
        let id = if self.enter() {
            self.pat_inner(p)
        } else {
            self.out.pats.push(PPat::Wild);
            u32::try_from(self.out.pats.len() - 1).unwrap_or(u32::MAX)
        };
        self.depth -= 1;
        id
    }

    fn pat_inner(&mut self, p: &ir::Pattern) -> PatId {
        let pat = match p {
            ir::Pattern::Wild => PPat::Wild,
            ir::Pattern::Bind { slot, sub } => PPat::Bind(*slot, sub.as_ref().map(|q| self.pat(q))),
            ir::Pattern::Lit(l) => PPat::Lit(lit_value(l)),
            ir::Pattern::Variant {
                enum_,
                index,
                fields,
            } => PPat::Variant(*enum_, *index, fields.as_ref().map(|rp| self.rec_pat(rp))),
            ir::Pattern::Tuple(ps) => PPat::Tuple(ps.iter().map(|q| self.pat(q)).collect()),
            ir::Pattern::List {
                before,
                rest,
                after,
            } => PPat::List {
                before: before.iter().map(|q| self.pat(q)).collect(),
                rest: *rest,
                after: after.iter().map(|q| self.pat(q)).collect(),
            },
            ir::Pattern::Record(rp) => PPat::Record(self.rec_pat(rp)),
            ir::Pattern::Or(ps) => PPat::Or(ps.iter().map(|q| self.pat(q)).collect()),
        };
        let id = u32::try_from(self.out.pats.len()).unwrap_or(u32::MAX);
        self.out.pats.push(pat);
        id
    }

    fn rec_pat(&mut self, rp: &ir::RecordPat) -> PRecPat {
        PRecPat {
            fields: rp
                .fields
                .iter()
                .map(|(n, q)| (Arc::from(n.as_str()), self.pat(q)))
                .collect(),
        }
    }
}
