//! Prompt sections: opening a prompt run and its parts.

use std::sync::Arc;

use ratio_ir::Loc;

use super::Machine;
use super::state::{Held, Iter, K, Mode};
use crate::labels::Labels;
use crate::ops::steps_for;
use crate::prepare::{PPrompt, Prepared};
use crate::value::{Repr, Section, Value};

impl Machine {
    // ---- prompts ----

    pub(super) fn push_prompt_run(&mut self, list: u32) {
        self.ctl.push(K::PromptRun { list, idx: 0 });
        self.mode = Mode::Ret(Value::unit());
    }

    /// Continues the prompt part list `list` at `idx` (the frame was popped).
    pub(super) fn prompt_next(&mut self, p: &Prepared, list: u32, idx: u32) {
        let Some(part) = p.prompts[list as usize].get(idx as usize) else {
            // This list is done: return to the frame below.
            self.mode = Mode::Ret(Value::unit());
            return;
        };
        match part {
            PPrompt::Format(t, ty) => {
                match Section::new(
                    &self.heap,
                    ratio_ir::SectionKind::Data,
                    Some((Arc::clone(t), *ty)),
                    Box::default(),
                ) {
                    Ok(section) => {
                        if let Some(acc) = self.prompts.last_mut() {
                            acc.push(section);
                        }
                    }
                    Err(f) => return self.fault_at(f, Labels::NONE, Loc::default()),
                }
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.mode = Mode::Ret(Value::unit());
            }
            PPrompt::Section(..) => {
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.section_next(p, list, idx, Held::new());
            }
            PPrompt::If(c, then, else_) => {
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.ctl.push(K::PromptIf(*then, *else_));
                self.mode = Mode::Eval(*c);
            }
            PPrompt::For(_, iter, _) => {
                self.ctl.push(K::PromptRun { list, idx: idx + 1 });
                self.ctl.push(K::PromptForInit { list, idx });
                self.mode = Mode::Eval(*iter);
            }
        }
    }

    pub(super) fn section_next(&mut self, p: &Prepared, list: u32, idx: u32, vals: Held) {
        let Some(PPrompt::Section(kind, xs)) = p.prompts[list as usize].get(idx as usize) else {
            return;
        };
        if let Some(x) = xs.get(vals.len()) {
            self.ctl.push(K::Section { list, idx, vals });
            self.mode = Mode::Eval(*x);
            return;
        }
        let vals = vals.into_vals(&mut self.credit);
        let loc = p.node(xs.first().copied().unwrap_or(0)).loc;
        let mut built: Vec<Section> = Vec::new();
        // `include` splices the included prompt's sections: copying them is charged, steps in
        // proportion to what it copies and heap for each section. Each is marked as included,
        // so its `context` renders framed as data (chapter 05, framing rule 6), however deep. A
        // `priority` clause's splice adds no mark and removes none: a section the clause wraps
        // renders as written in place, and an included one stays as it was.
        if matches!(
            kind,
            ratio_ir::SectionKind::Include | ratio_ir::SectionKind::IncludeInline
        ) && let Some(Repr::Prompt(inner)) = vals.first().map(|v| &v.repr)
        {
            let labels = vals.first().map_or(Labels::NONE, |v| v.labels);
            let work = inner
                .sections
                .iter()
                .fold(0u64, |w, s| w.saturating_add(1 + s.values.len() as u64));
            if let Err(e) = self.charge(steps_for(work), loc) {
                return self.fail(e);
            }
            for s in &inner.sections {
                let values = s
                    .values
                    .iter()
                    .map(|v| v.clone().with_labels(labels))
                    .collect();
                match Section::new(&self.heap, s.kind, s.format.clone(), values) {
                    Ok(section) => {
                        let section = section.with_priority(s.priority).with_kept(s.kept);
                        let mark = *kind == ratio_ir::SectionKind::Include || s.included;
                        built.push(if mark {
                            section.into_included()
                        } else {
                            section
                        });
                    }
                    Err(f) => return self.fault_at(f, labels, loc),
                }
            }
        } else {
            match Section::new(&self.heap, *kind, None, vals.into_boxed_slice()) {
                Ok(section) => built.push(section),
                Err(f) => return self.fault_at(f, Labels::NONE, loc),
            }
        }
        if let Some(acc) = self.prompts.last_mut() {
            acc.extend(built);
        }
        self.mode = Mode::Ret(Value::unit());
    }

    pub(super) fn prompt_for_next(&mut self, p: &Prepared) {
        let loc = Loc::default();
        if let Err(e) = self.charge(1, loc) {
            return self.fail(e);
        }
        let Some(K::PromptFor { pat, body, iter }) = self.ctl.last_mut() else {
            return;
        };
        let (pat, body) = (*pat, *body);
        let item = match iter {
            Iter::List(c, labels) => c.next().map(|v| v.with_labels(*labels)),
            Iter::Map(c, labels) => {
                let labels = *labels;
                c.next().and_then(|(k, v)| {
                    Value::new_tuple(
                        &self.heap,
                        vec![k.with_labels(labels), v.with_labels(labels)],
                    )
                    .ok()
                })
            }
            Iter::Range { next, end, labels } => {
                if *next < *end {
                    let v = i64::try_from(*next).unwrap_or(i64::MAX);
                    *next += 1;
                    Some(Value::int(v).with_labels(*labels))
                } else {
                    None
                }
            }
            _ => None,
        };
        let Some(item) = item else {
            self.ctl.pop();
            self.mode = Mode::Ret(Value::unit());
            return;
        };
        match self.matches(p, pat, &item, loc) {
            Ok(true) => self.push_prompt_run(body),
            Ok(false) => self.invalid("a prompt `for` pattern did not match", item.labels, loc),
            Err(e) => self.fail(e),
        }
    }
}
