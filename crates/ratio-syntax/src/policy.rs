//! The section policy of an entry, `context { manifest; memories <= 2k; turn }` (chapter 04,
//! "Section policies"): sugar for the configuration field `sections`.
//!
//! The parser writes the clause as the last field of the harness's configuration record, so
//! every later pass reads an ordinary configuration value; the printer recognises that shape
//! here and writes the clause back.

use crate::ast::{Expr, ExprKind, FieldInit, Ident, ListItem, RecordLit};
use crate::token::Span;

/// The word that starts the clause.
pub(crate) const CLAUSE: &str = "context";
/// The configuration field the clause is sugar for.
pub const FIELD: &str = "sections";
/// The prelude enum whose variants name the sections.
pub const PART_ENUM: &str = "ContextPart";
/// The sections a policy may name, as they are written.
pub const PARTS: [&str; 5] = ["manifest", "memories", "commitments", "pins", "turn"];

/// What a clause says, as the parser reads it and the printer writes it.
pub(crate) struct Clause<'a, E> {
    pub(crate) parts: Vec<&'a Ident>,
    /// `order EXPR`: the order that replaces the written one.
    pub(crate) order: Option<E>,
    /// The cap of `memories <= EXPR`.
    pub(crate) memories: Option<E>,
    /// The keys of `commitments(EXPR)`.
    pub(crate) commitments: Option<E>,
}

/// A zero-width span at the start of `at`.
fn point(at: Span) -> Span {
    Span {
        start: at.start,
        end: at.start,
        line: at.line,
        col: at.col,
        end_line: at.line,
        end_col: at.col,
    }
}

/// The configuration field a clause stands for. `keyword` is the span of `context` and `body` of
/// the braces: with the zero-width spans made here, every synthesised expression keeps a span of
/// its own, which the checker's tables are keyed by.
pub(crate) fn field(clause: Clause<'_, Expr>, keyword: Span, body: Span) -> FieldInit {
    let name = |text: &str| Ident {
        name: text.to_owned(),
        span: keyword,
    };
    let items = clause
        .parts
        .into_iter()
        .map(|part| ListItem {
            spread: false,
            expr: Expr {
                kind: ExprKind::Member {
                    object: Box::new(Expr {
                        kind: ExprKind::Name(Ident {
                            name: PART_ENUM.to_owned(),
                            span: point(part.span),
                        }),
                        span: point(part.span),
                    }),
                    name: part.clone(),
                    optional: false,
                },
                span: part.span,
            },
        })
        .collect();
    let mut fields = vec![FieldInit::Field {
        name: name("parts"),
        value: Expr {
            kind: ExprKind::List(items),
            span: keyword,
        },
    }];
    for (text, value) in [
        ("order", clause.order),
        ("memories", clause.memories),
        ("commitments", clause.commitments),
    ] {
        if let Some(value) = value {
            fields.push(FieldInit::Field {
                name: name(text),
                value,
            });
        }
    }
    FieldInit::Field {
        name: name(FIELD),
        value: Expr {
            kind: ExprKind::Record(RecordLit { fields, span: body }),
            span: body,
        },
    }
}

/// The section a policy's list item names, when it is written as the clause writes it.
fn part(item: &ListItem) -> Option<&Ident> {
    let ExprKind::Member {
        object,
        name,
        optional: false,
    } = &item.expr.kind
    else {
        return None;
    };
    let named = matches!(&object.kind, ExprKind::Name(id) if id.name == PART_ENUM);
    (!item.spread && named && PARTS.contains(&name.name.as_str())).then_some(name)
}

/// The clause a configuration's last field stands for: `None` unless [`field`] of the clause is
/// that very field, so that what the printer writes reads back as the same tree.
pub(crate) fn clause(config: &RecordLit) -> Option<Clause<'_, &Expr>> {
    let FieldInit::Field { name, value } = config.fields.last()? else {
        return None;
    };
    let ExprKind::Record(policy) = &value.kind else {
        return None;
    };
    if name.name != FIELD {
        return None;
    }
    let mut fields = policy.fields.iter().map(|f| match f {
        FieldInit::Field { name, value } => Some((name.name.as_str(), value)),
        FieldInit::Shorthand(_) | FieldInit::Spread(_) => None,
    });
    let (
        "parts",
        Expr {
            kind: ExprKind::List(items),
            ..
        },
    ) = fields.next()??
    else {
        return None;
    };
    let mut out = Clause {
        parts: items.iter().map(part).collect::<Option<Vec<_>>>()?,
        order: None,
        memories: None,
        commitments: None,
    };
    // The fields after `parts` in the order the parser writes them, each once.
    let mut last = 0;
    for field in fields {
        let (name, value) = field?;
        let (rank, slot) = match name {
            "order" => (1, &mut out.order),
            "memories" => (2, &mut out.memories),
            "commitments" => (3, &mut out.commitments),
            _ => return None,
        };
        if rank <= last {
            return None;
        }
        last = rank;
        *slot = Some(value);
    }
    let once = |name: &str| out.parts.iter().filter(|p| p.name == name).count() == 1;
    let has = |name: &str| out.parts.iter().any(|p| p.name == name);
    let written = !out.parts.is_empty()
        && (out.memories.is_none() || once("memories"))
        && if out.commitments.is_some() {
            once("commitments")
        } else {
            !has("commitments")
        };
    written.then_some(out)
}
