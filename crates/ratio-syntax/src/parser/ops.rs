//! Token classification for the parser: the operator tables, the shapes an expression may take
//! (path, place, stage) and the tokens that open or close a construct.

use crate::ast::{AssignOp, BinaryOp, Expr, ExprKind, Ident};
use crate::token::{Keyword, TokenKind};

pub(super) fn is_upper_camel(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_uppercase())
}

/// `a`, `a.b`, `a.B` as a list of names, if the expression is only that.
pub(super) fn as_path(mut expr: &Expr) -> Option<Vec<Ident>> {
    let mut names = Vec::new();
    loop {
        match &expr.kind {
            ExprKind::Name(name) => {
                names.push(name.clone());
                names.reverse();
                return Some(names);
            }
            ExprKind::Member {
                object,
                name,
                optional: false,
            } => {
                names.push(name.clone());
                expr = object;
            }
            _ => return None,
        }
    }
}

/// Whether `e` is (the start of) a method stage: its innermost object is the piped value.
pub(super) fn in_stage(mut e: &Expr) -> bool {
    loop {
        match &e.kind {
            ExprKind::Receiver => return true,
            ExprKind::Member { object, .. }
            | ExprKind::Index { object, .. }
            | ExprKind::Propagate(object) => e = object,
            ExprKind::Call { callee, .. } => e = callee,
            _ => return false,
        }
    }
}

/// A place: a name followed by `.name` and `[index]` steps.
pub(super) fn is_place(mut expr: &Expr) -> bool {
    loop {
        match &expr.kind {
            ExprKind::Name(_) => return true,
            ExprKind::Member {
                object,
                optional: false,
                ..
            }
            | ExprKind::Index { object, .. } => expr = object,
            _ => return false,
        }
    }
}

pub(super) fn compare_op(kind: &TokenKind) -> Option<BinaryOp> {
    Some(match kind {
        TokenKind::EqEq => BinaryOp::Eq,
        TokenKind::NotEq => BinaryOp::Ne,
        TokenKind::Lt => BinaryOp::Lt,
        TokenKind::Le => BinaryOp::Le,
        TokenKind::Gt => BinaryOp::Gt,
        TokenKind::Ge => BinaryOp::Ge,
        TokenKind::Keyword(Keyword::In) => BinaryOp::In,
        TokenKind::Keyword(Keyword::Is) => BinaryOp::Is,
        _ => return None,
    })
}

pub(super) fn range_op(kind: &TokenKind) -> Option<BinaryOp> {
    match kind {
        TokenKind::DotDot => Some(BinaryOp::Range),
        TokenKind::DotDotEq => Some(BinaryOp::RangeInclusive),
        _ => None,
    }
}

pub(super) fn add_op(kind: &TokenKind) -> Option<BinaryOp> {
    match kind {
        TokenKind::Plus => Some(BinaryOp::Add),
        TokenKind::Minus => Some(BinaryOp::Sub),
        _ => None,
    }
}

pub(super) fn mul_op(kind: &TokenKind) -> Option<BinaryOp> {
    match kind {
        TokenKind::Star => Some(BinaryOp::Mul),
        TokenKind::Slash => Some(BinaryOp::Div),
        TokenKind::Percent => Some(BinaryOp::Rem),
        _ => None,
    }
}

pub(super) fn or_op(kind: &TokenKind) -> Option<BinaryOp> {
    matches!(kind, TokenKind::Keyword(Keyword::Or)).then_some(BinaryOp::Or)
}

pub(super) fn and_op(kind: &TokenKind) -> Option<BinaryOp> {
    matches!(kind, TokenKind::Keyword(Keyword::And)).then_some(BinaryOp::And)
}

pub(super) fn assign_op(kind: &TokenKind) -> Option<AssignOp> {
    Some(match kind {
        TokenKind::Eq => AssignOp::Set,
        TokenKind::PlusEq => AssignOp::Add,
        TokenKind::MinusEq => AssignOp::Sub,
        TokenKind::StarEq => AssignOp::Mul,
        TokenKind::SlashEq => AssignOp::Div,
        _ => return None,
    })
}

/// Whether a token can begin an expression (decides whether `return` and `break` have a value).
pub(super) fn starts_expr(kind: &TokenKind) -> bool {
    match kind {
        TokenKind::Ident(_)
        | TokenKind::Contextual(_)
        | TokenKind::Int(_)
        | TokenKind::Quantity(_)
        | TokenKind::Float(_)
        | TokenKind::Duration(_)
        | TokenKind::Money(_)
        | TokenKind::StringStart { .. }
        | TokenKind::RawString { .. }
        | TokenKind::LParen
        | TokenKind::LBracket
        | TokenKind::LBrace(_)
        | TokenKind::Minus
        | TokenKind::Pipe
        | TokenKind::PipePipe => true,
        TokenKind::Keyword(k) => matches!(
            k,
            Keyword::Not
                | Keyword::If
                | Keyword::Match
                | Keyword::For
                | Keyword::While
                | Keyword::Loop
                | Keyword::Repeat
                | Keyword::Try
                | Keyword::With
                | Keyword::Do
                | Keyword::Fn
                | Keyword::Prompt
                | Keyword::True
                | Keyword::False
                | Keyword::None
                | Keyword::Return
                | Keyword::Break
                | Keyword::Continue
                | Keyword::Raise
        ),
        _ => false,
    }
}

pub(super) fn is_opener(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::LParen
            | TokenKind::LBracket
            | TokenKind::LBrace(_)
            | TokenKind::StringStart { .. }
            | TokenKind::InterpStart
    )
}

pub(super) fn is_closer(kind: &TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::RParen
            | TokenKind::RBracket
            | TokenKind::RBrace
            | TokenKind::StringEnd
            | TokenKind::InterpEnd
    )
}
