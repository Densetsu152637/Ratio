//! The schema metadata of a record field: descriptions and refinements from its attributes.

use ratio_syntax::ast::{self, ExprKind, Lit, StrPart, UnaryOp};

use crate::check::Checker;
use crate::diag::Code;
use crate::tables::Origin;
use crate::types::{FieldMeta, Ty, TypeId};

use super::{json_string, regex_problem};

impl Checker<'_> {
    /// The schema metadata a record field's declaration gives: its description (the trailing
    /// string, else the `///` comment) and its refinements, each checked against the field's
    /// type (`C0038`).
    pub(crate) fn field_meta(
        &mut self,
        origin: Origin,
        f: &ast::FieldType,
        ty: TypeId,
    ) -> FieldMeta {
        let mut meta = FieldMeta {
            description: self.field_description(origin, f),
            ..FieldMeta::default()
        };
        let inner = match self.types.get(ty) {
            Ty::Option(inner) => *inner,
            _ => ty,
        };
        for a in &f.attrs {
            let args: Vec<&ast::Expr> = a.args.iter().flatten().map(|x| &x.value).collect();
            if self.apply_attr(origin, a, inner, &args, &mut meta) == Some(false) {
                self.report_misfit(origin, f, a, ty);
            }
        }
        meta
    }

    /// A field's description: the trailing string, else the `///` comment.
    fn field_description(&mut self, origin: Origin, f: &ast::FieldType) -> Option<String> {
        if let Some(d) = &f.description {
            let text = plain(d);
            if text.is_none() {
                self.report(
                    origin,
                    Code::NotSchemaable,
                    d.span,
                    "a field description is plain text, without interpolations".to_owned(),
                );
            }
            text
        } else if f.docs.is_empty() {
            None
        } else {
            let lines: Vec<&str> = f
                .docs
                .iter()
                .map(|d| d.text.strip_prefix(' ').unwrap_or(&d.text).trim_end())
                .collect();
            Some(lines.join(
                "
",
            ))
        }
    }

    /// Records the refinement of one schema attribute `a` in `meta`, if it fits the field's
    /// (unwrapped) type `inner`: whether it does, or `None` when the attribute was refused with
    /// a report of its own (an unknown attribute, an invalid `@pattern`).
    fn apply_attr(
        &mut self,
        origin: Origin,
        a: &ast::Attribute,
        inner: TypeId,
        args: &[&ast::Expr],
        meta: &mut FieldMeta,
    ) -> Option<bool> {
        let fits = match a.name.name.as_str() {
            "len" => match (matches!(self.types.get(inner), Ty::List(_)), args) {
                (true, [lo, hi]) => match (int_value(lo), int_value(hi)) {
                    (Some(lo), Some(hi)) if 0 <= lo && lo <= hi => {
                        meta.len = u64::try_from(lo).ok().zip(u64::try_from(hi).ok());
                        meta.len.is_some()
                    }
                    _ => false,
                },
                _ => false,
            },
            "range" => match (matches!(self.types.get(inner), Ty::Int | Ty::Float), args) {
                (true, [lo, hi]) => match (number_value(lo), number_value(hi)) {
                    (Some(lo), Some(hi)) => {
                        meta.range = Some((lo, hi));
                        true
                    }
                    _ => false,
                },
                _ => false,
            },
            "pattern" => match (self.types.is_text(inner), args) {
                (
                    true,
                    [
                        ast::Expr {
                            kind: ExprKind::Lit(Lit::Str(s)),
                            ..
                        },
                    ],
                ) => match plain(s) {
                    Some(p) => match regex_problem(&p) {
                        None => {
                            meta.pattern = Some(p);
                            true
                        }
                        Some(why) => {
                            self.report(
                                origin,
                                Code::NotSchemaable,
                                a.span,
                                format!("`@pattern` is not a valid regular expression: {why}"),
                            );
                            return None;
                        }
                    },
                    None => false,
                },
                _ => false,
            },
            "example" => match args {
                [value] => {
                    meta.example = example(value, 0);
                    meta.example.is_some()
                }
                _ => false,
            },
            other => {
                self.report(
                    origin,
                    Code::NotSchemaable,
                    a.span,
                    format!(
                        "`@{other}` is not a schema attribute (a field takes `@len`, \
                         `@range`, `@pattern` and `@example`)"
                    ),
                );
                return None;
            }
        };
        Some(fits)
    }

    /// `C0038`: the attribute `a` does not fit the field.
    fn report_misfit(
        &mut self,
        origin: Origin,
        f: &ast::FieldType,
        a: &ast::Attribute,
        ty: TypeId,
    ) {
        let shown = self.types.display(ty);
        self.report(
            origin,
            Code::NotSchemaable,
            a.span,
            format!(
                "`@{}` does not fit the field `{}: {shown}`: `@len(min, max)` takes two \
                 whole numbers on a list, `@range(min, max)` two numbers on a number, \
                 `@pattern(r\"…\")` a string on text, and `@example(value)` a literal",
                a.name.name, f.name.name
            ),
        );
    }
}

/// The text of a string literal without interpolations.
fn plain(s: &ast::StringLit) -> Option<String> {
    let mut out = String::new();
    for p in &s.parts {
        match p {
            StrPart::Text(t) => out.push_str(t),
            StrPart::Interp { .. } => return None,
        }
    }
    Some(out)
}

fn int_value(e: &ast::Expr) -> Option<i64> {
    match &e.kind {
        ExprKind::Lit(Lit::Int(n)) => Some(*n),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => match &operand.kind {
            ExprKind::Lit(Lit::Int(n)) => n.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

/// A number literal as JSON text.
fn number_value(e: &ast::Expr) -> Option<String> {
    match &e.kind {
        ExprKind::Lit(Lit::Int(n)) => Some(n.to_string()),
        ExprKind::Lit(Lit::Float(x)) if x.is_finite() => Some(float_json(*x)),
        ExprKind::Unary {
            op: UnaryOp::Neg,
            operand,
        } => match &operand.kind {
            ExprKind::Lit(Lit::Int(n)) => n.checked_neg().map(|n| n.to_string()),
            ExprKind::Lit(Lit::Float(x)) if x.is_finite() => Some(float_json(-*x)),
            _ => None,
        },
        _ => None,
    }
}

/// A finite float as JSON: Rust's shortest round-trip form, with `.0` kept for whole numbers.
fn float_json(x: f64) -> String {
    let s = format!("{x:?}");
    if s.contains('e') || s.contains('E') {
        format!("{x}")
    } else {
        s
    }
}

/// A literal as JSON text: numbers, text, booleans, `none` and lists of them.
fn example(e: &ast::Expr, depth: usize) -> Option<String> {
    if depth > 16 {
        return None;
    }
    match &e.kind {
        ExprKind::Lit(Lit::Bool(b)) => Some(b.to_string()),
        ExprKind::Lit(Lit::None) => Some("null".to_owned()),
        ExprKind::Lit(Lit::Str(s)) => {
            let mut out = String::new();
            json_string(&plain(s)?, &mut out);
            Some(out)
        }
        ExprKind::List(items) => {
            let mut parts = Vec::with_capacity(items.len());
            for item in items {
                if item.spread {
                    return None;
                }
                parts.push(example(&item.expr, depth + 1)?);
            }
            Some(format!("[{}]", parts.join(",")))
        }
        _ => number_value(e),
    }
}
