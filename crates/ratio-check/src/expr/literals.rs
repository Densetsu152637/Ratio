//! Literals, tuples, lists and records.

use std::collections::HashSet;

use ratio_syntax::Span;
use ratio_syntax::ast::{self, Expr, FieldInit, Lit, RecordLit, StrPart};

use crate::body::Body;
use crate::check::Checker;
use crate::diag::Code;
use crate::pattern::quote;
use crate::tables::{Coercion, Key};
use crate::types::{Erase, Field, Ty, TypeId};

/// What a record literal is checked against: its declared fields, the type they came from,
/// and the code a field mistake is reported with.
struct RecordCx<'a> {
    declared: Option<&'a [Field]>,
    target: Option<TypeId>,
    code: Code,
}

impl Checker<'_> {
    pub(super) fn literal(
        &mut self,
        b: &mut Body,
        lit: &Lit,
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        match lit {
            Lit::Int(_) | Lit::Quantity(_) => TypeId::INT,
            Lit::Float(_) => TypeId::FLOAT,
            Lit::Duration(_) => TypeId::DURATION,
            Lit::Money(_) => TypeId::MONEY,
            Lit::Bool(_) => TypeId::BOOL,
            Lit::None => {
                // Where an enum with a `none` variant (`ContextMode`) is expected, `none` is
                // that variant, as a contextual variant would be.
                if let Some(target) = expected
                    && let Some(id) = self.types.as_enum(target)
                    && let Some(index) = self.types.enum_def(id).variant("none")
                {
                    self.res(b, span, crate::tables::Res::Variant(id, index));
                    return target;
                }
                self.types.option(TypeId::NEVER)
            }
            Lit::Str(s) => {
                // The literal is as trusted as the least trusted value it interpolates: any
                // value that may hold untrusted text (a type parameter included) makes it
                // `Untrusted<Str>`; a `Brief`, with only trusted text otherwise, a `Brief`
                // (a task the harness words around a task it was given); a statically secret
                // value makes it secret.
                let mut tainted = false;
                let mut brief = false;
                let mut secret = false;
                let mut plain = true;
                for part in &s.parts {
                    if let StrPart::Interp { expr, .. } = part {
                        plain = false;
                        let t = self.expr(b, expr, None);
                        let t = self.types.resolve(t);
                        secret |= self.types.secret_inside(t);
                        let t = self.types.erase(t, Erase::Secret);
                        if t == TypeId::BRIEF {
                            brief = true;
                        } else {
                            tainted |= self.types.tainted(t);
                        }
                    }
                }
                let text = if tainted {
                    TypeId::UNTRUSTED_STR
                } else if brief {
                    TypeId::BRIEF
                } else {
                    TypeId::STR
                };
                if secret {
                    return self.types.secret(text);
                }
                let target = expected.map(|t| self.strip_option(t));
                if plain && let Some(target) = target {
                    if self.is_named(target, "ModelRef") {
                        self.table(b.module)
                            .coercions
                            .insert(Key::from(span), Coercion::ModelName);
                        return target;
                    }
                    if target == TypeId::TOOL_NAME {
                        let written = ratio_names::plain_text(s).unwrap_or_default();
                        self.dialect_tool(b.origin(), &written, span);
                        self.table(b.module)
                            .coercions
                            .insert(Key::from(span), Coercion::ToolPattern);
                        return TypeId::TOOL_NAME;
                    }
                }
                text
            }
        }
    }

    /// `t` without one option layer.
    pub(crate) fn strip_option(&self, t: TypeId) -> TypeId {
        match self.types.get(t) {
            Ty::Option(inner) => *inner,
            _ => t,
        }
    }

    /// Whether `t` is the prelude's enum `name`.
    pub(crate) fn is_named(&self, t: TypeId, name: &str) -> bool {
        self.types.as_enum(t).is_some_and(|id| {
            self.types.enum_def(id).name == name && self.prelude_enum(name) == Some(id)
        })
    }

    pub(crate) fn prelude_enum(&self, name: &str) -> Option<crate::types::EnumId> {
        let index = *self.std[0].scope.get(name)?;
        match self.std_sigs[0][index] {
            crate::check::ItemSig::Enum(id) => Some(id),
            _ => None,
        }
    }

    pub(super) fn tuple_expectation(
        &self,
        expected: Option<TypeId>,
        n: usize,
    ) -> Vec<Option<TypeId>> {
        match expected.map(|t| self.types.get(t)) {
            Some(Ty::Tuple(ts)) if ts.len() == n => ts.iter().map(|t| Some(*t)).collect(),
            _ => vec![None; n],
        }
    }

    pub(super) fn tuple(
        &mut self,
        b: &mut Body,
        items: &[Expr],
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        if items.len() > 8 {
            self.report(
                b.origin(),
                Code::TupleArity,
                span,
                format!("a tuple has at most 8 elements, this one {}", items.len()),
            );
        }
        let wants = self.tuple_expectation(expected, items.len());
        let ts = items
            .iter()
            .zip(wants)
            .map(|(x, want)| self.expr(b, x, want))
            .collect();
        if items.len() > 8 {
            return TypeId::ERROR;
        }
        self.types.tuple(ts)
    }

    pub(super) fn list(
        &mut self,
        b: &mut Body,
        items: &[ast::ListItem],
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let target = expected.map(|t| self.strip_option(t));
        if target == Some(TypeId::TOOL_SET) {
            for item in items {
                if item.spread {
                    let list = self.types.list(TypeId::TOOL_NAME);
                    self.expect(b, &item.expr, list);
                } else {
                    self.expect(b, &item.expr, TypeId::TOOL_NAME);
                }
            }
            self.table(b.module)
                .coercions
                .insert(Key::from(span), Coercion::ToolSet);
            return TypeId::TOOL_SET;
        }
        let want = match target.map(|t| self.types.get(t)) {
            Some(Ty::List(elem)) => Some(*elem),
            _ => None,
        };
        let mut found: Vec<(TypeId, Span)> = Vec::with_capacity(items.len());
        for item in items {
            if item.spread {
                let want_list = want.map(|w| self.types.list(w));
                let t = self.expr(b, &item.expr, want_list);
                let resolved = self.types.resolve(t);
                match self.types.get(resolved) {
                    Ty::List(elem) => found.push((*elem, item.expr.span)),
                    Ty::Error | Ty::Never => found.push((TypeId::NEVER, item.expr.span)),
                    _ => {
                        let shown = self.types.display(t);
                        self.report(
                            b.origin(),
                            Code::Mismatch,
                            item.expr.span,
                            format!("`..` splices a list, not `{shown}`"),
                        );
                    }
                }
            } else {
                found.push((self.expr(b, &item.expr, want), item.expr.span));
            }
        }
        let elem = if found.is_empty() {
            want.unwrap_or(TypeId::NEVER)
        } else {
            self.join_all(b, &found, want, span)
        };
        self.types.list(elem)
    }

    /// The common supertype of `found`; without one, each is checked against `expected` (when
    /// there is one, which is then the result), or `C0020` is reported.
    pub(crate) fn join_all(
        &mut self,
        b: &Body,
        found: &[(TypeId, Span)],
        expected: Option<TypeId>,
        span: Span,
    ) -> TypeId {
        let mut acc = Some(TypeId::NEVER);
        // Either side of a join can lose its harness type, including an earlier input.
        for (t, _) in found {
            acc = acc.and_then(|a| self.join_at(b, span, a, *t));
        }
        if let Some(acc) = acc {
            return acc;
        }
        if let Some(want) = expected {
            for (t, at) in found {
                self.mismatch(b, *at, *t, want);
            }
            return want;
        }
        let shown: Vec<String> = found.iter().map(|(t, _)| self.types.display(*t)).collect();
        let shown: Vec<&str> = shown.iter().map(String::as_str).collect();
        self.report(
            b.origin(),
            Code::NoCommonType,
            span,
            format!("these have no common type: {}", quote(&shown)),
        );
        TypeId::ERROR
    }

    /// A record literal: against an expected record type (exactly its fields), a
    /// `Map<Str, V>` (a map), a `ToolSet` (`{ need, want }`), or on its own. Field mistakes
    /// are reported with `code` (`C0006`, or `C0007` for a variant's payload).
    pub(crate) fn record_lit(
        &mut self,
        b: &mut Body,
        lit: &RecordLit,
        expected: Option<TypeId>,
        code: Code,
    ) -> TypeId {
        let target = expected.map(|t| self.strip_option(t));
        if target == Some(TypeId::TOOL_SET) {
            return self.tool_set_record(b, lit, code);
        }
        if let Some(target) = target
            && let Ty::Map(key, value) = self.types.get(target).clone()
            && self.types.subtype(&mut self.memo, TypeId::STR, key)
        {
            self.record_to_map(b, lit, value, code);
            return target;
        }
        let declared: Option<Vec<Field>> = target.and_then(|t| match self.types.get(t) {
            Ty::Record(fields) => Some(fields.to_vec()),
            _ => None,
        });
        let cx = RecordCx {
            declared: declared.as_deref(),
            target,
            code,
        };
        let mut given: Vec<Field> = Vec::new();
        let mut written: HashSet<&str> = HashSet::new();
        let mut base: Vec<Field> = Vec::new();
        let mut base_span = lit.span;
        for init in &lit.fields {
            let (name, span, value_ty) = match init {
                FieldInit::Spread(x) => {
                    if let Some(fields) = self.spread_fields(b, x, code) {
                        base = fields;
                    }
                    base_span = x.span;
                    continue;
                }
                FieldInit::Field { name, value } => {
                    let want = self.field_expectation(declared.as_deref(), &name.name);
                    let t = self.expr(b, value, want);
                    (name, value.span, t)
                }
                FieldInit::Shorthand(id) => {
                    let want = self.field_expectation(declared.as_deref(), &id.name);
                    let t = self.name_expr(b, id, want, id.span);
                    self.record_type(b.module, id.span, t);
                    (id, id.span, t)
                }
            };
            self.given_field(b, &cx, (&mut written, &mut given), name, (span, value_ty));
        }
        self.fill_from_spread(b, &cx, (&written, &mut given), (base, base_span));
        let Some(fields) = cx.declared else {
            return self.types.record(given);
        };
        self.report_missing(b, lit, &cx, fields, given);
        // The literal has exactly the declared fields, each checked against its type.
        target.unwrap_or(TypeId::ERROR)
    }

    /// A `ToolSet` record (`{ need, want }`), built from its written fields only.
    fn tool_set_record(&mut self, b: &mut Body, lit: &RecordLit, code: Code) -> TypeId {
        // A `ToolSet` record is built from its written fields only, so a spread is
        // refused as in a configuration record (`C0047`) rather than dropped.
        for init in &lit.fields {
            if let FieldInit::Spread(x) = init {
                self.report(
                    b.origin(),
                    Code::ConfigSpread,
                    x.span,
                    "a `ToolSet` record takes no `..` spread: write `need` and `want`".to_owned(),
                );
            }
        }
        let names = self.types.list(TypeId::TOOL_NAME);
        let shape = self.types.record(vec![
            Field {
                name: "need".into(),
                ty: names,
                optional: true,
            },
            Field {
                name: "want".into(),
                ty: names,
                optional: true,
            },
        ]);
        let got = self.record_lit(b, lit, Some(shape), code);
        self.mismatch(b, lit.span, got, shape);
        self.table(b.module)
            .coercions
            .insert(Key::from(lit.span), Coercion::ToolSet);
        TypeId::TOOL_SET
    }

    /// A record literal where a `Map<Str, V>` is expected: each field is a `V`.
    fn record_to_map(&mut self, b: &mut Body, lit: &RecordLit, value: TypeId, code: Code) {
        for init in &lit.fields {
            match init {
                FieldInit::Field { value: v, .. } => {
                    self.expect(b, v, value);
                }
                FieldInit::Shorthand(id) => {
                    let t = self.name_expr(b, id, Some(value), id.span);
                    self.record_type(b.module, id.span, t);
                    self.mismatch(b, id.span, t, value);
                }
                FieldInit::Spread(x) => {
                    self.report(
                        b.origin(),
                        code,
                        x.span,
                        "a map built from a record literal cannot spread".to_owned(),
                    );
                }
            }
        }
        self.table(b.module)
            .coercions
            .insert(Key::from(lit.span), Coercion::RecordToMap);
    }

    /// The fields a spread (`..x`) brings, when `x` is a record; a `Quote`, `Verified` or
    /// `Computed` cannot be spread, and anything else is not a record.
    fn spread_fields(&mut self, b: &mut Body, x: &Expr, code: Code) -> Option<Vec<Field>> {
        let t = self.expr(b, x, None);
        let resolved = self.types.resolve(t);
        match self.types.get(resolved) {
            Ty::Record(fields) => return Some(fields.to_vec()),
            Ty::Error => {}
            // A spread would build a record that looks like a `Quote` nobody checked.
            Ty::Quote => {
                self.report(
                    b.origin(),
                    Code::QuoteUnchecked,
                    x.span,
                    "a `Quote` cannot be spread: only checking a reply against its evidence makes one"
                        .to_owned(),
                );
            }
            // A spread would build a record that looks like a `Verified` nobody made.
            Ty::Verified => {
                self.report(
                    b.origin(),
                    Code::VerifiedUnminted,
                    x.span,
                    "a `Verified` cannot be spread: only `model.verify_example` makes one"
                        .to_owned(),
                );
            }
            // A spread would build a record that looks like a `Computed` nobody
            // evaluated.
            Ty::Computed(_) => {
                self.report(
                    b.origin(),
                    Code::ComputedUnminted,
                    x.span,
                    "a `Computed` cannot be spread: only an evaluator makes one".to_owned(),
                );
            }
            _ => {
                let shown = self.types.display(t);
                self.report(
                    b.origin(),
                    code,
                    x.span,
                    format!("`..` spreads a record, not `{shown}`"),
                );
            }
        }
        None
    }

    /// Checks a written field (`name: value_ty` at `span`) and records it as given, unless the
    /// name was already written (reported).
    fn given_field<'l>(
        &mut self,
        b: &mut Body,
        cx: &RecordCx<'_>,
        (written, given): (&mut HashSet<&'l str>, &mut Vec<Field>),
        name: &'l ast::Ident,
        (span, value_ty): (Span, TypeId),
    ) {
        if !written.insert(&name.name) {
            self.report(
                b.origin(),
                cx.code,
                name.span,
                format!("the field `{}` is given twice", name.name),
            );
            return;
        }
        if let Some(fields) = cx.declared {
            if let Some(f) = crate::types::field_index(fields, &name.name).map(|i| &fields[i]) {
                let want = if f.optional {
                    self.types.option(f.ty)
                } else {
                    f.ty
                };
                self.mismatch(b, span, value_ty, want);
            } else {
                let shown = self.types.display(cx.target.unwrap_or(TypeId::ERROR));
                self.report(
                    b.origin(),
                    cx.code,
                    name.span,
                    format!("`{shown}` has no field `{}`", name.name),
                );
            }
        }
        given.push(Field {
            name: name.name.as_str().into(),
            ty: value_ty,
            optional: false,
        });
    }

    /// Spread fields fill what was not written; against a declared type, those it does not
    /// declare are left out (spread builds narrower records), the others are checked.
    fn fill_from_spread(
        &mut self,
        b: &mut Body,
        cx: &RecordCx<'_>,
        (written, given): (&HashSet<&str>, &mut Vec<Field>),
        (base, base_span): (Vec<Field>, Span),
    ) {
        for f in base {
            if written.contains(&*f.name) {
                continue;
            }
            if let Some(fields) = cx.declared {
                let Some(want) = crate::types::field_index(fields, &f.name).map(|i| &fields[i])
                else {
                    continue;
                };
                let want = if want.optional {
                    self.types.option(want.ty)
                } else {
                    want.ty
                };
                let got = if f.optional {
                    self.types.option(f.ty)
                } else {
                    f.ty
                };
                self.mismatch(b, base_span, got, want);
            }
            given.push(f);
        }
    }

    /// `C0006`: the declared fields a literal leaves out.
    fn report_missing(
        &mut self,
        b: &mut Body,
        lit: &RecordLit,
        cx: &RecordCx<'_>,
        fields: &[Field],
        mut given: Vec<Field>,
    ) {
        given.sort_by(|a, b| a.name.cmp(&b.name));
        let missing: Vec<&str> = fields
            .iter()
            .filter(|f| !f.optional && crate::types::field_index(&given, &f.name).is_none())
            .map(|f| &*f.name)
            .collect();
        if !missing.is_empty() {
            let shown = self.types.display(cx.target.unwrap_or(TypeId::ERROR));
            self.report(
                b.origin(),
                cx.code,
                lit.span,
                format!("missing field(s) {} of `{shown}`", quote(&missing)),
            );
        }
    }

    fn field_expectation(&mut self, declared: Option<&[Field]>, name: &str) -> Option<TypeId> {
        let fields = declared?;
        let f = &fields[crate::types::field_index(fields, name)?];
        // An optional field of an enum with a `none` variant (`context?: ContextMode`) expects
        // the enum, so `context: none` is the variant; omitting the field leaves it absent.
        let none_variant = self
            .types
            .as_enum(f.ty)
            .is_some_and(|id| self.types.enum_def(id).variant("none").is_some());
        Some(if f.optional && !none_variant {
            self.types.option(f.ty)
        } else {
            f.ty
        })
    }
}
