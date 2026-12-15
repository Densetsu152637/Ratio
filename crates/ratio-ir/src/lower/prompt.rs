//! Prompt bodies: parts, examples and priorities.

use super::items::type_text;
use super::{Lowerer, Res_, internal};
use crate::ir::{Expr, ExprKind, PromptPart, SectionKind};
use ratio_check::{Key, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg};

impl Lowerer<'_> {
    pub(super) fn prompt_expr(&mut self, body: &ast::PromptBody) -> Res_<Expr> {
        let parts = self.prompt_parts(body)?;
        Ok(self.expr_of(ExprKind::Prompt(parts), body.span))
    }

    pub(super) fn prompt_parts(&mut self, body: &ast::PromptBody) -> Res_<Vec<PromptPart>> {
        use ast::SectionKind as S;
        self.enter()?;
        let mut out = Vec::with_capacity(body.sections.len());
        for s in &body.sections {
            let part = match &s.kind {
                S::System(x) => PromptPart::Section(SectionKind::System, vec![self.expr(x)?]),
                S::Instruct(x) => PromptPart::Section(SectionKind::Instruct, vec![self.expr(x)?]),
                S::Task(x) => {
                    // Only a `Brief` from elsewhere is framed; `Str` and `UserText` are not.
                    let brief = self.type_at(x.span).is_some_and(|t| {
                        matches!(
                            self.checked.types.get(t),
                            Ty::Brief | Ty::UntrustedStr | Ty::Param(_)
                        )
                    });
                    let kind = if brief {
                        SectionKind::TaskBrief
                    } else {
                        SectionKind::Task
                    };
                    PromptPart::Section(kind, vec![self.expr(x)?])
                }
                S::Steps(x) => PromptPart::Section(SectionKind::Steps, vec![self.expr(x)?]),
                S::Context(x) => PromptPart::Section(SectionKind::Context, vec![self.expr(x)?]),
                S::Note(x) => PromptPart::Section(SectionKind::Note, vec![self.expr(x)?]),
                S::Include(x) => PromptPart::Section(SectionKind::Include, vec![self.expr(x)?]),
                S::Examples { pool, args } => {
                    // `include model.examples(…)` or `include model.examples_framed(…)`, which
                    // of them the checker chose by the pool's type.
                    let call = self.examples_call(s.span, pool, args)?;
                    PromptPart::Section(SectionKind::Include, vec![call])
                }
                S::Data { value, label } | S::Image { value, label } => {
                    let kind = if matches!(s.kind, S::Data { .. }) {
                        SectionKind::Data
                    } else {
                        SectionKind::Image
                    };
                    let mut xs = vec![self.expr(value)?];
                    if let Some(l) = label {
                        xs.push(self.expr(l)?);
                    }
                    PromptPart::Section(kind, xs)
                }
                S::Example { input, output } => PromptPart::Section(
                    SectionKind::Example,
                    vec![self.expr(input)?, self.expr(output)?],
                ),
                S::Format(t) => {
                    let ty = match self.type_at(t.span) {
                        Some(id) => Some(self.type_index(id)?),
                        None => None,
                    };
                    PromptPart::Format(type_text(t), ty)
                }
                S::If { cond, then, else_ } => PromptPart::If {
                    cond: self.expr(cond)?,
                    then: self.prompt_parts(then)?,
                    else_: match else_ {
                        Some(b) => self.prompt_parts(b)?,
                        None => Vec::new(),
                    },
                },
                S::For {
                    pattern,
                    iter,
                    body,
                } => {
                    let iter = self.expr(iter)?;
                    let pattern = self.pattern(pattern, None)?;
                    PromptPart::For {
                        pattern,
                        iter,
                        body: self.prompt_parts(body)?,
                    }
                }
            };
            out.push(match &s.priority {
                None => part,
                Some(priority) => self.prioritised(part, priority, s.span)?,
            });
        }
        self.leave();
        Ok(out)
    }

    /// The call an `examples` section lowers to, as the checker recorded it at the section's
    /// span: the pool is the receiver, the named arguments follow in the order written.
    pub(super) fn examples_call(
        &mut self,
        span: Span,
        pool: &ast::Expr,
        args: &[Arg],
    ) -> Res_<Expr> {
        let Some(info) = self.table().calls.get(&Key::from(span)).cloned() else {
            return internal(format!(
                "an `examples` section at {}:{} the checker did not record",
                span.line, span.col
            ));
        };
        let receiver = self.expr(pool)?;
        self.finish_call(
            span,
            pool,
            info.callee,
            &info.type_args,
            &info.args,
            Some(receiver),
            args,
        )
    }

    /// `S priority n`: an `include-inline` of `model.prioritize(prompt { S }, n)`, the call as the
    /// checker recorded it at the word `priority`. The splice adds no included mark, so `S`
    /// renders as written in place (chapter 05, "Fitting a prompt").
    pub(super) fn prioritised(
        &mut self,
        part: PromptPart,
        priority: &ast::Priority,
        span: Span,
    ) -> Res_<PromptPart> {
        let prompt = self.expr_of(ExprKind::Prompt(vec![part]), span);
        let level = self.expr(&priority.value)?;
        let call = self.sugar_builtin(priority.at, span, vec![prompt, level])?;
        Ok(PromptPart::Section(SectionKind::IncludeInline, vec![call]))
    }
}
