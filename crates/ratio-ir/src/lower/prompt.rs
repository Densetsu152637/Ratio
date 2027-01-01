//! Prompt bodies: parts, examples and priorities.

use super::call::CallSite;
use super::items::type_text;
use super::{Lowerer, Res_, internal};
use crate::ir::{Expr, ExprKind, PromptPart, SectionKind};
use ratio_check::{Key, Ty};
use ratio_syntax::Span;
use ratio_syntax::ast::{self, Arg};

impl Lowerer<'_> {
    pub(super) fn prompt_expr(&mut self, body: &ast::PromptBody) -> Res_<Expr> {
        let parts = self.prompt_parts(body)?;
        let trusted = self
            .type_at(body.span)
            .is_some_and(|ty| matches!(self.checked.types.get(ty), Ty::TrustedPrompt));
        Ok(self.expr_of(ExprKind::Prompt { parts, trusted }, body.span))
    }

    fn prompt_parts(&mut self, body: &ast::PromptBody) -> Res_<Vec<PromptPart>> {
        self.enter()?;
        let out = body
            .sections
            .iter()
            .map(|s| {
                let part = self.prompt_section(s)?;
                match &s.priority {
                    None => Ok(part),
                    Some(priority) => self.prioritised(part, priority, s.span),
                }
            })
            .collect::<Res_<Vec<_>>>()?;
        self.leave();
        Ok(out)
    }

    /// One section as a part, without its priority.
    fn prompt_section(&mut self, s: &ast::Section) -> Res_<PromptPart> {
        use ast::SectionKind as S;
        let one = |this: &mut Self, kind: SectionKind, x: &ast::Expr| {
            Ok(PromptPart::Section(kind, vec![this.expr(x)?]))
        };
        match &s.kind {
            S::System(x) => one(self, SectionKind::System, x),
            S::Instruct(x) => one(self, SectionKind::Instruct, x),
            S::Task(x) => {
                let kind = self.task_kind(x);
                one(self, kind, x)
            }
            S::Steps(x) => one(self, SectionKind::Steps, x),
            S::Context(x) => one(self, SectionKind::Context, x),
            S::Note(x) => one(self, SectionKind::Note, x),
            S::Include(x) => one(self, SectionKind::Include, x),
            S::Examples { pool, args } => {
                // `include model.examples(…)` or `include model.examples_framed(…)`, which
                // of them the checker chose by the pool's type.
                let call = self.examples_call(s.span, pool, args)?;
                Ok(PromptPart::Section(SectionKind::Include, vec![call]))
            }
            S::Data { value, label } => self.labelled(SectionKind::Data, value, label.as_ref()),
            S::Image { value, label } => self.labelled(SectionKind::Image, value, label.as_ref()),
            S::Example { input, output } => Ok(PromptPart::Section(
                SectionKind::Example,
                vec![self.expr(input)?, self.expr(output)?],
            )),
            S::Format(t) => {
                let ty = match self.type_at(t.span) {
                    Some(id) => Some(self.type_index(id)?),
                    None => None,
                };
                Ok(PromptPart::Format(type_text(t), ty))
            }
            S::If { cond, then, else_ } => Ok(PromptPart::If {
                cond: self.expr(cond)?,
                then: self.prompt_parts(then)?,
                else_: match else_ {
                    Some(b) => self.prompt_parts(b)?,
                    None => Vec::new(),
                },
            }),
            S::For {
                pattern,
                iter,
                body,
            } => self.for_section(pattern, iter, body),
        }
    }

    /// Only a `Brief` from elsewhere is framed; `Str` and `UserText` are not.
    fn task_kind(&self, x: &ast::Expr) -> SectionKind {
        let brief = self.type_at(x.span).is_some_and(|t| {
            matches!(
                self.checked.types.get(t),
                Ty::Brief | Ty::UntrustedStr | Ty::Param(_)
            )
        });
        if brief {
            SectionKind::TaskBrief
        } else {
            SectionKind::Task
        }
    }

    fn for_section(
        &mut self,
        pattern: &ast::Pattern,
        iter: &ast::Expr,
        body: &ast::PromptBody,
    ) -> Res_<PromptPart> {
        let iter = self.expr(iter)?;
        let pattern = self.pattern(pattern, None)?;
        Ok(PromptPart::For {
            pattern,
            iter,
            body: self.prompt_parts(body)?,
        })
    }

    /// A `data` or `image` section: the value, then its label when it has one.
    fn labelled(
        &mut self,
        kind: SectionKind,
        value: &ast::Expr,
        label: Option<&ast::Expr>,
    ) -> Res_<PromptPart> {
        let mut xs = vec![self.expr(value)?];
        if let Some(l) = label {
            xs.push(self.expr(l)?);
        }
        Ok(PromptPart::Section(kind, xs))
    }

    /// The call an `examples` section lowers to, as the checker recorded it at the section's
    /// span: the pool is the receiver, the named arguments follow in the order written.
    fn examples_call(&mut self, span: Span, pool: &ast::Expr, args: &[Arg]) -> Res_<Expr> {
        let Some(info) = self.table().calls.get(&Key::from(span)).cloned() else {
            return internal(format!(
                "an `examples` section at {}:{} the checker did not record",
                span.line, span.col
            ));
        };
        let checked_trusted_examples = info.callee.is_some_and(|callee| {
            self.checked.builtin_name(callee).as_deref() == Some("model.examples")
        });
        let receiver = self.expr(pool)?;
        let site = CallSite {
            span,
            callee: pool,
            target: info.callee,
            type_args: &info.type_args,
            sources: &info.args,
        };
        let mut call = self.finish_call(&site, Some(receiver), args)?;
        // The recorded checked callee selects this signature only for an ExamplePool<Str>.
        if let ExprKind::Effect {
            builtin,
            trusted_prompt_result,
            ..
        } = &mut call.kind
            && checked_trusted_examples
            && builtin == "model.examples"
        {
            *trusted_prompt_result = true;
        }
        Ok(call)
    }

    /// `S priority n`: an `include-inline` of `model.prioritize(prompt { S }, n)`, the call as the
    /// checker recorded it at the word `priority`. The splice adds no included mark, so `S`
    /// renders as written in place (chapter 05, "Fitting a prompt").
    fn prioritised(
        &mut self,
        part: PromptPart,
        priority: &ast::Priority,
        span: Span,
    ) -> Res_<PromptPart> {
        let prompt = self.expr_of(
            ExprKind::Prompt {
                parts: vec![part],
                trusted: false,
            },
            span,
        );
        let level = self.expr(&priority.value)?;
        let call = self.sugar_builtin(priority.at, span, vec![prompt, level])?;
        Ok(PromptPart::Section(SectionKind::IncludeInline, vec![call]))
    }
}
