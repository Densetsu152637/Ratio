//! Prompt bodies and sections, and variant literals.

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, ExprKind, Lit, RecordLit};

use crate::body::Body;
use crate::call::SArg;
use crate::check::Checker;
use crate::diag::Code;
use crate::tables::Key;
use crate::types::{Ty, TypeId};

impl Checker<'_> {
    /// A prompt body: `TrustedPrompt` when every section holds trusted content only (no
    /// `data`, `image` or `context` section, no `Brief` task, no included untrusted prompt),
    /// else `Prompt` (chapter 05). The instruction positions (`system`, `instruct`, `note`,
    /// `example`, `steps`) take trusted text only and `task` takes a `Brief`, so untrusted
    /// text there is refused (`C0035`); the sections that frame it (`data`) take anything.
    pub(crate) fn prompt_body(&mut self, b: &mut Body, body: &ast::PromptBody) -> TypeId {
        let mut trusted = true;
        for section in &body.sections {
            trusted &= self.section(b, section);
        }
        if trusted {
            TypeId::TRUSTED_PROMPT
        } else {
            TypeId::PROMPT
        }
    }

    /// Checks a section and its `priority` clause; whether its content is trusted.
    fn section(&mut self, b: &mut Body, section: &ast::Section) -> bool {
        let trusted = self.section_kind(b, section);
        match &section.priority {
            Some(priority) => self.priority_clause(b, section, priority, trusted),
            None => trusted,
        }
    }

    /// `S priority n` (slice S): an unmarked `include` of `model.prioritize(prompt { S }, n)`,
    /// recorded at the word `priority`. A section that is never trimmed has no priority (`C0059`), and a
    /// literal priority is 1 to 9. The prompt keeps the trust of `S`, as `model.prioritize` does.
    fn priority_clause(
        &mut self,
        b: &mut Body,
        section: &ast::Section,
        priority: &ast::Priority,
        trusted: bool,
    ) -> bool {
        use ast::SectionKind as S;
        let never_trimmed = match &section.kind {
            S::System(_) => Some("system"),
            S::Instruct(_) => Some("instruct"),
            S::Task(_) => Some("task"),
            S::Format(_) => Some("format"),
            S::Steps(_) => Some("steps"),
            S::Note(_) => Some("note"),
            _ => None,
        };
        if let Some(word) = never_trimmed {
            self.report(
                b.origin(),
                Code::PriorityClause,
                priority.at,
                format!("a `{word}` section is never trimmed, so it has no priority"),
            );
        }
        // A literal, or a negated one (`priority -1`), is checked here; any other value at run
        // time.
        let literal = match &priority.value.kind {
            ExprKind::Lit(Lit::Int(n)) => Some(i128::from(*n)),
            ExprKind::Unary {
                op: ast::UnaryOp::Neg,
                operand,
            } => match &operand.kind {
                ExprKind::Lit(Lit::Int(n)) => Some(-i128::from(*n)),
                _ => None,
            },
            _ => None,
        };
        if let Some(n) = literal
            && !(1..=9).contains(&n)
        {
            self.report(
                b.origin(),
                Code::PriorityClause,
                priority.value.span,
                format!("a priority is an integer from 1 to 9, not {n}"),
            );
        }
        let prompt = if trusted {
            TypeId::TRUSTED_PROMPT
        } else {
            TypeId::PROMPT
        };
        self.sugar_call(
            b,
            priority.at,
            ("model", "prioritize"),
            &[
                SArg::Typed(prompt, section.span),
                SArg::Expr(&priority.value),
            ],
            None,
        );
        trusted
    }

    /// Checks a section's own content; whether it is trusted.
    fn section_kind(&mut self, b: &mut Body, section: &ast::Section) -> bool {
        use ast::SectionKind as S;
        match &section.kind {
            S::System(e) => self.section_system(b, e),
            S::Instruct(e) => self.text_section(b, e, TypeId::STR, "the `instruct` section"),
            S::Note(e) => self.text_section(b, e, TypeId::STR, "the `note` section"),
            S::Task(e) => self.text_section(b, e, TypeId::BRIEF, "the `task` section"),
            S::Example { input, output } => {
                let a = self.text_section(b, input, TypeId::STR, "an `example` section");
                self.text_section(b, output, TypeId::STR, "an `example` section") && a
            }
            S::Steps(e) => {
                let list = self.types.list(TypeId::STR);
                let t = self.expr(b, e, Some(list));
                self.mismatch_at(b, e.span, t, list, Some("the `steps` section"))
            }
            S::Data { value, label } => {
                self.expr(b, value, None);
                if let Some(label) = label {
                    self.expect(b, label, TypeId::UNTRUSTED_STR);
                }
                false
            }
            S::Image { value, label } => {
                self.expect(b, value, TypeId::IMAGE);
                if let Some(label) = label {
                    self.expect(b, label, TypeId::UNTRUSTED_STR);
                }
                false
            }
            S::Format(t) => self.section_format(b, t),
            S::Context(e) => self.section_context(b, e),
            S::Include(e) => {
                let t = self.expect(b, e, TypeId::PROMPT);
                self.types.resolve(t) == TypeId::TRUSTED_PROMPT
            }
            S::Examples { pool, args } => self.examples_section(b, section.span, pool, args),
            S::If { cond, then, else_ } => {
                self.expect(b, cond, TypeId::BOOL);
                let mut trusted = self.prompt_body(b, then) == TypeId::TRUSTED_PROMPT;
                if let Some(other) = else_ {
                    trusted &= self.prompt_body(b, other) == TypeId::TRUSTED_PROMPT;
                }
                trusted
            }
            S::For {
                pattern,
                iter,
                body,
            } => self.section_for(b, pattern, iter, body),
        }
    }

    /// The `system` section: a prompt stays trusted, anything else must be text.
    fn section_system(&mut self, b: &mut Body, e: &ast::Expr) -> bool {
        let t = self.expr(b, e, None);
        let t = self.types.resolve(t);
        let prompt = self.types.subtype(&mut self.memo, t, TypeId::PROMPT)
            && !self.types.subtype(&mut self.memo, t, TypeId::UNTRUSTED_STR);
        let want = if prompt {
            TypeId::TRUSTED_PROMPT
        } else {
            TypeId::STR
        };
        self.mismatch_at(b, e.span, t, want, Some("the `system` section"))
    }

    /// The `format` section: its type must have a schema.
    fn section_format(&mut self, b: &mut Body, t: &ast::Type) -> bool {
        let tparams = b.tparams.clone();
        let ty = self.lower_type(b.origin(), &tparams, t);
        self.require_schema(b, ty, t.span, "a `format` section's type");
        // Lowering resolves it for the schema a `format` section renders (stage 12).
        self.record_type(b.module, t.span, ty);
        true
    }

    /// The `context` section: a transcript or a conversation.
    fn section_context(&mut self, b: &mut Body, e: &ast::Expr) -> bool {
        let t = self.expr(b, e, None);
        let conv = self.types.handle(crate::types::Handle::Conversation);
        if !self.types.subtype(&mut self.memo, t, TypeId::TRANSCRIPT)
            && !self.types.subtype(&mut self.memo, t, conv)
        {
            self.mismatch(b, e.span, t, TypeId::TRANSCRIPT);
        }
        false
    }

    /// A `for` section: its body's prompt, with the loop's pattern in scope.
    fn section_for(
        &mut self,
        b: &mut Body,
        pattern: &ast::Pattern,
        iter: &ast::Expr,
        body: &ast::PromptBody,
    ) -> bool {
        b.push_scope();
        let elem = self.iterated(b, iter);
        self.irrefutable_binding(b, pattern, elem);
        let trusted = self.prompt_body(b, body) == TypeId::TRUSTED_PROMPT;
        b.pop_scope();
        trusted
    }

    /// A section of text that must fit `want` (`Str`, or `Brief` for `task`); whether the
    /// prompt stays trusted (a `Brief` task makes it a `Prompt`).
    ///
    /// The expression is checked expecting `Str` even for `task`: an expected `Brief` would
    /// instantiate a generic call at `Brief` (`apply(|s| s, trusted)`) and make the prompt
    /// untrusted needlessly; whether it fits is then decided against `want`.
    fn text_section(&mut self, b: &mut Body, e: &Expr, want: TypeId, position: &str) -> bool {
        let t = self.expr(b, e, Some(TypeId::STR));
        let fits = self.mismatch_at(b, e.span, t, want, Some(position));
        let t = self.types.resolve(t);
        fits && !self.types.tainted(t)
    }

    /// Reports `ty` unless it is schema-able (`C0038`); `what` says what must be.
    pub(crate) fn require_schema(&mut self, b: &Body, ty: TypeId, span: Span, what: &str) {
        let ty = self.types.resolve(ty);
        if ty == TypeId::ERROR || self.types.has_vars(ty) {
            return;
        }
        if let Err(why) = crate::schema::schema_able(&mut self.types, ty) {
            let shown = self.types.display(ty);
            self.report(
                b.origin(),
                Code::NotSchemaable,
                span,
                format!("{what} must be schema-able, and `{shown}` is not: {why}"),
            );
        }
    }

    pub(super) fn variant_lit(
        &mut self,
        b: &mut Body,
        path: &[ast::Ident],
        fields: &RecordLit,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let target = expected.map(|t| self.strip_option(t));
        let Some((enum_id, index)) = self.resolve_variant(b, path, target, span) else {
            // The fields are not checked: without the variant, their names mean nothing.
            let _ = fields;
            return TypeId::ERROR;
        };
        if self.prelude_enum("Locked") == Some(enum_id) {
            self.report(
                b.origin(),
                Code::UnknownVariant,
                span,
                "`Locked` values can only be produced by model refinement".to_owned(),
            );
            return TypeId::ERROR;
        }
        self.table(b.module)
            .res
            .insert(Key::from(span), crate::tables::Res::Variant(enum_id, index));
        let (ty, fresh) = self.enum_instance(enum_id, target);
        let Some(payload) = self.types.payload(ty, index) else {
            let name = &self.types.enum_def(enum_id).variants[index].name;
            let message =
                format!("the variant `{name}` has no payload; write it without `{{ … }}`");
            self.report(b.origin(), Code::UnknownVariant, span, message);
            return TypeId::ERROR;
        };
        let got = self.record_lit(b, fields, Some(payload), Code::UnknownVariant);
        self.types.subtype(&mut self.memo, got, payload);
        let ty = self.types.resolve(ty);
        if fresh {
            self.unbound_args(b, ty, span);
        }
        ty
    }

    /// The enum type for a variant of `enum_id`: the expected type's arguments when it is that
    /// enum, else a fresh inference variable per parameter (then `true`).
    pub(crate) fn enum_instance(
        &mut self,
        enum_id: crate::types::EnumId,
        target: Option<TypeId>,
    ) -> (TypeId, bool) {
        if let Some(t) = target
            && let Ty::Enum(id, _) = self.types.get(t)
            && *id == enum_id
        {
            return (t, false);
        }
        if let Some(t) = target
            && let Ty::Untrusted(inner) = self.types.get(t)
            && self.types.as_enum(*inner) == Some(enum_id)
        {
            return (*inner, false);
        }
        let params = self.types.enum_def(enum_id).params.clone();
        let fresh = !params.is_empty();
        let args = params.into_iter().map(|p| self.types.new_var(p)).collect();
        (self.types.enum_type(enum_id, args), fresh)
    }

    /// Reports type arguments of `ty` (an enum instance) that inference left open.
    pub(crate) fn unbound_args(&mut self, b: &Body, ty: TypeId, span: Span) {
        let Ty::Enum(_, args) = self.types.get(ty).clone() else {
            return;
        };
        for arg in &args {
            if let Ty::Var(v) = *self.types.get(*arg) {
                let param = self.types.vars[v.0 as usize].param;
                let name = self.types.param_def(param).name.clone();
                self.report(
                    b.origin(),
                    Code::CannotInfer,
                    span,
                    format!(
                        "the type parameter `{name}` cannot be inferred here; annotate the binding"
                    ),
                );
                self.types.bind_var(v, TypeId::ERROR);
            }
        }
    }
}
